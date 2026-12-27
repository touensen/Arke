#![deny(unsafe_op_in_unsafe_fn)]

use std::{
    cell::{Cell, RefCell},
    num::NonZeroIsize,
    path::PathBuf,
    rc::{Rc, Weak},
    str::FromStr,
    sync::{Arc, Once, atomic::AtomicBool},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use futures::channel::oneshot::{self, Receiver};
use gpui_util::ResultExt;
use raw_window_handle as rwh;
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        Graphics::Gdi::*,
        System::{
            Com::*, Diagnostics::Debug::MessageBeep, LibraryLoader::*, Ole::*, SystemServices::*,
        },
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::direct_manipulation::DirectManipulationHandler;
use crate::*;
use gpui::*;

pub(crate) struct WindowsWindow(pub Rc<WindowsWindowInner>);

impl std::ops::Deref for WindowsWindow {
    type Target = WindowsWindowInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct WindowsWindowState {
    pub origin: Cell<Point<Pixels>>,
    pub logical_size: Cell<Size<Pixels>>,
    pub min_size: Cell<Option<Size<Pixels>>>,
    pub fullscreen_restore_bounds: Cell<Bounds<Pixels>>,
    pub border_offset: WindowBorderOffset,
    pub appearance: Cell<WindowAppearance>,
    pub background_appearance: Cell<WindowBackgroundAppearance>,
    /// zed#63821: whether the window is active, tracked from `WM_ACTIVATE`. Decides
    /// whether the inactive top border is shown; see
    /// [`WindowsWindowInner::update_top_border`].
    pub active: Cell<bool>,
    pub scale_factor: Cell<f32>,
    pub restore_from_minimized: Cell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,

    pub callbacks: Callbacks,
    pub frame_signal: Arc<PlatformFrameSignal>,
    /// Arke: whether the vsync thread should keep ticking this window (see `frame_gate.rs`).
    pub(crate) frames: Arc<WindowFrames>,
    pub input_handler: Cell<Option<PlatformInputHandler>>,
    pub ime_enabled: Cell<bool>,
    /// Arke: the text field whose input handler the window last had (see `update_ime_enabled`).
    pub ime_field: Cell<Option<FocusId>>,
    pub pending_surrogate: Cell<Option<u16>>,
    pub last_reported_modifiers: Cell<Option<Modifiers>>,
    pub last_reported_capslock: Cell<Option<Capslock>>,
    /// Arke: whether the last `WM_KEYDOWN` or `WM_SYSKEYDOWN` was the keyboard repeating a held
    /// key. An input method that took the key (`VK_PROCESSKEY`) gives no key event, only its text.
    pub last_key_down_repeated: Cell<bool>,
    /// Arke: whether the last key message was Alt let go, so that a character after it is one of
    /// the number pad's (Alt+0233).
    pub text_is_alt_code: Cell<bool>,
    pub hovered: Cell<bool>,
    pub last_visibility: Cell<Option<WindowVisibility>>,
    pub direct_manipulation: DirectManipulationHandler,

    pub renderer: RefCell<DirectXRenderer>,
    /// Set when the next `draw_window` call must be treated as a forced
    /// render. Used after a GPU device-lost recovery, where the next frame
    /// must both re-enable drawing (via `mark_drawable`) and bypass the GPUI
    /// view cache (which would otherwise replay stale atlas tile references
    /// from the previous frame and panic in `DirectXAtlasTextures::texture`),
    /// and when a forced render was requested while another draw was in
    /// progress and had to be deferred.
    pub force_render_pending: Cell<bool>,
    /// Arke: whether the window gave its swap chain back while minimized
    /// (`release_minimized_surface`).
    pub(crate) surface_release: SurfaceRelease,

    pub click_state: ClickState,
    /// Arke (#1754): left presses on the title bar (see `handle_nc_mouse_down_msg`).
    pub(crate) caption_clicks: CaptionClicks,
    pub current_cursor: Cell<Option<HCURSOR>>,
    /// Shared with [`WindowsPlatformState::cursor_visible`].
    pub cursor_visible: Arc<AtomicBool>,
    pub nc_button_pressed: Cell<Option<u32>>,
    /// Set when a left press in the client area of an inactive window was let through without
    /// activating it (see `mouse_activate_answer` in `events.rs`). The window is activated
    /// when that button is released over it; a press that became a drag to another program
    /// never is.
    pub activate_on_release: Cell<bool>,
    /// Buttons pressed in the client area and not yet released, one bit each (see
    /// `handle_capture_changed_msg` in `events.rs`).
    pub pressed_buttons: Cell<u8>,
    /// Arke: touch screen contacts in progress, reported to GPUI as touch events (see
    /// `touch.rs`).
    pub touches: Touches,

    pub display: Cell<WindowsDisplay>,
    /// Flag to instruct the `VSyncProvider` thread to invalidate the directx devices
    /// as resizing them has failed, causing us to have lost at least the render target.
    pub invalidate_devices: Arc<AtomicBool>,
    /// Shared with [`WindowsPlatformState::draw_coordinator`] and every other window.
    pub(crate) draw_coordinator: Rc<DrawCoordinator>,
    fullscreen: Cell<Option<StyleAndBounds>>,
    /// Arke: the window's placement when it went fullscreen, put back when it leaves.
    fullscreen_placement: Cell<Option<WINDOWPLACEMENT>>,
    initial_placement: Cell<Option<WindowOpenStatus>>,
    /// Arke: the placement `calculate_window_bounds` goes by.
    last_placement: LastPlacement,
    /// Arke: how a window opened to be shown is shown, once its accessibility adapter exists
    /// (`show_pending`).
    pending_show: Cell<Option<WINDOWPLACEMENT>>,
    hwnd: HWND,
    pub(crate) a11y: RefCell<Option<A11yState>>,
    pub mouse_position: Cell<Point<Pixels>>,
}

pub(crate) struct WindowsWindowInner {
    hwnd: HWND,
    pub(crate) dialog_owner: Rc<crate::dialog::DialogOwner>,
    drop_target_helper: IDropTargetHelper,
    pub(crate) state: WindowsWindowState,
    system_settings: WindowsSystemSettings,
    pub(crate) handle: AnyWindowHandle,
    pub(crate) hide_title_bar: bool,
    pub(crate) is_movable: bool,
    pub(crate) is_resizable: bool,
    pub(crate) is_minimizable: bool,
    pub(crate) executor: ForegroundExecutor,
    pub(crate) validation_number: usize,
    pub(crate) main_receiver: PriorityQueueReceiver<RunnableVariant>,
    pub(crate) platform_window_handle: HWND,
    pub(crate) parent_hwnd: Option<HWND>,
    /// Arke: a `WindowKind::AnchoredPopup` (a menu level). It is owned by its parent window,
    /// never activated, and never takes focus.
    pub(crate) popup: bool,
    /// Arke: made without `WS_SYSMENU` because it draws its own title bar, so Windows shows no
    /// system menu and `show_system_menu` does (see `system_menu.rs`).
    pub(crate) own_system_menu: bool,
    /// Arke: mouse input goes to the window below this popup (see `set_popup_mouse_passthrough`).
    pub(crate) mouse_passthrough: Cell<bool>,
    /// Arke: the part of this popup that takes the mouse, in client pixels; elsewhere it goes to
    /// the window below (see `set_popup_hit_area`). `None`: all of it.
    pub(crate) hit_area: Cell<Option<RECT>>,
    /// Arke (#1868): the inputs of the resize borders were logged (`note_resize_inputs`).
    pub(crate) resize_inputs_noted: Cell<bool>,
    /// Arke (#1868): whether a press on a resize border started the resize loop was logged
    /// (`handle_resize_press`).
    pub(crate) resize_press_noted: Cell<bool>,
    /// Arke (#1868): `WM_ENTERSIZEMOVE` arrived since the last press on a resize border.
    pub(crate) size_move_entered: Cell<bool>,
    /// Arke (#1868): the result (`HRESULT`, 0 for success) of the last
    /// `DwmExtendFrameIntoClientArea` (`update_frame_margins`); `None` before any.
    pub(crate) frame_margins_result: Cell<Option<i32>>,
}

impl WindowsWindowState {
    fn new(
        hwnd: HWND,
        directx_devices: &DirectXDevices,
        window_params: &CREATESTRUCTW,
        current_cursor: Option<HCURSOR>,
        cursor_visible: Arc<AtomicBool>,
        display: WindowsDisplay,
        min_size: Option<Size<Pixels>>,
        appearance: WindowAppearance,
        disable_direct_composition: bool,
        invalidate_devices: Arc<AtomicBool>,
        draw_coordinator: Rc<DrawCoordinator>,
        vsync_wake: Arc<VSyncWake>,
    ) -> Result<Self> {
        let scale_factor = {
            let monitor_dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
            monitor_dpi / USER_DEFAULT_SCREEN_DPI as f32
        };
        let origin = logical_point(window_params.x as f32, window_params.y as f32, scale_factor);
        let logical_size = {
            let physical_size = size(
                DevicePixels(window_params.cx),
                DevicePixels(window_params.cy),
            );
            physical_size.to_pixels(scale_factor)
        };
        let fullscreen_restore_bounds = Bounds {
            origin,
            size: logical_size,
        };
        let border_offset = WindowBorderOffset::default();
        let restore_from_minimized = None;
        let renderer = DirectXRenderer::new(hwnd, directx_devices, disable_direct_composition)
            .context("Creating DirectX renderer")?;
        let callbacks = Callbacks::default();
        let input_handler = None;
        let pending_surrogate = None;
        let last_reported_modifiers = None;
        let last_reported_capslock = None;
        let hovered = false;
        let click_state = ClickState::new();
        let nc_button_pressed = None;
        let fullscreen = None;
        let initial_placement = None;

        let direct_manipulation = DirectManipulationHandler::new(hwnd, scale_factor)
            .context("initializing Direct Manipulation")?;

        Ok(Self {
            origin: Cell::new(origin),
            logical_size: Cell::new(logical_size),
            fullscreen_restore_bounds: Cell::new(fullscreen_restore_bounds),
            border_offset,
            appearance: Cell::new(appearance),
            background_appearance: Cell::new(WindowBackgroundAppearance::Opaque),
            // zed#63821
            active: Cell::new(false),
            scale_factor: Cell::new(scale_factor),
            restore_from_minimized: Cell::new(restore_from_minimized),
            min_size: Cell::new(min_size),
            callbacks,
            frame_signal: Arc::new(PlatformFrameSignal::new()),
            frames: Arc::new(WindowFrames::new(vsync_wake)),
            input_handler: Cell::new(input_handler),
            ime_enabled: Cell::new(true),
            ime_field: Cell::new(None),
            pending_surrogate: Cell::new(pending_surrogate),
            last_reported_modifiers: Cell::new(last_reported_modifiers),
            last_reported_capslock: Cell::new(last_reported_capslock),
            last_key_down_repeated: Cell::new(false),
            text_is_alt_code: Cell::new(false),
            hovered: Cell::new(hovered),
            last_visibility: Cell::new(None),
            renderer: RefCell::new(renderer),
            force_render_pending: Cell::new(false),
            surface_release: SurfaceRelease::default(),
            click_state,
            caption_clicks: CaptionClicks::default(),
            current_cursor: Cell::new(current_cursor),
            cursor_visible,
            nc_button_pressed: Cell::new(nc_button_pressed),
            activate_on_release: Cell::new(false),
            pressed_buttons: Cell::new(0),
            touches: Touches::default(),
            display: Cell::new(display),
            fullscreen: Cell::new(fullscreen),
            fullscreen_placement: Cell::new(None),
            initial_placement: Cell::new(initial_placement),
            last_placement: LastPlacement::default(),
            pending_show: Cell::new(None),
            hwnd,
            invalidate_devices,
            draw_coordinator,
            direct_manipulation,
            a11y: RefCell::new(None),
            mouse_position: Cell::new(Point::default()),
        })
    }

    #[inline]
    pub(crate) fn is_fullscreen(&self) -> bool {
        self.fullscreen.get().is_some()
    }

    pub(crate) fn is_maximized(&self) -> bool {
        !self.is_fullscreen() && unsafe { IsZoomed(self.hwnd) }.as_bool()
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: self.origin.get(),
            size: self.logical_size.get(),
        }
    }

    // Calculate the bounds used for saving and whether the window is maximized.
    fn calculate_window_bounds(&self) -> (Bounds<Pixels>, bool) {
        let placement = self.last_placement.read(self.hwnd);
        (
            calculate_client_rect(
                placement.rcNormalPosition,
                &self.border_offset,
                self.scale_factor.get(),
            ),
            comes_back_maximized(&placement),
        )
    }

    fn window_bounds(&self) -> WindowBounds {
        let (bounds, maximized) = self.calculate_window_bounds();

        if self.is_fullscreen() {
            WindowBounds::Fullscreen(self.fullscreen_restore_bounds.get())
        } else if maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }

    /// get the logical size of the app's drawable area.
    ///
    /// Currently, GPUI uses the logical size of the app to handle mouse interactions (such as
    /// whether the mouse collides with other elements of GPUI).
    fn content_size(&self) -> Size<Pixels> {
        self.logical_size.get()
    }
}

impl WindowsWindowInner {
    /// Whether the window is being presented: shown and not minimized. Windows
    /// has no notification for a window fully covered by other windows, so
    /// that case reports `Visible`.
    pub(crate) fn visibility(&self) -> WindowVisibility {
        let is_visible =
            unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() };
        if is_visible {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }

    fn new(context: &mut WindowCreateContext, hwnd: HWND, cs: &CREATESTRUCTW) -> Result<Rc<Self>> {
        let state = WindowsWindowState::new(
            hwnd,
            &context.directx_devices,
            cs,
            context.current_cursor,
            context.cursor_visible.clone(),
            context.display,
            context.min_size,
            context.appearance,
            context.disable_direct_composition,
            context.invalidate_devices.clone(),
            context.draw_coordinator.clone(),
            context.vsync_wake.clone(),
        )?;

        Ok(Rc::new(Self {
            hwnd,
            dialog_owner: crate::dialog::DialogOwner::new(hwnd),
            drop_target_helper: context.drop_target_helper.clone(),
            state,
            handle: context.handle,
            hide_title_bar: context.hide_title_bar,
            is_movable: context.is_movable,
            is_resizable: context.is_resizable,
            is_minimizable: context.is_minimizable,
            executor: context.executor.clone(),
            validation_number: context.validation_number,
            main_receiver: context.main_receiver.clone(),
            platform_window_handle: context.platform_window_handle,
            system_settings: WindowsSystemSettings::new(),
            parent_hwnd: context.parent_hwnd,
            popup: context.popup,
            own_system_menu: context.own_system_menu,
            mouse_passthrough: Cell::new(false),
            hit_area: Cell::new(None),
            resize_inputs_noted: Cell::new(false),
            resize_press_noted: Cell::new(false),
            size_move_entered: Cell::new(false),
            frame_margins_result: Cell::new(None),
        }))
    }

    /// Arke: lets go of what ties the window to other parts of the system, while the window still
    /// exists (`WM_DESTROY`, after the app's close handlers): its accessibility adapter (a screen
    /// reader asking from then on gets Windows' default answer), Direct Manipulation (stopped,
    /// its handler removed, deactivated for the window) and the renderer's composition and swap
    /// chains. Upstream let them all go only as the window's state was dropped, in the task that
    /// destroys the window (`WindowsWindow::drop`), when it was already gone; closing Arke's last
    /// window then froze it now and then (#1409), in that task, and the log couldn't say in what.
    /// Each is a named step (`close_steps.rs`); what is left goes with the state.
    pub(crate) fn release_window_resources(&self, steps: &mut CloseSteps) {
        steps.run(&crate::ui_activity::CLOSE_ACCESSIBILITY, || {
            // Borrowed only while a screen reader's request is answered, never across this message;
            // left to the drop if it were.
            let adapter = self
                .state
                .a11y
                .try_borrow_mut()
                .ok()
                .and_then(|mut a11y| a11y.take());
            drop(adapter);
        });
        steps.run(&crate::ui_activity::CLOSE_DIRECT_MANIPULATION, || {
            self.state.direct_manipulation.release()
        });
        steps.run(&crate::ui_activity::CLOSE_RENDERER, || {
            // Borrowed only while a frame draws, which a destroyed window doesn't.
            if let Ok(mut renderer) = self.state.renderer.try_borrow_mut() {
                renderer.release_window_resources();
            }
        });
    }

    fn toggle_fullscreen(self: &Rc<Self>) {
        let this = self.clone();
        self.executor
            .spawn(async move {
                let StyleAndBounds {
                    style,
                    x,
                    y,
                    cx,
                    cy,
                } = match this.state.fullscreen.take() {
                    Some(state) => state,
                    None => {
                        let (window_bounds, _) = this.state.calculate_window_bounds();
                        this.state.fullscreen_restore_bounds.set(window_bounds);
                        // Arke: the whole placement (maximized or not, the restored bounds), put
                        // back as it was when fullscreen ends.
                        let mut placement = WINDOWPLACEMENT {
                            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                            ..Default::default()
                        };
                        let saved = unsafe { GetWindowPlacement(this.hwnd, &mut placement) };
                        this.state
                            .fullscreen_placement
                            .set(saved.is_ok().then_some(placement));

                        let style =
                            WINDOW_STYLE(unsafe { get_window_long(this.hwnd, GWL_STYLE) } as _);
                        let mut rc = RECT::default();
                        unsafe { GetWindowRect(this.hwnd, &mut rc) }
                            .context("failed to get window rect")
                            .log_err();
                        let _ = this.state.fullscreen.set(Some(StyleAndBounds {
                            style,
                            x: rc.left,
                            y: rc.top,
                            cx: rc.right - rc.left,
                            cy: rc.bottom - rc.top,
                        }));
                        let style = style
                            & !(WS_THICKFRAME
                                | WS_SYSMENU
                                | WS_MAXIMIZEBOX
                                | WS_MINIMIZEBOX
                                | WS_CAPTION);
                        let physical_bounds = this.state.display.get().physical_bounds();
                        StyleAndBounds {
                            style,
                            x: physical_bounds.left().0,
                            y: physical_bounds.top().0,
                            cx: physical_bounds.size.width.0,
                            cy: physical_bounds.size.height.0,
                        }
                    }
                };
                set_non_rude_hwnd(this.hwnd, !this.state.is_fullscreen());
                unsafe { set_window_long(this.hwnd, GWL_STYLE, style.0 as isize) };
                unsafe {
                    SetWindowPos(
                        this.hwnd,
                        None,
                        x,
                        y,
                        cx,
                        cy,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                }
                .log_err();
                // Arke: leaving fullscreen puts the placement back exactly (a window that was
                // maximized is maximized again, with its restored bounds as before).
                if !this.state.is_fullscreen()
                    && let Some(placement) = this.state.fullscreen_placement.take()
                {
                    unsafe { SetWindowPlacement(this.hwnd, &placement) }
                        .context("failed to restore the window placement after fullscreen")
                        .log_err();
                }
            })
            .detach();
    }

    fn set_window_placement(self: &Rc<Self>) -> Result<()> {
        let Some(open_status) = self.state.initial_placement.take() else {
            return Ok(());
        };
        match open_status.state {
            WindowOpenState::Maximized => unsafe {
                SetWindowPlacement(self.hwnd, &open_status.placement)
                    .context("failed to set window placement")?;
                ShowWindowAsync(self.hwnd, SW_MAXIMIZE).ok()?;
            },
            WindowOpenState::Fullscreen => {
                unsafe {
                    SetWindowPlacement(self.hwnd, &open_status.placement)
                        .context("failed to set window placement")?
                };
                self.toggle_fullscreen();
            }
            WindowOpenState::Windowed => unsafe {
                SetWindowPlacement(self.hwnd, &open_status.placement)
                    .context("failed to set window placement")?;
            },
        }
        Ok(())
    }

    pub(crate) fn system_settings(&self) -> &WindowsSystemSettings {
        &self.system_settings
    }

    /// Arke: the top left corner of the client area on the screen, where Alt+Space opens the
    /// system menu (the corner of the window, since there is no title bar above it).
    pub(crate) fn client_corner(&self) -> POINT {
        let mut corner = POINT::default();
        // SAFETY: `corner` is a valid `POINT` that the call converts in place.
        unsafe { ClientToScreen(self.hwnd, &mut corner) }.ok().log_err();
        corner
    }

    /// Arke: shows the system menu of a window made without `WS_SYSMENU` (see `system_menu.rs`)
    /// with its top left corner at `at`, in screen pixels, and posts what is chosen from it to
    /// the window as the `WM_SYSCOMMAND` the system's own menu sends. `activate`: the window may
    /// not be the foreground one (the taskbar asked), and a menu of a background window doesn't
    /// close when something else is clicked. Does nothing for a window that has the system's
    /// menu, is disabled (a dialog is open over it), or is full screen.
    pub(crate) fn show_system_menu(&self, at: POINT, activate: bool) {
        if !self.own_system_menu
            || self.state.is_fullscreen()
            || unsafe { !IsWindowEnabled(self.hwnd).as_bool() }
        {
            return;
        }
        let minimized = unsafe { IsIconic(self.hwnd) }.as_bool();
        let state = crate::system_menu::MenuState {
            maximized: self.state.is_maximized(),
            minimized,
            movable: self.is_movable,
            resizable: self.is_resizable,
            minimizable: self.is_minimizable,
        };
        if activate {
            // Ignored: refused, the menu still works, it only stays until Escape or a choice.
            // SAFETY: this window.
            let _ = unsafe { SetForegroundWindow(self.hwnd) };
        }
        let Some(command) = crate::system_menu::track(self.hwnd, at, state) else {
            return;
        };
        // Posted, not sent: Move and Size start the system's own loop, which shouldn't run
        // inside this message. A command sent by the keyboard has no pointer position.
        // SAFETY: posts to this window, which is valid for as long as `self`.
        unsafe {
            PostMessageW(
                Some(self.hwnd),
                WM_SYSCOMMAND,
                WPARAM(command as usize),
                LPARAM(0),
            )
            .log_err();
        }
    }
}

#[derive(Default)]
pub(crate) struct Callbacks {
    pub(crate) request_frame: Cell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,
    pub(crate) input: Cell<Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>>,
    pub(crate) active_status_change: Cell<Option<Box<dyn FnMut(bool)>>>,
    pub(crate) visibility_change: Cell<Option<Box<dyn FnMut(WindowVisibility)>>>,
    pub(crate) hovered_status_change: Cell<Option<Box<dyn FnMut(bool)>>>,
    pub(crate) resize: Cell<Option<Box<dyn FnMut(Size<Pixels>, f32)>>>,
    pub(crate) moved: Cell<Option<Box<dyn FnMut()>>>,
    pub(crate) display_changed: Cell<Option<Box<dyn FnMut()>>>,
    pub(crate) should_close: Cell<Option<Box<dyn FnMut() -> bool>>>,
    pub(crate) close: Cell<Option<Box<dyn FnOnce()>>>,
    pub(crate) hit_test_window_control: Cell<Option<Box<dyn FnMut(Point<Pixels>) -> Option<WindowControlArea>>>>,
    pub(crate) appearance_changed: Cell<Option<Box<dyn FnMut()>>>,
}

struct WindowCreateContext {
    inner: Option<Result<Rc<WindowsWindowInner>>>,
    handle: AnyWindowHandle,
    hide_title_bar: bool,
    display: WindowsDisplay,
    is_movable: bool,
    is_resizable: bool,
    is_minimizable: bool,
    min_size: Option<Size<Pixels>>,
    executor: ForegroundExecutor,
    current_cursor: Option<HCURSOR>,
    cursor_visible: Arc<AtomicBool>,
    drop_target_helper: IDropTargetHelper,
    validation_number: usize,
    main_receiver: PriorityQueueReceiver<RunnableVariant>,
    platform_window_handle: HWND,
    appearance: WindowAppearance,
    disable_direct_composition: bool,
    directx_devices: DirectXDevices,
    invalidate_devices: Arc<AtomicBool>,
    draw_coordinator: Rc<DrawCoordinator>,
    vsync_wake: Arc<VSyncWake>,
    parent_hwnd: Option<HWND>,
    popup: bool,
    own_system_menu: bool,
}

impl WindowsWindow {
    /// Arke: shows the window as it was opened to be shown, if it waits for that (see
    /// `pending_show`); once.
    fn show_pending(&self) {
        if let Some(placement) = self.state.pending_show.take() {
            unsafe { SetWindowPlacement(self.0.hwnd, &placement) }.log_err();
        }
    }

    /// `popup_owner`: for a `WindowKind::AnchoredPopup`, the window of `PopupOptions::parent`.
    pub(crate) fn new(
        handle: AnyWindowHandle,
        params: WindowParams,
        creation_info: WindowCreationInfo,
        popup_owner: Option<HWND>,
    ) -> Result<Self> {
        // Arke: a popup is an owned, non-activating `WS_POPUP` placed at its anchor (see
        // `popup_rect`). Upstream rejects popups on Windows.
        let popup = match (&params.kind, popup_owner) {
            (WindowKind::AnchoredPopup(options), Some(owner)) => {
                Some((owner, popup_rect(owner, options, params.bounds.size)))
            }
            (WindowKind::AnchoredPopup(_), None) => {
                return Err(popup::PopupNotSupportedError.into());
            }
            _ => None,
        };

        let WindowCreationInfo {
            icon,
            executor,
            current_cursor,
            cursor_visible,
            drop_target_helper,
            validation_number,
            main_receiver,
            platform_window_handle,
            disable_direct_composition,
            directx_devices,
            invalidate_devices,
            draw_coordinator,
            vsync_wake,
        } = creation_info;
        register_window_class(icon);
        let parent_hwnd = if params.kind == WindowKind::Dialog {
            let parent_window = unsafe { GetActiveWindow() };
            if parent_window.is_invalid() {
                None
            } else {
                // Disable the parent window to make this dialog modal
                unsafe {
                    EnableWindow(parent_window, false).as_bool();
                };
                Some(parent_window)
            }
        } else {
            None
        };
        let hide_title_bar = params
            .titlebar
            .as_ref()
            .map(|titlebar| titlebar.appears_transparent)
            .unwrap_or(true);
        let window_name = HSTRING::from(
            params
                .titlebar
                .as_ref()
                .and_then(|titlebar| titlebar.title.as_ref())
                .map(|title| title.as_ref())
                .unwrap_or(""),
        );

        let (mut dwexstyle, dwstyle) = if popup.is_some() {
            // Owned by its parent, so it stays above it without being topmost over other
            // programs; no taskbar button or Alt+Tab entry; never activated.
            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, WS_POPUP)
        } else if params.kind == WindowKind::PopUp {
            (WS_EX_TOOLWINDOW | WS_EX_TOPMOST, WINDOW_STYLE(0x0))
        } else {
            let is_dialog = params.kind == WindowKind::Dialog;
            let dwstyle = crate::system_menu::normal_window_style(
                is_dialog,
                hide_title_bar,
                params.is_resizable,
                params.is_minimizable,
            );
            let dwexstyle = if is_dialog {
                WS_EX_DLGMODALFRAME
            } else {
                WS_EX_APPWINDOW
            };

            (dwexstyle, dwstyle)
        };
        // Arke (#1868): not where it would keep the mouse from the frame a window is resized by.
        let resized_by_frame =
            popup.is_none() && params.kind != WindowKind::PopUp && params.is_resizable;
        if !disable_direct_composition
            && !(resized_by_frame && frame_needs_redirection_bitmap(windows_build_number()))
        {
            dwexstyle |= WS_EX_NOREDIRECTIONBITMAP;
        }

        let hinstance = get_module_handle();
        let popup_display = popup.map(|(_, rect)| {
            let corner = POINT {
                x: rect.left,
                y: rect.top,
            };
            let monitor = unsafe { MonitorFromPoint(corner, MONITOR_DEFAULTTONEAREST) };
            WindowsDisplay::display_id_for_monitor(monitor)
        });
        let display = if let Some(display_id) = popup_display.or(params.display_id) {
            WindowsDisplay::new(display_id)
        } else {
            None
        }
        .or_else(WindowsDisplay::primary_monitor)
        .context("failed to find any monitor")?;
        let appearance = system_appearance().unwrap_or_default();
        let mut context = WindowCreateContext {
            inner: None,
            handle,
            hide_title_bar,
            display,
            is_movable: params.is_movable && popup.is_none(),
            is_resizable: params.is_resizable && popup.is_none(),
            is_minimizable: params.is_minimizable && popup.is_none(),
            min_size: params.window_min_size,
            executor,
            current_cursor,
            cursor_visible,
            drop_target_helper,
            validation_number,
            main_receiver,
            platform_window_handle,
            appearance,
            disable_direct_composition,
            directx_devices,
            invalidate_devices,
            draw_coordinator,
            vsync_wake,
            parent_hwnd,
            popup: popup.is_some(),
            // Every window made the ordinary way (not a popup or a menu) that goes without
            // `WS_SYSMENU`.
            own_system_menu: popup.is_none()
                && params.kind != WindowKind::PopUp
                && !crate::system_menu::keeps_system_menu(
                    params.kind == WindowKind::Dialog,
                    hide_title_bar,
                ),
        };
        // A popup is made at its place, so it gets that monitor's DPI from the start.
        let (x, y, width, height) = match popup {
            Some((_, rect)) => (
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ),
            // A window is made on the monitor it is meant for, so it starts with that monitor's
            // DPI. Made at `CW_USEDEFAULT` it would start on the primary monitor and, moved by
            // `SetWindowPlacement` to one with another scale, take `WM_DPICHANGED`'s suggested
            // rectangle on top of the size already converted for that monitor: scaled twice.
            None => {
                let bounds = if display.check_given_bounds(params.bounds) {
                    params.bounds
                } else {
                    display.default_bounds()
                };
                let bounds = bounds.to_device_pixels(display.scale_factor());
                (
                    bounds.origin.x.0,
                    bounds.origin.y.0,
                    bounds.size.width.0,
                    bounds.size.height.0,
                )
            }
        };
        let owner = popup.map(|(owner, _)| owner).or(parent_hwnd);
        let class_name = window_class_for(&params.kind);
        let creation_result = unsafe {
            CreateWindowExW(
                dwexstyle,
                class_name,
                &window_name,
                dwstyle,
                x,
                y,
                width,
                height,
                owner,
                None,
                Some(hinstance.into()),
                Some(&context as *const _ as *const _),
            )
        };

        // Failure to create a `WindowsWindowState` can cause window creation to fail,
        // so check the inner result first.
        let this = context.inner.take().transpose()?;
        let hwnd = creation_result?;
        let this = this.unwrap();

        if popup.is_some() {
            set_non_rude_hwnd(hwnd, true);
            // zed#63821: always false for a popup, see `needs_win10_top_border`.
            configure_dwm_dark_mode(hwnd, appearance, this.needs_win10_top_border());
            this.state.border_offset.update(hwnd)?;
            if params.show {
                // Returns whether it was visible before, not an error.
                let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
            }
            return Ok(Self(this));
        }

        register_drag_drop(&this)?;
        set_non_rude_hwnd(hwnd, true);
        // zed#63821: a dark DWM frame for the Windows 10 top border.
        configure_dwm_dark_mode(hwnd, appearance, this.needs_win10_top_border());
        this.state.border_offset.update(hwnd)?;
        let placement =
            retrieve_window_placement(hwnd, display, params.bounds, &this.state.border_offset)?;
        if params.show {
            let mut placement = placement;
            if params.maximized && params.focus {
                // Arke: shown maximized from the first frame (placement's normal rect is the
                // restore bounds), not shown at those bounds and maximized by `zoom` after (#244).
                placement.showCmd = SW_SHOWMAXIMIZED.0 as u32;
            } else if !params.focus {
                placement.showCmd = SW_SHOWNOACTIVATE.0 as u32;
            }
            // Arke: shown once the accessibility adapter exists (`show_pending`, from
            // `a11y_init` or `show_deferred`). Shown before it, a screen reader that asked as the
            // window appeared got the bare window, decided it wasn't a UI Automation window and
            // ignored its focus from then on: NVDA read nothing as the keyboard moved, now and
            // then (a race with NVDA's first look).
            this.state.pending_show.set(Some(placement));
        } else {
            this.state.initial_placement.set(Some(WindowOpenStatus {
                placement,
                state: WindowOpenState::Windowed,
            }));
        }

        Ok(Self(this))
    }
}

impl rwh::HasWindowHandle for WindowsWindow {
    fn window_handle(&self) -> std::result::Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let raw = rwh::Win32WindowHandle::new(unsafe {
            NonZeroIsize::new_unchecked(self.0.hwnd.0 as isize)
        })
        .into();
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw) })
    }
}

impl rwh::HasDisplayHandle for WindowsWindow {
    fn display_handle(&self) -> std::result::Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::windows())
    }
}

impl Drop for WindowsWindow {
    fn drop(&mut self) {
        self.0.dialog_owner.close();
        // Arke: a window closed from its title bar is already destroyed by Windows. Hiding,
        // revoking and destroying it again only logs "invalid window handle" errors.
        if unsafe { IsWindow(Some(self.0.hwnd)) }.as_bool() {
            unsafe { ShowWindowAsync(self.0.hwnd, SW_HIDE).ok().log_err() };
        }
        // `DestroyWindow` below sends `WM_SHOWWINDOW`; without a callback the
        // resulting visibility report has nothing to notify.
        self.0.state.callbacks.visibility_change.take();
        // clone this `Rc` to prevent early release of the pointer
        let this = self.0.clone();
        self.0
            .executor
            .spawn(async move {
                this.dialog_owner.when_idle().await;
                let handle = this.hwnd;
                if unsafe { IsWindow(Some(handle)) }.as_bool() {
                    // Arke (#1409): named for the stall log, as are the steps of `WM_DESTROY`,
                    // which revokes the drop target and lets the window's resources go
                    // (`handle_destroy_msg`). The messages it sends mark the thread idle as they
                    // return.
                    let _step =
                        crate::ui_activity::event(&crate::ui_activity::CLOSE_DESTROY_WINDOW);
                    unsafe { DestroyWindow(handle).log_err() };
                }
                // Arke (#1409): the window's state is usually let go here, its last reference.
                // A window closed from its title bar was destroyed before this task ran; this
                // used to be where all of it went, after the window was gone (now in
                // `WM_DESTROY`, see `release_window_resources`).
                let _step = crate::ui_activity::event(&crate::ui_activity::CLOSE_REST);
                drop(this);
            })
            .detach();
    }
}

impl PlatformWindow for WindowsWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.state.bounds()
    }

    fn is_maximized(&self) -> bool {
        self.state.is_maximized()
    }

    fn last_key_down_repeated(&self) -> bool {
        self.state.last_key_down_repeated.get()
    }

    fn text_is_alt_code(&self) -> bool {
        self.state.text_is_alt_code.get()
    }

    fn window_bounds(&self) -> WindowBounds {
        self.state.window_bounds()
    }

    /// get the logical size of the app's drawable area.
    ///
    /// Currently, GPUI uses the logical size of the app to handle mouse interactions (such as
    /// whether the mouse collides with other elements of GPUI).
    fn content_size(&self) -> Size<Pixels> {
        self.state.content_size()
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let hwnd = self.0.hwnd;
        let bounds = gpui::bounds(self.bounds().origin, size).to_device_pixels(self.scale_factor());
        let rect = calculate_window_rect(bounds, &self.state.border_offset);

        self.0
            .executor
            .spawn(async move {
                unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        bounds.origin.x.0,
                        bounds.origin.y.0,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOMOVE,
                    )
                    .context("unable to set window content size")
                    .log_err();
                }
            })
            .detach();
    }

    fn scale_factor(&self) -> f32 {
        self.state.scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        self.state.appearance.get()
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(self.state.display.get()))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        let scale_factor = self.scale_factor();
        let point = unsafe {
            let mut point: POINT = std::mem::zeroed();
            // Fails while the screen is locked (another desktop has the cursor): not an error
            // (Arke: logged as one on every lock).
            if let Err(err) = GetCursorPos(&mut point) {
                log::debug!("no cursor position: {err}");
            }
            // Arke: a window that is already destroyed (GPUI asks for the pointer while it
            // closes) fails with "invalid window handle"; only a live window is worth an error.
            if let Err(err) = ScreenToClient(self.0.hwnd, &mut point).ok()
                && IsWindow(Some(self.0.hwnd)).as_bool()
            {
                log::error!("failed to convert the pointer to client coordinates: {err}");
            }
            point
        };
        logical_point(point.x as f32, point.y as f32, scale_factor)
    }

    fn modifiers(&self) -> Modifiers {
        current_modifiers()
    }

    fn capslock(&self) -> Capslock {
        current_capslock()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.state.input_handler.set(Some(input_handler));
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.state.input_handler.take()
    }

    fn prompt(
        &self,
        level: PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<Receiver<usize>> {
        let (mut done_tx, done_rx) = oneshot::channel();
        let msg = msg.to_string();
        let detail_string = detail.map(|detail| detail.to_string());
        let answers = answers.to_vec();
        let dialog = crate::dialog::show_dialog(
            Some(self.0.dialog_owner.clone()),
            &self.0.executor,
            move |handle| {
                unsafe {
                    let mut config = TASKDIALOGCONFIG::default();
                    config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as _;
                    config.hwndParent = handle;
                    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
                    let title;
                    let main_icon;
                    match level {
                        PromptLevel::Info => {
                            title = windows::core::w!("Info");
                            main_icon = TD_INFORMATION_ICON;
                        }
                        PromptLevel::Warning => {
                            title = windows::core::w!("Warning");
                            main_icon = TD_WARNING_ICON;
                        }
                        PromptLevel::Critical => {
                            title = windows::core::w!("Critical");
                            main_icon = TD_ERROR_ICON;
                        }
                    };
                    config.pszWindowTitle = title;
                    config.Anonymous1.pszMainIcon = main_icon;
                    let instruction = HSTRING::from(msg);
                    config.pszMainInstruction = PCWSTR::from_raw(instruction.as_ptr());
                    let hints_encoded;
                    if let Some(ref hints) = detail_string {
                        hints_encoded = HSTRING::from(hints);
                        config.pszContent = PCWSTR::from_raw(hints_encoded.as_ptr());
                    };
                    let mut button_id_map = Vec::with_capacity(answers.len());
                    let mut buttons = Vec::new();
                    let mut btn_encoded = Vec::new();
                    for (index, btn) in answers.iter().enumerate() {
                        let encoded = HSTRING::from(btn.label().as_ref());
                        let button_id = match btn {
                            PromptButton::Ok(_) => IDOK.0,
                            PromptButton::Cancel(_) => IDCANCEL.0,
                            // the first few low integer values are reserved for known buttons
                            // so for simplicity we just go backwards from -1
                            PromptButton::Other(_) => -(index as i32) - 1,
                        };
                        button_id_map.push(button_id);
                        buttons.push(TASKDIALOG_BUTTON {
                            nButtonID: button_id,
                            pszButtonText: PCWSTR::from_raw(encoded.as_ptr()),
                        });
                        btn_encoded.push(encoded);
                    }
                    config.cButtons = buttons.len() as _;
                    config.pButtons = buttons.as_ptr();

                    config.pfCallback = Some(crate::dialog::task_dialog_callback);
                    config.lpCallbackData = button_id_map.contains(&IDCANCEL.0) as isize;
                    let mut res = std::mem::zeroed();
                    TaskDialogIndirect(&config, Some(&mut res), None, None)
                        .context("unable to create task dialog")?;
                    Ok(button_id_map.iter().position(|&button_id| button_id == res))
                }
            },
        );
        self.0
            .executor
            .spawn(async move {
                if let futures::future::Either::Left((result, _)) =
                    futures::future::select(dialog, done_tx.cancellation()).await
                    && let Some(Some(clicked)) = result
                        .context("native dialog thread stopped")
                        .and_then(|result| result)
                        .log_err()
                {
                    done_tx.send(clicked).ok();
                }
            })
            .detach();

        Some(done_rx)
    }

    fn activate(&self) {
        let hwnd = self.0.hwnd;
        if self.0.popup {
            // Arke: a popup is shown, never activated; focus stays in its parent.
            unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE).ok().log_err() };
            return;
        }
        let this = self.0.clone();
        self.0
            .executor
            .spawn(async move {
                this.set_window_placement().log_err();

                unsafe {
                    // If the window is minimized, restore it.
                    if IsIconic(hwnd).as_bool() {
                        ShowWindowAsync(hwnd, SW_RESTORE).ok().log_err();
                    }

                    SetActiveWindow(hwnd).ok();
                    SetFocus(Some(hwnd)).ok();
                }

                // premium ragebait by windows, this is needed because the window
                // must have received an input event to be able to set itself to foreground
                // so let's just simulate user input as that seems to be the most reliable way
                // some more info: https://gist.github.com/Aetopia/1581b40f00cc0cadc93a0e8ccb65dc8c
                // bonus: this bug also doesn't manifest if you have vs attached to the process
                let inputs = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_MENU,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                ..Default::default()
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_MENU,
                                dwFlags: KEYEVENTF_KEYUP,
                                ..Default::default()
                            },
                        },
                    },
                ];
                unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };

                // todo(windows)
                // crate `windows 0.56` reports true as Err
                unsafe { SetForegroundWindow(hwnd).as_bool() };
            })
            .detach();
    }

    fn request_attention(&self) {
        if self.is_active() {
            return;
        }

        let hwnd = self.0.hwnd;
        self.0
            .executor
            .spawn(async move {
                let info = FLASHWINFO {
                    cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                    hwnd,
                    dwFlags: FLASHW_ALL,
                    uCount: 1,
                    dwTimeout: 0,
                };
                unsafe { FlashWindowEx(&info).ok().log_err() };
            })
            .detach();
    }

    fn is_active(&self) -> bool {
        self.0.hwnd == unsafe { GetActiveWindow() }
    }

    fn visibility(&self) -> WindowVisibility {
        self.0.visibility()
    }

    fn is_hovered(&self) -> bool {
        self.state.hovered.get()
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.state.background_appearance.get()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        true
    }

    fn set_title(&mut self, title: &str) {
        unsafe { SetWindowTextW(self.0.hwnd, &HSTRING::from(title)) }
            .inspect_err(|e| log::error!("Set title failed: {e}"))
            .ok();
    }

    fn set_min_size(&self, min: Size<Pixels>) {
        self.state.min_size.set(Some(min));
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        self.state.background_appearance.set(background_appearance);
        let hwnd = self.0.hwnd;

        // using Dwm APIs for Mica and MicaAlt backdrops.
        // others follow the set_window_composition_attribute approach
        match background_appearance {
            WindowBackgroundAppearance::Opaque => {
                set_window_composition_attribute(hwnd, None, 0);
            }
            WindowBackgroundAppearance::Transparent => {
                set_window_composition_attribute(hwnd, None, 2);
            }
            WindowBackgroundAppearance::Blurred => {
                set_window_composition_attribute(hwnd, Some((0, 0, 0, 0)), 4);
            }
            WindowBackgroundAppearance::MicaBackdrop => {
                // DWMSBT_MAINWINDOW => MicaBase
                dwm_set_window_composition_attribute(hwnd, 2);
            }
            WindowBackgroundAppearance::MicaAltBackdrop => {
                // DWMSBT_TABBEDWINDOW => MicaAlt
                dwm_set_window_composition_attribute(hwnd, 4);
            }
            // Arke: DWMSBT_TRANSIENTWINDOW => Acrylic. Like Mica, Windows shows it opaque while
            // the window is inactive.
            WindowBackgroundAppearance::AcrylicBackdrop => {
                dwm_set_window_composition_attribute(hwnd, 3);
            }
        }
    }

    fn minimize(&self) {
        unsafe { ShowWindowAsync(self.0.hwnd, SW_MINIMIZE).ok().log_err() };
    }

    fn zoom(&self) {
        unsafe {
            if IsWindowVisible(self.0.hwnd).as_bool() {
                ShowWindowAsync(self.0.hwnd, SW_MAXIMIZE).ok().log_err();
            } else if let Some(mut status) = self.state.initial_placement.take() {
                status.state = WindowOpenState::Maximized;
                self.state.initial_placement.set(Some(status));
            }
        }
    }

    // Arke: the window follows the pointer, as if the title bar (`HTCAPTION`) had been pressed.
    // Posted rather than sent, since this runs inside the handler of a mouse move and the move
    // loop must not start in the middle of it. `WM_SYSCOMMAND` with `SC_MOVE | HTCAPTION` (the
    // title bar's drag) goes straight to `DefWindowProc`; a posted `WM_NCLBUTTONDOWN` would be
    // handed to the app as a press first, and the element under the pointer (a text box) takes
    // it, so the move never starts.
    fn start_window_move(&self) {
        let mut at = POINT::default();
        // SAFETY: `at` is a valid `POINT` that `GetCursorPos` fills in.
        if let Err(err) = unsafe { GetCursorPos(&mut at) } {
            log::debug!("no cursor position: {err}");
            return;
        }
        // SAFETY: releases the mouse capture of this thread; it takes no arguments.
        unsafe { ReleaseCapture().log_err() };
        // The screen position goes in the low and high words of `lparam`, as for `WM_SYSCOMMAND`.
        let lparam = LPARAM(((at.y as u16 as isize) << 16) | (at.x as u16 as isize));
        // SAFETY: posts a message to this window, which is valid for as long as `self`.
        unsafe {
            PostMessageW(
                Some(self.0.hwnd),
                WM_SYSCOMMAND,
                WPARAM((SC_MOVE | HTCAPTION) as usize),
                lparam,
            )
            .log_err();
        }
    }

    fn toggle_fullscreen(&self) {
        if unsafe { IsWindowVisible(self.0.hwnd).as_bool() } {
            self.0.toggle_fullscreen();
        } else if let Some(mut status) = self.state.initial_placement.take() {
            status.state = WindowOpenState::Fullscreen;
            self.state.initial_placement.set(Some(status));
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.state.is_fullscreen()
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.state.callbacks.request_frame.set(Some(callback));
    }

    // Arke: GPUI calls the frame waker whenever a window needs a frame, so the vsync thread can
    // stop ticking idle windows (see `frame_gate.rs`).
    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let frames = Arc::downgrade(&self.state.frames);
        Some(Rc::new(move || {
            if let Some(frames) = frames.upgrade() {
                frames.wake();
            }
        }))
    }

    // GPUI calls this without the frame waker when a window only needs a present.
    fn schedule_frame(&self) {
        self.state.frames.wake();
    }

    fn on_input(&self, mut callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        // Arke: noted while it runs, so a hit test arriving meanwhile doesn't ask the app (see
        // `begin_modal_drag`).
        self.state.callbacks.input.set(Some(Box::new(move |input| {
            let _dispatching = DispatchingInput::enter();
            callback(input)
        })));
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0
            .state
            .callbacks
            .active_status_change
            .set(Some(callback));
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.state.last_visibility.set(Some(self.0.visibility()));
        self.0.state.callbacks.visibility_change.set(Some(callback));
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0
            .state
            .callbacks
            .hovered_status_change
            .set(Some(callback));
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.state.callbacks.resize.set(Some(callback));
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.state.callbacks.display_changed.set(Some(callback));
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.state.callbacks.moved.set(Some(callback));
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.state.callbacks.should_close.set(Some(callback));
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.state.callbacks.close.set(Some(callback));
    }

    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {}

    fn on_hit_test_window_control_at(&self, callback: Box<dyn FnMut(Point<Pixels>) -> Option<WindowControlArea>>) {
        self.0
            .state
            .callbacks
            .hit_test_window_control
            .set(Some(callback));
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0
            .state
            .callbacks
            .appearance_changed
            .set(Some(callback));
    }

    fn draw(&self, scene: &Scene) {
        // zed#63821: the renderer keeps the Windows 10 top border row clear.
        let top_border_height = self.top_border_height();
        // Arke: the swap chain takes the window's size here, once per frame, rather than on every
        // `WM_SIZE` (see `DirectXRenderer::resize`, #1340).
        let resized = self.state.renderer.borrow_mut().apply_pending_resize();
        if let Err(e) = resized {
            log::error!("Failed to resize renderer, invalidating devices: {}", e);
            self.state
                .invalidate_devices
                .store(true, std::sync::atomic::Ordering::Release);
            // Arke: the vsync thread handles it, so it must not be asleep.
            self.state.frames.wake();
            return;
        }
        self.state
            .renderer
            .borrow_mut()
            .draw(
                scene,
                self.state.background_appearance.get(),
                top_border_height,
            )
            .log_err();
        // Arke: a window that presented gets one more tick, which serves anything GPUI deferred
        // meanwhile (a request that came in during a synchronous draw) before it goes idle.
        self.state.frames.wake();
    }

    #[cfg(feature = "test-support")]
    fn render_to_image(&self, scene: &Scene) -> anyhow::Result<image::RgbaImage> {
        self.state
            .renderer
            .borrow_mut()
            .render_to_image(scene, self.state.background_appearance.get())
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.state.renderer.borrow().sprite_atlas()
    }

    fn get_raw_handle(&self) -> HWND {
        self.0.hwnd
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.state.renderer.borrow().gpu_specs().log_err()
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        // Arke: the same point as at the start of a composition (`events.rs`).
        let caret_position = crate::events::ime_caret_point(bounds, self.state.scale_factor.get());

        self.0.update_ime_position(self.0.hwnd, caret_position);
    }

    fn play_system_bell(&self) {
        // MB_OK: The sound specified as the Windows Default Beep sound.
        let _ = unsafe { MessageBeep(MB_OK) };
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        // Arke: without uiautomationcore.dll (missing on some stripped Windows installs) the
        // adapter could never answer a screen reader, and its first call into the DLL, which is
        // delay-loaded, would end the process. With no adapter every a11y path here is a no-op.
        // See third_party/README.md.
        // SAFETY: maps the DLL as data from the system folder only (nothing runs, so it is
        // cheap) and unmaps it again; nothing is called in it.
        match unsafe {
            LoadLibraryExW(
                windows::core::w!("uiautomationcore.dll"),
                None,
                LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_AS_DATAFILE,
            )
        } {
            Ok(module) => {
                let _ = unsafe { FreeLibrary(module) };
            }
            Err(_) => {
                log::info!("uiautomationcore.dll is missing; screen reader support is off");
                return;
            }
        }
        let action_handler = A11yActionHandler(callbacks.action);
        // Whether the window is active, as `WM_ACTIVATE` will report it from now on. The first
        // `WM_ACTIVATE` usually comes before this, while there is no adapter to tell, and the
        // window isn't always the foreground one yet at this point; when it becomes so, no second
        // `WM_ACTIVATE` follows. Asking for the foreground window here left the adapter thinking
        // the window never had focus, so screen readers were given no focused element at all.
        let is_focused = self.is_active();

        let adapter = accesskit_windows::Adapter::new(
            accesskit_windows::HWND(self.0.hwnd.0),
            is_focused,
            action_handler,
        );

        let activation_handler = A11yActivationHandler {
            callback: callbacks.activation,
        };

        *self.state.a11y.borrow_mut() = Some(A11yState {
            adapter,
            activation_handler,
            told_focused: is_focused,
        });
        self.show_pending();
    }

    fn show_deferred(&self) {
        self.show_pending();
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        // Arke: the adapter is told the window's focus by `WM_ACTIVATE`, which skips telling it
        // while the adapter is borrowed (a screen reader asking for the tree as the window comes
        // up). It then believed the window never had focus and raised no focus events: NVDA,
        // running before the window opened, read nothing as the keyboard moved through the list
        // (only its first focus). Each update first makes it agree with the window again.
        let active = self.state.active.get();
        let focus_events = {
            let mut a11y = self.state.a11y.borrow_mut();
            a11y.as_mut().and_then(|a11y| {
                if a11y.told_focused == active {
                    return None;
                }
                a11y.told_focused = active;
                log::info!("a11y: window focus {active} told late");
                a11y.adapter.update_window_focus_state(active)
            })
        };
        if let Some(events) = focus_events {
            events.raise();
        }
        let events = {
            let mut a11y = self.state.a11y.borrow_mut();
            a11y.as_mut()
                .and_then(|a11y| a11y.adapter.update_if_active(|| tree_update))
        };
        // The borrow must be dropped before raising events, because
        // `events.raise()` calls `UiaRaiseAutomationPropertyChangedEvent`
        // which may send a nested `WM_GETOBJECT` back into this window
        // procedure, re-entering `handle_wm_getobject` which also borrows
        // `self.state.a11y`.
        if let Some(events) = events {
            events.raise();
        }
    }

    fn a11y_update_window_bounds(&self) {
        // Windows UIA handles window bounds tracking automatically.
    }
}

pub(crate) struct A11yState {
    pub(crate) adapter: accesskit_windows::Adapter,
    pub(crate) activation_handler: A11yActivationHandler,
    /// Arke: whether the adapter was last told the window is focused (see `a11y_tree_update`).
    pub(crate) told_focused: bool,
}

pub(crate) struct A11yActivationHandler {
    callback: Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>,
}

impl accesskit::ActivationHandler for A11yActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.callback)()
    }
}

struct A11yActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for A11yActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

#[implement(IDropTarget)]
struct WindowsDragDropHandler(
    pub Rc<WindowsWindowInner>,
    /// The files as the source listed them when the drag entered.
    RefCell<SmallVec<[PathBuf; 2]>>,
    /// Arke: the keys last reported to GPUI from the drag's key state (`drop_effect.rs`).
    Cell<Option<Modifiers>>,
);

impl WindowsDragDropHandler {
    fn handle_drag_drop(&self, input: PlatformInput) {
        if let Some(mut func) = self.0.state.callbacks.input.take() {
            func(input);
            self.0.state.callbacks.input.set(Some(func));
        }
    }

    /// Arke: tells GPUI the keys held during the drag, when they changed. Another program has
    /// the keyboard while it drags, so the window hears them from nowhere else (#609).
    fn report_keys(&self, keys: MODIFIERKEYS_FLAGS) {
        let modifiers = crate::drop_effect::drag_modifiers(keys);
        if self.2.replace(Some(modifiers)) == Some(modifiers) {
            return;
        }
        let capslock = self
            .0
            .state
            .last_reported_capslock
            .get()
            .unwrap_or_else(current_capslock);
        self.handle_drag_drop(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers,
            capslock,
        }));
    }
}

/// The files a data object lists (`CF_HDROP`); else, when it describes virtual files, the marker
/// path of those; else, when it lists files but names none, the marker of a drop for the shell
/// to take (see `virtual_drop.rs`); else, when it makes the files it lists only after the drop,
/// the marker of virtual files too; else `None`.
pub(crate) unsafe fn dropped_paths(idata_obj: &IDataObject) -> Option<SmallVec<[PathBuf; 2]>> {
    let listed = unsafe { listed_paths(idata_obj) };
    let marker = |root: &str| SmallVec::from_elem(PathBuf::from(root), 1);
    match listed {
        Some(paths) if !paths.is_empty() => Some(paths),
        listed => {
            if crate::virtual_drop::offers_virtual_files(idata_obj) {
                Some(marker(crate::virtual_drop::VIRTUAL_DROP_ROOT))
            } else if listed.is_some() {
                Some(marker(crate::virtual_drop::SHELL_DROP_ROOT))
            } else {
                // Refused now, but made once the drop has returned (a browser's download): the
                // app asks for them in the background, as for virtual files.
                crate::virtual_drop::makes_files_later(idata_obj)
                    .then(|| marker(crate::virtual_drop::VIRTUAL_DROP_ROOT))
            }
        }
    }
}

/// The files a data object lists (`CF_HDROP`), or `None` if it lists none.
unsafe fn listed_paths(idata_obj: &IDataObject) -> Option<SmallVec<[PathBuf; 2]>> {
    let config = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut() as _,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as _,
    };
    unsafe {
        // Arke: a source can say it has no CF_HDROP here and still list it and hand it over
        // (WinSCP, #699), so its list of formats is asked before giving up.
        if idata_obj.QueryGetData(&config as _) != S_OK
            && !crate::virtual_drop::lists_files(idata_obj)
        {
            return None;
        }
        // Arke: some sources (WeChat) say they have CF_HDROP while the drag passes over but only
        // hand it over on the drop (#482); that refusal isn't an error.
        let mut idata = match idata_obj.GetData(&config as _) {
            Ok(idata) => idata,
            Err(err) if err.code() == windows::Win32::Foundation::DV_E_FORMATETC => {
                log::debug!("drop source holds CF_HDROP back until the drop: {err}");
                return None;
            }
            Err(err) => {
                log::error!("reading the dropped files: {err}");
                return None;
            }
        };
        if idata.u.hGlobal.is_invalid() {
            return None;
        }
        let hdrop = HDROP(idata.u.hGlobal.0);
        let mut paths = SmallVec::<[PathBuf; 2]>::new();
        with_file_names(hdrop, |file_name| {
            if let Some(path) = PathBuf::from_str(&file_name).log_err() {
                paths.push(path);
            }
        });
        ReleaseStgMedium(&mut idata);
        Some(paths)
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for WindowsDragDropHandler_Impl {
    fn DragEnter(
        &self,
        pdataobj: windows::core::Ref<IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // Arke: OLE calls the drop target outside any message GPUI sees (see `ui_activity.rs`).
        let _busy = crate::ui_activity::event(&crate::ui_activity::DRAG_ENTER);
        unsafe {
            let idata_obj = pdataobj.ok()?;
            let cursor_position = POINT { x: pt.x, y: pt.y };
            if let Some(paths) = dropped_paths(idata_obj) {
                // Arke: what the source allows comes in; the effect a drop here would have goes
                // back, as the app answers with the keys held (`drop_effect.rs`, #609).
                let allowed = *pdweffect;
                *self.1.borrow_mut() = paths.clone();
                let mut cursor_position = cursor_position;
                ScreenToClient(self.0.hwnd, &mut cursor_position)
                    .ok()
                    .log_err();
                let scale_factor = self.0.state.scale_factor.get();
                let input = PlatformInput::FileDrop(FileDropEvent::Entered {
                    position: logical_point(
                        cursor_position.x as f32,
                        cursor_position.y as f32,
                        scale_factor,
                    ),
                    paths: ExternalPaths(paths),
                });
                self.2.set(None);
                self.report_keys(grfkeystate);
                // Arke: a right-button drag asks on the drop (#667).
                crate::drop_effect::note_button(grfkeystate);
                *pdweffect = crate::drop_effect::ask(allowed, || self.handle_drag_drop(input));
            } else {
                *pdweffect = DROPEFFECT_NONE;
                crate::virtual_drop::log_formats(idata_obj);
            }
            self.0
                .drop_target_helper
                .DragEnter(self.0.hwnd, idata_obj, &cursor_position, *pdweffect)
                .log_err();
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let _busy = crate::ui_activity::event(&crate::ui_activity::DRAG_OVER);
        let screen_position = POINT { x: pt.x, y: pt.y };
        let mut cursor_position = screen_position;
        unsafe {
            ScreenToClient(self.0.hwnd, &mut cursor_position)
                .ok()
                .log_err();
        }
        let scale_factor = self.0.state.scale_factor.get();
        let input = PlatformInput::FileDrop(FileDropEvent::Pending {
            position: logical_point(
                cursor_position.x as f32,
                cursor_position.y as f32,
                scale_factor,
            ),
        });
        // Arke: the keys first, then the move, whose handlers say what a drop would do
        // (`drop_effect.rs`, #609); the cursor shows that.
        self.report_keys(grfkeystate);
        crate::drop_effect::note_button(grfkeystate);
        unsafe {
            let allowed = *pdweffect;
            *pdweffect = crate::drop_effect::ask(allowed, || self.handle_drag_drop(input));
            self.0
                .drop_target_helper
                .DragOver(&screen_position, *pdweffect)
                .log_err();
        }

        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        let _busy = crate::ui_activity::event(&crate::ui_activity::DRAG_LEAVE);
        unsafe {
            self.0.drop_target_helper.DragLeave().log_err();
        }
        let input = PlatformInput::FileDrop(FileDropEvent::Exited);
        self.handle_drag_drop(input);
        self.2.set(None);
        crate::drop_effect::drag_ended();

        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: windows::core::Ref<IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let busy = crate::ui_activity::event(&crate::ui_activity::DROP);
        let idata_obj = pdataobj.ok()?;
        let mut cursor_position = POINT { x: pt.x, y: pt.y };
        // Arke: what the source allows, for the app to keep to (`drop_effect.rs`).
        // SAFETY: OLE passes a valid pointer.
        let allowed = unsafe { *pdweffect };
        unsafe {
            // Arke: always reported as a copy, whatever Arke does: Arke moves the files itself,
            // and a source told "moved" may delete them.
            *pdweffect = DROPEFFECT_COPY;
            self.0
                .drop_target_helper
                .Drop(idata_obj, &cursor_position, *pdweffect)
                .log_err();
            ScreenToClient(self.0.hwnd, &mut cursor_position)
                .ok()
                .log_err();
        }
        let scale_factor = self.0.state.scale_factor.get();
        let position = logical_point(
            cursor_position.x as f32,
            cursor_position.y as f32,
            scale_factor,
        );
        // Ask for the files again: some sources only make them now. An archive manager (7-Zip,
        // NanaZip) lists placeholder paths while the drag is under way, extracts to a temp folder
        // when asked after the button is released, and deletes that folder once the drop
        // returns. When the list changed, the drag is entered again with it, so the drop sees
        // the real files (and can take them before this returns).
        // Arke: unless they aren't there yet and the drop can wait for them, asking in the
        // background (`drop_effect.rs`, #2596).
        let waits = crate::drop_effect::drop_may_wait()
            && self.1.borrow().iter().any(|path| !path.exists());
        if !waits
            && let Some(paths) = unsafe { dropped_paths(idata_obj) }
            && *self.1.borrow() != paths
        {
            *self.1.borrow_mut() = paths.clone();
            self.handle_drag_drop(PlatformInput::FileDrop(FileDropEvent::Exited));
            self.handle_drag_drop(PlatformInput::FileDrop(FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths),
            }));
        }
        crate::virtual_drop::log_drop(idata_obj, &self.1.borrow());
        // Arke: the keys held as the button was released decide what the drop does (#609).
        self.report_keys(grfkeystate);
        self.2.set(None);
        let input = PlatformInput::FileDrop(FileDropEvent::Submit { position });
        crate::drop_effect::dropping(allowed, || {
            let paths = self.1.borrow().clone();
            if waits
                || crate::virtual_drop::is_virtual_drop(&paths)
                || crate::virtual_drop::is_shell_drop(&paths)
            {
                // Virtual files, files to wait for, or a drop for the shell: the drop handler
                // takes the data object.
                crate::virtual_drop::offered_while(idata_obj, || self.handle_drag_drop(input));
            } else {
                self.handle_drag_drop(input);
            }
        });
        // Arke: messages are handled during the wait, each marked as busy on its own.
        drop(busy);
        if let Some(wait) = crate::virtual_drop::take_wait() {
            wait();
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ClickState {
    button: Cell<MouseButton>,
    last_click: Cell<Instant>,
    last_position: Cell<Point<DevicePixels>>,
    double_click_spatial_tolerance_width: Cell<i32>,
    double_click_spatial_tolerance_height: Cell<i32>,
    double_click_interval: Cell<Duration>,
    pub(crate) current_count: Cell<usize>,
}

impl ClickState {
    pub fn new() -> Self {
        let double_click_spatial_tolerance_width = unsafe { GetSystemMetrics(SM_CXDOUBLECLK) };
        let double_click_spatial_tolerance_height = unsafe { GetSystemMetrics(SM_CYDOUBLECLK) };
        let double_click_interval = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);

        ClickState {
            button: Cell::new(MouseButton::Left),
            last_click: Cell::new(Instant::now()),
            last_position: Cell::new(Point::default()),
            double_click_spatial_tolerance_width: Cell::new(double_click_spatial_tolerance_width),
            double_click_spatial_tolerance_height: Cell::new(double_click_spatial_tolerance_height),
            double_click_interval: Cell::new(double_click_interval),
            current_count: Cell::new(0),
        }
    }

    /// update self and return the needed click count
    pub fn update(&self, button: MouseButton, new_position: Point<DevicePixels>) -> usize {
        if self.button.get() == button && self.is_double_click(new_position) {
            self.current_count.update(|it| it + 1);
        } else {
            self.current_count.set(1);
        }
        self.last_click.set(Instant::now());
        self.last_position.set(new_position);
        self.button.set(button);

        self.current_count.get()
    }

    pub fn system_update(&self, wparam: usize) {
        match wparam {
            // SPI_SETDOUBLECLKWIDTH
            29 => self
                .double_click_spatial_tolerance_width
                .set(unsafe { GetSystemMetrics(SM_CXDOUBLECLK) }),
            // SPI_SETDOUBLECLKHEIGHT
            30 => self
                .double_click_spatial_tolerance_height
                .set(unsafe { GetSystemMetrics(SM_CYDOUBLECLK) }),
            // SPI_SETDOUBLECLICKTIME
            32 => self
                .double_click_interval
                .set(Duration::from_millis(unsafe { GetDoubleClickTime() } as u64)),
            _ => {}
        }
    }

    #[inline]
    fn is_double_click(&self, new_position: Point<DevicePixels>) -> bool {
        let diff = self.last_position.get() - new_position;

        self.last_click.get().elapsed() < self.double_click_interval.get()
            && diff.x.0.abs() <= self.double_click_spatial_tolerance_width.get()
            && diff.y.0.abs() <= self.double_click_spatial_tolerance_height.get()
    }

    /// Arke (#1754): the system's double-click time and rectangle, as last read (they follow
    /// `system_update`), for the title bar's own count ([`CaptionClicks`]).
    pub(crate) fn system_rule(&self) -> DoubleClickRule {
        DoubleClickRule {
            interval_ms: u32::try_from(self.double_click_interval.get().as_millis())
                .unwrap_or(u32::MAX),
            width: self.double_click_spatial_tolerance_width.get(),
            height: self.double_click_spatial_tolerance_height.get(),
        }
    }
}

/// Arke (#1754): what makes two presses a double click to the system: the second comes less than
/// `interval_ms` after the first (by their message times), inside a `width` by `height` rectangle
/// centered on it (`GetDoubleClickTime`, `SM_CXDOUBLECLK`, `SM_CYDOUBLECLK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DoubleClickRule {
    pub interval_ms: u32,
    pub width: i32,
    pub height: i32,
}

/// Arke (#1754): what a left press on the title bar (`HTCAPTION`) is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptionPress {
    /// A single press, which may start a double click: the system's move loop gets it.
    Single,
    /// The second press of a double click, which the system reported as one
    /// (`WM_NCLBUTTONDBLCLK`): it maximizes or restores the window.
    Double,
    /// The second press of a double click by the system's own rule ([`DoubleClickRule`]) that
    /// the system reported as a single press (`WM_NCLBUTTONDOWN`). Seen with a double click a
    /// program sends with `SendInput` (both presses and releases in one batch, no time between
    /// them, no move): left to the system it started the move loop instead, and the window
    /// wasn't maximized. Arke takes it as the double click it is.
    Missed,
}

/// Arke (#1754): the left presses on the title bar, so a double click there that the system
/// reported as two single presses is still one ([`CaptionPress::Missed`]).
#[derive(Debug, Default)]
pub(crate) struct CaptionClicks {
    /// The last press that may start a double click: its message time and point on the screen.
    last: Cell<Option<(u32, POINT)>>,
}

impl CaptionClicks {
    /// A left press on the title bar at `at` (screen pixels) with message time `time`;
    /// `reported_double` when the system sent it as `WM_NCLBUTTONDBLCLK`. As the system does, the
    /// press after a double click starts over.
    pub(crate) fn press(
        &self,
        reported_double: bool,
        time: u32,
        at: POINT,
        rule: DoubleClickRule,
    ) -> CaptionPress {
        let last = self.last.take();
        if reported_double {
            return CaptionPress::Double;
        }
        if last.is_some_and(|last| pairs(last, (time, at), rule)) {
            return CaptionPress::Missed;
        }
        self.last.set(Some((time, at)));
        CaptionPress::Single
    }

    /// A left press in the client area at `at` with message time `time`. Returns whether it is
    /// the second press of a double click begun on the title bar: the system's hit test found
    /// the client area there this time, and the app is asked what is there. Either way no double
    /// click on the title bar goes on from it.
    pub(crate) fn press_in_client(&self, time: u32, at: POINT, rule: DoubleClickRule) -> bool {
        self.last
            .take()
            .is_some_and(|last| pairs(last, (time, at), rule))
    }

    /// A left press on the frame or a caption button: no double click on the title bar goes on.
    pub(crate) fn forget(&self) {
        self.last.set(None);
    }
}

/// Whether the press `second` (message time, screen point) makes a double click with `first`
/// under `rule`. Message times wrap around after 49.7 days.
fn pairs(first: (u32, POINT), second: (u32, POINT), rule: DoubleClickRule) -> bool {
    let ((then, from), (now, to)) = (first, second);
    now.wrapping_sub(then) < rule.interval_ms
        && (to.x - from.x).abs() <= rule.width / 2
        && (to.y - from.y).abs() <= rule.height / 2
}

#[derive(Copy, Clone)]
struct StyleAndBounds {
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct WINDOWCOMPOSITIONATTRIBDATA {
    attrib: u32,
    pv_data: *mut std::ffi::c_void,
    cb_data: usize,
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

type Color = (u8, u8, u8, u8);

#[derive(Debug, Default, Clone)]
pub(crate) struct WindowBorderOffset {
    pub(crate) width_offset: Cell<i32>,
    pub(crate) height_offset: Cell<i32>,
}

impl WindowBorderOffset {
    pub(crate) fn update(&self, hwnd: HWND) -> anyhow::Result<()> {
        let window_rect = unsafe {
            let mut rect = std::mem::zeroed();
            GetWindowRect(hwnd, &mut rect)?;
            rect
        };
        let client_rect = unsafe {
            let mut rect = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect)?;
            rect
        };
        self.width_offset
            .set((window_rect.right - window_rect.left) - (client_rect.right - client_rect.left));
        self.height_offset
            .set((window_rect.bottom - window_rect.top) - (client_rect.bottom - client_rect.top));
        Ok(())
    }
}

#[derive(Clone)]
struct WindowOpenStatus {
    placement: WINDOWPLACEMENT,
    state: WindowOpenState,
}

#[derive(Clone, Copy)]
enum WindowOpenState {
    Maximized,
    Fullscreen,
    Windowed,
}

/// Arke: the class of normal windows, which other programs find Arke's windows by
/// (`ahk_class ArkeWindow`). Upstream registers every window as `Zed::Window`.
const WINDOW_CLASS_NAME: PCWSTR = w!("ArkeWindow");
/// Arke: the class of every other kind (menus, tooltips, dialogs), so a search for
/// `ArkeWindow` never lands on a popup.
const POPUP_CLASS_NAME: PCWSTR = w!("ArkeWindow.Popup");

/// Arke: the class a window of `kind` is made with.
fn window_class_for(kind: &WindowKind) -> PCWSTR {
    if matches!(kind, WindowKind::Normal) {
        WINDOW_CLASS_NAME
    } else {
        POPUP_CLASS_NAME
    }
}

fn register_window_class(icon_handle: HICON) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for class in [WINDOW_CLASS_NAME, POPUP_CLASS_NAME] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hIcon: icon_handle,
                lpszClassName: PCWSTR(class.as_ptr()),
                style: CS_HREDRAW | CS_VREDRAW,
                hInstance: get_module_handle().into(),
                hbrBackground: unsafe { CreateSolidBrush(COLORREF(0x00000000)) },
                ..Default::default()
            };
            unsafe { RegisterClassW(&wc) };
        }
    });
}

/// Arke: `COPYDATASTRUCT::dwData` of the integration API's `WM_COPYDATA` messages ("ARKE"), both
/// requests and replies.
pub const COPYDATA_ID: usize = 0x454B_5241;

/// Answers a `WM_COPYDATA` request: the window it was sent to (HWND) and the request bytes, to the
/// reply bytes.
type CopyDataHandler = Box<dyn Fn(isize, &[u8]) -> Option<Vec<u8>> + Send + Sync>;

static COPYDATA_HANDLER: std::sync::OnceLock<CopyDataHandler> = std::sync::OnceLock::new();

/// How long a reply waits for the sender's window to take it.
const COPYDATA_REPLY_TIMEOUT_MS: u32 = 5000;

/// Arke: answers `WM_COPYDATA` messages tagged [`COPYDATA_ID`] sent to any of this process's
/// windows. `handler` gets the HWND the message was sent to and the request bytes, and returns
/// the reply bytes (`None`: not answered, the message gets the default handling). The reply goes
/// straight back to the sender's window (the message's `wParam`) as a `WM_COPYDATA` tagged
/// [`COPYDATA_ID`], before the message returns `TRUE`, as Total Commander does.
///
/// The handler runs inside the window procedure, on the UI thread, at any point GPUI lets Windows
/// deliver a sent message: it must not touch GPUI's app or entities. Only the first handler set
/// is kept.
pub fn set_copydata_handler(
    handler: impl Fn(isize, &[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) {
    let _ = COPYDATA_HANDLER.set(Box::new(handler));
}

/// Runs as one of this process's windows is destroyed, with its HWND.
type DestroyHandler = Box<dyn Fn(isize) + Send + Sync>;

static DESTROY_HANDLER: std::sync::OnceLock<DestroyHandler> = std::sync::OnceLock::new();

/// Arke: `handler` runs with the HWND of each of this process's windows as it is destroyed
/// (`WM_DESTROY`), while the window still exists: what the app set on a window that Windows
/// keeps until it is taken off again (the taskbar's relaunch properties) is taken off there.
///
/// Like [`set_copydata_handler`]'s, the handler runs inside the window procedure, on the UI
/// thread: it must not touch GPUI's app or entities. Only the first handler set is kept.
pub fn set_destroy_handler(handler: impl Fn(isize) + Send + Sync + 'static) {
    let _ = DESTROY_HANDLER.set(Box::new(handler));
}

/// Arke: a `WM_COPYDATA` for [`set_copydata_handler`]; `None` leaves the message to the default
/// handling.
unsafe fn answer_copydata(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    let handler = COPYDATA_HANDLER.get()?;
    let data = lparam.0 as *const COPYDATASTRUCT;
    if data.is_null() {
        return None;
    }
    // SAFETY: for WM_COPYDATA, lParam points to a COPYDATASTRUCT valid during the message.
    let data = unsafe { &*data };
    if data.dwData != COPYDATA_ID {
        return None;
    }
    let request: &[u8] = if data.lpData.is_null() || data.cbData == 0 {
        &[]
    } else {
        // SAFETY: lpData holds cbData bytes, valid during the message.
        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) }
    };
    let reply = handler(hwnd.0 as isize, request)?;
    let sender = HWND(wparam.0 as *mut _);
    let len = u32::try_from(reply.len()).ok();
    if let Some(len) = len
        && !sender.is_invalid()
        && sender != hwnd
        && unsafe { IsWindow(Some(sender)) }.as_bool()
    {
        let answer = COPYDATASTRUCT {
            dwData: COPYDATA_ID,
            cbData: len,
            lpData: reply.as_ptr() as *mut _,
        };
        // A timeout, so a sender that stopped answering can't hang this window.
        unsafe {
            SendMessageTimeoutW(
                sender,
                WM_COPYDATA,
                WPARAM(hwnd.0 as usize),
                LPARAM(&answer as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                COPYDATA_REPLY_TIMEOUT_MS,
                None,
            )
        };
    }
    Some(LRESULT(1))
}

unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Arke: the UI thread is busy with this message until it returns (see `ui_activity.rs`).
    let _busy = crate::ui_activity::message(msg);
    if msg == WM_NCCREATE {
        let window_params = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let window_creation_context = window_params.lpCreateParams as *mut WindowCreateContext;
        let window_creation_context = unsafe { &mut *window_creation_context };
        return match WindowsWindowInner::new(window_creation_context, hwnd, window_params) {
            Ok(window_state) => {
                let weak = Box::new(Rc::downgrade(&window_state));
                unsafe { set_window_long(hwnd, GWLP_USERDATA, Box::into_raw(weak) as isize) };
                window_creation_context.inner = Some(Ok(window_state));
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            Err(error) => {
                window_creation_context.inner = Some(Err(error));
                LRESULT(0)
            }
        };
    }

    // Arke: the integration API. It never touches the window state, which may be borrowed.
    if msg == WM_COPYDATA
        && let Some(answer) = unsafe { answer_copydata(hwnd, wparam, lparam) }
    {
        return answer;
    }

    // Arke: the app's cleanup for a window going away (see `set_destroy_handler`). It never
    // touches the window state either; the message then goes on as usual.
    if msg == WM_DESTROY
        && let Some(handler) = DESTROY_HANDLER.get()
    {
        handler(hwnd.0 as isize);
    }

    let ptr = unsafe { get_window_long(hwnd, GWLP_USERDATA) } as *mut Weak<WindowsWindowInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let inner = unsafe { &*ptr };
    let result = if let Some(inner) = inner.upgrade() {
        if msg == WM_NCDESTROY {
            inner.dialog_owner.close();
        }
        inner.handle_msg(hwnd, msg, wparam, lparam)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    };

    if msg == WM_NCDESTROY {
        unsafe { set_window_long(hwnd, GWLP_USERDATA, 0) };
        unsafe { drop(Box::from_raw(ptr)) };
    }

    result
}

/// Arke: lets mouse input through a popup (`WindowKind::AnchoredPopup`) to the window below it in
/// this thread, as while a closed menu fades out, or stops letting it through. `hwnd` is the
/// popup's window handle; other windows are left alone.
pub fn set_popup_mouse_passthrough(hwnd: isize, passthrough: bool) {
    if let Some(window) = window_from_hwnd(HWND(hwnd as _))
        && window.popup
    {
        window.mouse_passthrough.set(passthrough);
    }
}

/// Arke: where popup `hwnd` (`WindowKind::AnchoredPopup`) takes the mouse: `(left, top, right,
/// bottom)` in its client area's physical pixels, right and bottom exclusive. Elsewhere (the room
/// left around a menu's panel for its shadow) presses and moves go to the window below in this
/// thread, as if the popup weren't there. `None` makes all of it take the mouse again. Other
/// windows are left alone.
pub fn set_popup_hit_area(hwnd: isize, area: Option<(i32, i32, i32, i32)>) {
    if let Some(window) = window_from_hwnd(HWND(hwnd as _))
        && window.popup
    {
        window.hit_area.set(area.map(|(left, top, right, bottom)| RECT {
            left,
            top,
            right,
            bottom,
        }));
    }
}

/// Arke: if window `hwnd` (one of this process's GPUI windows) is minimized, gives back what its
/// swap chain holds: the buffers shrink to one pixel and the depth buffer goes
/// (`DirectXRenderer::release_surface`). For a 2560x1600 window that is about 50 MB, which on a
/// GPU that shares system memory is the process's own. Restoring the window gives the swap chain
/// its size again and draws the first frame in full (`handle_size_msg`), which costs a
/// `ResizeBuffers` and a frame without cached views: meant for when the system is short of
/// memory, not for every minimize. Whether the swap chain was given back now (not when the window
/// isn't minimized, already gave it back, or is drawing). UI thread.
pub fn release_minimized_surface(hwnd: isize) -> bool {
    let hwnd = HWND(hwnd as _);
    let Some(window) = window_from_hwnd(hwnd) else {
        return false;
    };
    let minimized = unsafe { IsIconic(hwnd) }.as_bool();
    if !window.state.surface_release.may_release(minimized) {
        return false;
    }
    let Ok(mut renderer) = window.state.renderer.try_borrow_mut() else {
        return false;
    };
    if let Err(error) = renderer.release_surface() {
        // As a failed resize before a frame (`draw`): the devices are made again, at this size.
        log::error!("Failed to shrink a minimized window's swap chain, invalidating devices: {error}");
        window
            .state
            .invalidate_devices
            .store(true, std::sync::atomic::Ordering::Release);
        window.state.frames.wake();
    }
    drop(renderer);
    // Even after a failure: the swap chain may have been resized before it, and the restore then
    // gives it the window's size either way.
    window.state.surface_release.released();
    true
}

/// Arke: whether a minimized window gave its swap chain back ([`release_minimized_surface`]), so
/// that restoring it makes the swap chain again at the window's size.
#[derive(Default)]
pub(crate) struct SurfaceRelease(Cell<bool>);

impl SurfaceRelease {
    /// Whether a window that is `minimized` or not may give its swap chain back now: only a
    /// minimized one, and once until it is restored.
    fn may_release(&self, minimized: bool) -> bool {
        minimized && !self.0.get()
    }

    /// The swap chain was given back.
    fn released(&self) {
        self.0.set(true);
    }

    /// The window is shown at its size again: whether its swap chain was given back meanwhile, so
    /// it is to take the window's size and the first frame is to be drawn in full. Once per
    /// release.
    pub(crate) fn take_on_restore(&self) -> bool {
        self.0.replace(false)
    }
}

thread_local! {
    /// Arke: an OLE drag started from inside GPUI's event dispatch is running on this thread.
    static IN_MODAL_DRAG: Cell<bool> = const { Cell::new(false) };
}

/// Arke: marks this thread as running Windows' modal drag loop (`DoDragDrop`) until the guard is
/// dropped. The loop is entered from inside GPUI's event dispatch, so the app is borrowed and
/// asking it where the window controls are can only fail: each `WM_NCHITTEST` (every mouse move
/// over the window) logged a "RefCell already borrowed" error (#338, #343). Meanwhile the hit
/// test answers without asking; nothing during a drag is a title bar or a caption button.
pub fn begin_modal_drag() -> ModalDragGuard {
    IN_MODAL_DRAG.with(|d| d.set(true));
    // A finger drags with the mouse pointer under it and its left button held: Windows' loop
    // follows those and reads no finger (#1621).
    if let Some(at) = crate::touch_contact() {
        crate::nudge_cursor_to(at);
        crate::hold_button(true);
    }
    // The loop waits for the mouse, which may be over another program the whole time: the UI
    // thread is answering, not stuck in the message that started the drag (see `ui_activity.rs`).
    crate::ui_activity::idle();
    ModalDragGuard(())
}

/// Ends the modal drag mark when dropped (see [`begin_modal_drag`]).
#[must_use]
pub struct ModalDragGuard(());

impl Drop for ModalDragGuard {
    fn drop(&mut self) {
        IN_MODAL_DRAG.with(|d| d.set(false));
        crate::hold_button(false);
    }
}

thread_local! {
    /// Arke: how many input callbacks are running on this thread (nested ones included).
    static DISPATCHING_INPUT: Cell<u32> = const { Cell::new(0) };
}

/// Arke: marks an input callback as running. The app is borrowed for as long as one runs, so a
/// `WM_NCHITTEST` that something inside it lets through (a message loop run by a handler, such as
/// Windows' drag loop) can't ask the app where the window controls are: that only failed and
/// logged a "RefCell already borrowed" error on every mouse move (#338, #343).
struct DispatchingInput;

impl DispatchingInput {
    fn enter() -> Self {
        DISPATCHING_INPUT.with(|n| n.set(n.get() + 1));
        Self
    }
}

impl Drop for DispatchingInput {
    fn drop(&mut self) {
        DISPATCHING_INPUT.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// Whether Windows' modal drag loop of a drag out runs on this thread.
pub(crate) fn in_modal_drag_loop() -> bool {
    IN_MODAL_DRAG.with(Cell::get)
}

/// Whether asking the app for a hit test now could only fail: in Windows' modal drag loop, or
/// inside an input callback.
pub(crate) fn in_modal_drag() -> bool {
    in_modal_drag_loop() || DISPATCHING_INPUT.with(Cell::get) > 0
}

pub(crate) fn window_from_hwnd(hwnd: HWND) -> Option<Rc<WindowsWindowInner>> {
    if hwnd.is_invalid() {
        return None;
    }

    let ptr = unsafe { get_window_long(hwnd, GWLP_USERDATA) } as *mut Weak<WindowsWindowInner>;
    if !ptr.is_null() {
        let inner = unsafe { &*ptr };
        inner.upgrade()
    } else {
        None
    }
}

fn get_module_handle() -> HMODULE {
    unsafe {
        let mut h_module = std::mem::zeroed();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::w!("ZedModule"),
            &mut h_module,
        )
        .expect("Unable to get module handle"); // this should never fail

        h_module
    }
}

fn register_drag_drop(window: &Rc<WindowsWindowInner>) -> Result<()> {
    let window_handle = window.hwnd;
    let handler = WindowsDragDropHandler(window.clone(), RefCell::default(), Cell::new(None));
    // The lifetime of `IDropTarget` is handled by Windows, it won't release until
    // we call `RevokeDragDrop`.
    // So, it's safe to drop it here.
    let drag_drop_handler: IDropTarget = handler.into();
    unsafe {
        RegisterDragDrop(window_handle, &drag_drop_handler)
            .context("unable to register drag-drop event")?;
    }
    Ok(())
}

fn calculate_window_rect(bounds: Bounds<DevicePixels>, border_offset: &WindowBorderOffset) -> RECT {
    // NOTE:
    // The reason we're not using `AdjustWindowRectEx()` here is
    // that the size reported by this function is incorrect.
    // You can test it, and there are similar discussions online.
    // See: https://stackoverflow.com/questions/12423584/how-to-set-exact-client-size-for-overlapped-window-winapi
    //
    // So we manually calculate these values here.
    let mut rect = RECT {
        left: bounds.left().0,
        top: bounds.top().0,
        right: bounds.right().0,
        bottom: bounds.bottom().0,
    };
    let left_offset = border_offset.width_offset.get() / 2;
    let top_offset = border_offset.height_offset.get() / 2;
    let right_offset = border_offset.width_offset.get() - left_offset;
    let bottom_offset = border_offset.height_offset.get() - top_offset;
    rect.left -= left_offset;
    rect.top -= top_offset;
    rect.right += right_offset;
    rect.bottom += bottom_offset;
    rect
}

fn calculate_client_rect(
    rect: RECT,
    border_offset: &WindowBorderOffset,
    scale_factor: f32,
) -> Bounds<Pixels> {
    let left_offset = border_offset.width_offset.get() / 2;
    let top_offset = border_offset.height_offset.get() / 2;
    let right_offset = border_offset.width_offset.get() - left_offset;
    let bottom_offset = border_offset.height_offset.get() - top_offset;
    let left = rect.left + left_offset;
    let top = rect.top + top_offset;
    let right = rect.right - right_offset;
    let bottom = rect.bottom - bottom_offset;
    let physical_size = size(DevicePixels(right - left), DevicePixels(bottom - top));
    Bounds {
        origin: logical_point(left as f32, top as f32, scale_factor),
        size: physical_size.to_pixels(scale_factor),
    }
}

/// Arke: where a popup is made, in physical screen pixels: the `anchor` point of `anchor_rect`
/// (in the owner's client area, logical pixels) plus `offset`, extending toward `gravity`. `size`
/// is in logical pixels of the monitor at that point. `constraint_adjustment` is not applied:
/// Arke places its menus itself against the monitor's work area and moves them there with
/// `SetWindowPos`.
fn popup_rect(owner: HWND, options: &popup::PopupOptions, size: Size<Pixels>) -> RECT {
    use popup::{PopupAnchor as A, PopupGravity as G};
    let owner_scale = unsafe { GetDpiForWindow(owner) } as f32 / USER_DEFAULT_SCREEN_DPI as f32;
    let mut origin = POINT::default();
    unsafe { ClientToScreen(owner, &mut origin).ok().log_err() };
    let rect = options.anchor_rect;
    let center = rect.center();
    let (ax, ay) = match options.anchor {
        A::Center => (center.x, center.y),
        A::Top => (center.x, rect.top()),
        A::Bottom => (center.x, rect.bottom()),
        A::Left => (rect.left(), center.y),
        A::Right => (rect.right(), center.y),
        A::TopLeft => (rect.left(), rect.top()),
        A::BottomLeft => (rect.left(), rect.bottom()),
        A::TopRight => (rect.right(), rect.top()),
        A::BottomRight => (rect.right(), rect.bottom()),
    };
    let x = origin.x + ((ax + options.offset.x).as_f32() * owner_scale).round() as i32;
    let y = origin.y + ((ay + options.offset.y).as_f32() * owner_scale).round() as i32;
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    let (mut dpi_x, mut dpi_y) = (USER_DEFAULT_SCREEN_DPI, USER_DEFAULT_SCREEN_DPI);
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.log_err();
    let scale = dpi_x as f32 / USER_DEFAULT_SCREEN_DPI as f32;
    let width = (size.width.as_f32() * scale).round() as i32;
    let height = (size.height.as_f32() * scale).round() as i32;
    let (left, top) = match options.gravity {
        G::Center => (x - width / 2, y - height / 2),
        G::Top => (x - width / 2, y - height),
        G::Bottom => (x - width / 2, y),
        G::Left => (x - width, y - height / 2),
        G::Right => (x, y - height / 2),
        G::TopLeft => (x - width, y - height),
        G::BottomLeft => (x - width, y),
        G::TopRight => (x, y - height),
        G::BottomRight => (x, y),
    };
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn retrieve_window_placement(
    hwnd: HWND,
    display: WindowsDisplay,
    initial_bounds: Bounds<Pixels>,
    border_offset: &WindowBorderOffset,
) -> Result<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement)? };
    // the bounds may be not inside the display
    let bounds = if display.check_given_bounds(initial_bounds) {
        initial_bounds
    } else {
        display.default_bounds()
    };
    // `bounds` is expressed in logical pixels for `display`, so it must be converted
    // to device pixels using that display's own scale factor. The window's current
    // scale factor can't be used here: `CreateWindowExW` was called with
    // `CW_USEDEFAULT`, so at this point the window may still be sitting on whichever
    // monitor Windows picked by default, which can have a different DPI than `display`
    // and would otherwise throw off the physical position (e.g. leaving the window
    // partially off-screen when moved to a monitor with a different scale factor).
    let bounds = bounds.to_device_pixels(display.scale_factor());
    placement.rcNormalPosition = calculate_window_rect(bounds, border_offset);
    Ok(placement)
}

fn dwm_set_window_composition_attribute(hwnd: HWND, backdrop_type: u32) {
    let mut version = unsafe { std::mem::zeroed() };
    let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut version) };

    // DWMWA_SYSTEMBACKDROP_TYPE is available only on version 22621 or later
    // using SetWindowCompositionAttributeType as a fallback
    if !status.is_ok() || version.dwBuildNumber < 22621 {
        return;
    }

    unsafe {
        let result = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop_type as *const _ as *const _,
            std::mem::size_of_val(&backdrop_type) as u32,
        );

        if !result.is_ok() {
            return;
        }
    }
}

fn set_window_composition_attribute(hwnd: HWND, color: Option<Color>, state: u32) {
    let mut version = unsafe { std::mem::zeroed() };
    let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut version) };

    if !status.is_ok() || version.dwBuildNumber < 17763 {
        return;
    }

    unsafe {
        type SetWindowCompositionAttributeType =
            unsafe extern "system" fn(HWND, *mut WINDOWCOMPOSITIONATTRIBDATA) -> BOOL;
        let module_name = PCSTR::from_raw(c"user32.dll".as_ptr() as *const u8);
        if let Some(user32) = GetModuleHandleA(module_name)
            .context("Unable to get user32.dll handle")
            .log_err()
        {
            let func_name = PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr() as *const u8);
            let Some(raw_set_window_composition_attribute) = GetProcAddress(user32, func_name)
            else {
                return;
            };
            let set_window_composition_attribute: SetWindowCompositionAttributeType =
                std::mem::transmute(raw_set_window_composition_attribute);
            let mut color = color.unwrap_or_default();
            let is_acrylic = state == 4;
            if is_acrylic && color.3 == 0 {
                color.3 = 1;
            }
            let accent = AccentPolicy {
                accent_state: state,
                accent_flags: if is_acrylic { 0 } else { 2 },
                gradient_color: (color.0 as u32)
                    | ((color.1 as u32) << 8)
                    | ((color.2 as u32) << 16)
                    | ((color.3 as u32) << 24),
                animation_id: 0,
            };
            let mut data = WINDOWCOMPOSITIONATTRIBDATA {
                attrib: 0x13,
                pv_data: &accent as *const _ as *mut _,
                cb_data: std::mem::size_of::<AccentPolicy>(),
            };
            let _ = set_window_composition_attribute(hwnd, &mut data as *mut _ as _);
        }
    }
}

// When the platform title bar is hidden, Windows may think that our application is meant to appear 'fullscreen'
// and will stop the taskbar from appearing on top of our window. Prevent this.
// https://devblogs.microsoft.com/oldnewthing/20250522-00/?p=111211
fn set_non_rude_hwnd(hwnd: HWND, non_rude: bool) {
    if non_rude {
        unsafe { SetPropW(hwnd, w!("NonRudeHWND"), Some(HANDLE(1 as _))) }.log_err();
    } else {
        unsafe { RemovePropW(hwnd, w!("NonRudeHWND")) }.log_err();
    }
}

/// Arke (#1754): a window's placement as it was last read. A window closed from its title bar is
/// already destroyed when the app hears that it is no longer the active one, and that asks for its
/// bounds. Upstream answered with an empty rectangle at the top left of the screen, and an app
/// that saves `window_bounds` as it changes opened its next window there.
#[derive(Default)]
struct LastPlacement(Cell<WINDOWPLACEMENT>);

impl LastPlacement {
    fn read(&self, hwnd: HWND) -> WINDOWPLACEMENT {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
            self.0.set(placement);
        } else if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            // A destroyed window has no placement: only a live one is worth an error in the log.
            log::error!("failed to get window placement");
        }
        self.0.get()
    }
}

/// Arke: whether a window placed so is maximized, or is minimized and was maximized before.
/// Upstream took a minimized one for a window at its restored bounds, so an app that saves
/// `window_bounds` as it changes lost the maximized state on minimizing.
fn comes_back_maximized(placement: &WINDOWPLACEMENT) -> bool {
    placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || (placement.showCmd == SW_SHOWMINIMIZED.0 as u32
            && placement.flags.contains(WPF_RESTORETOMAXIMIZED))
}

#[cfg(test)]
mod tests {
    use super::{
        CaptionClicks, CaptionPress, ClickState, DoubleClickRule, LastPlacement, SurfaceRelease,
        comes_back_maximized,
    };
    use gpui::{DevicePixels, MouseButton, point};
    use std::time::Duration;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SHOW_WINDOW_CMD, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL, WINDOWPLACEMENT,
        WINDOWPLACEMENT_FLAGS, WPF_RESTORETOMAXIMIZED,
    };

    #[test]
    fn test_minimized_window_keeps_its_maximized_state() {
        let placed = |show: SHOW_WINDOW_CMD, flags| {
            comes_back_maximized(&WINDOWPLACEMENT {
                showCmd: show.0 as u32,
                flags,
                ..Default::default()
            })
        };
        let none = WINDOWPLACEMENT_FLAGS(0);
        assert!(placed(SW_SHOWMAXIMIZED, none));
        assert!(placed(SW_SHOWMINIMIZED, WPF_RESTORETOMAXIMIZED));
        assert!(!placed(SW_SHOWMINIMIZED, none));
        assert!(!placed(SW_SHOWNORMAL, none));
        // Only says something about a minimized window.
        assert!(!placed(SW_SHOWNORMAL, WPF_RESTORETOMAXIMIZED));
    }

    // Arke (#1754): asked for its bounds once it is gone, a window says where it was.
    #[test]
    fn a_destroyed_window_keeps_its_last_placement() -> windows::core::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, MoveWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                None,
                WS_OVERLAPPED,
                10,
                20,
                300,
                200,
                None,
                None,
                None,
                None,
            )
        }?;
        let last = LastPlacement::default();
        let at_first = last.read(hwnd).rcNormalPosition;
        unsafe { MoveWindow(hwnd, 60, 80, 500, 400, false) }?;
        let moved = last.read(hwnd).rcNormalPosition;
        assert_ne!(moved, at_first, "a live window is asked each time");
        let size = (moved.right - moved.left, moved.bottom - moved.top);
        assert_eq!(size, (500, 400));

        unsafe { DestroyWindow(hwnd) }?;
        assert_eq!(last.read(hwnd).rcNormalPosition, moved);
        Ok(())
    }

    // Arke: a minimized window gives its swap chain back once, and only its restore after that
    // makes it again (`release_minimized_surface`, `handle_size_msg`).
    #[test]
    fn a_minimized_window_gives_its_swap_chain_back_once_until_restored() {
        let release = SurfaceRelease::default();
        assert!(!release.may_release(false), "a window on screen keeps it");
        assert!(!release.take_on_restore(), "a plain restore resizes nothing");

        assert!(release.may_release(true));
        release.released();
        assert!(!release.may_release(true), "already given back");
        assert!(release.take_on_restore(), "the restore makes it again");
        assert!(!release.take_on_restore(), "once");

        // Minimized again after the restore: it may go again.
        assert!(release.may_release(true));
    }

    #[test]
    fn test_double_click_interval() {
        let state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            2
        );
        state
            .last_click
            .update(|it| it - Duration::from_millis(700));
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
    }

    // Arke (#1754): a double click a program sends (`SendInput`, as AutoHotkey's `Click 2`) has
    // both presses at the same point with no time between them, and no move. That is a double
    // click, then a triple one, as for presses made by hand.
    #[test]
    fn a_sent_double_click_with_no_time_between_counts() {
        let state = ClickState::new();
        let at = point(DevicePixels(40), DevicePixels(12));
        // Longer after any earlier press than a double click takes.
        let interval = state.double_click_interval.get();
        state.last_click.update(|it| it - interval);
        assert_eq!(state.update(MouseButton::Left, at), 1);
        assert_eq!(state.update(MouseButton::Left, at), 2);
        assert_eq!(state.update(MouseButton::Left, at), 3);
        // Another button starts again.
        assert_eq!(state.update(MouseButton::Middle, at), 1);
    }

    /// Windows' defaults: 500 ms, a 4 by 4 pixel rectangle.
    const RULE: DoubleClickRule = DoubleClickRule {
        interval_ms: 500,
        width: 4,
        height: 4,
    };

    fn at(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    // Arke (#1754): AutoHotkey's `Click 2` on the title bar: down, up, down, up in one
    // `SendInput`, all with the same message time and no move between. The releases never reach
    // the count (the move loop keeps the first). The system reported both presses as single
    // ones; the second is a double click by the system's own rule.
    #[test]
    fn a_sent_double_click_on_the_title_bar_is_one() {
        let clicks = CaptionClicks::default();
        let time = 1_000_000;
        assert_eq!(
            clicks.press(false, time, at(900, 20), RULE),
            CaptionPress::Single
        );
        assert_eq!(
            clicks.press(false, time, at(900, 20), RULE),
            CaptionPress::Missed
        );
        // A third press starts over, as the system does after a double click.
        assert_eq!(
            clicks.press(false, time, at(900, 20), RULE),
            CaptionPress::Single
        );
        assert_eq!(
            clicks.press(false, time, at(900, 20), RULE),
            CaptionPress::Missed,
            "a second batch is a double click again"
        );
    }

    // A double click by hand: the system reports the second press as one, and nothing is added.
    #[test]
    fn the_systems_double_click_on_the_title_bar_stays_its_own() {
        let clicks = CaptionClicks::default();
        assert_eq!(
            clicks.press(false, 10_000, at(900, 20), RULE),
            CaptionPress::Single
        );
        assert_eq!(
            clicks.press(true, 10_090, at(901, 20), RULE),
            CaptionPress::Double
        );
        assert_eq!(
            clicks.press(false, 10_200, at(901, 20), RULE),
            CaptionPress::Single,
            "a third press starts over"
        );
    }

    #[test]
    fn presses_too_late_or_too_far_apart_are_single() {
        let clicks = CaptionClicks::default();
        clicks.press(false, 10_000, at(900, 20), RULE);
        assert_eq!(
            clicks.press(false, 10_500, at(900, 20), RULE),
            CaptionPress::Single,
            "the double-click time has passed"
        );
        assert_eq!(
            clicks.press(false, 10_600, at(903, 20), RULE),
            CaptionPress::Single,
            "outside the double-click rectangle"
        );
        assert_eq!(
            clicks.press(false, 10_700, at(905, 22), RULE),
            CaptionPress::Missed,
            "inside it: half its width and height either way"
        );
        // Message times wrap around after 49.7 days.
        clicks.press(false, u32::MAX - 10, at(0, 0), RULE);
        assert_eq!(
            clicks.press(false, 20, at(0, 0), RULE),
            CaptionPress::Missed
        );
    }

    // The second press found in the client area (the system's hit test couldn't ask the app) is
    // told apart, once; a press on a caption button or the frame ends the pair.
    #[test]
    fn a_pair_ends_anywhere_else() {
        let clicks = CaptionClicks::default();
        clicks.press(false, 10_000, at(900, 20), RULE);
        assert!(clicks.press_in_client(10_000, at(900, 20), RULE));
        assert!(!clicks.press_in_client(10_000, at(900, 20), RULE), "once");
        assert_eq!(
            clicks.press(false, 10_000, at(900, 20), RULE),
            CaptionPress::Single
        );
        assert!(
            !clicks.press_in_client(10_000, at(200, 300), RULE),
            "a press elsewhere in the client area"
        );
        clicks.press(false, 10_000, at(900, 20), RULE);
        clicks.forget();
        assert_eq!(
            clicks.press(false, 10_000, at(900, 20), RULE),
            CaptionPress::Single
        );
    }

    #[test]
    fn test_double_click_spatial_tolerance() {
        let state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(-3), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(3))),
            2
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(3), DevicePixels(2))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(10), DevicePixels(0))),
            1
        );
    }
}
