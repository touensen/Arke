use std::{cell::Cell, ops::Range, rc::Rc, sync::atomic::Ordering};

use anyhow::Context as _;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::*,
        // zed#63821: `DwmExtendFrameIntoClientArea` for the Windows 10 top border.
        Graphics::{Dwm::DwmExtendFrameIntoClientArea, Gdi::*},
        System::SystemServices::*,
        UI::{
            Controls::*,
            HiDpi::*,
            Input::{
                Ime::*,
                KeyboardAndMouse::*,
                // Arke: touch screen contacts (see `handle_pointer_msg`).
                Pointer::{GetPointerInfo, POINTER_FLAG_CANCELED, POINTER_FLAGS, POINTER_INFO},
            },
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
};

use crate::*;
use gpui::*;

pub(crate) const WM_GPUI_CURSOR_STYLE_CHANGED: u32 = WM_USER + 1;
pub(crate) const WM_GPUI_CLOSE_ONE_WINDOW: u32 = WM_USER + 2;
pub(crate) const WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD: u32 = WM_USER + 3;
pub(crate) const WM_GPUI_DOCK_MENU_ACTION: u32 = WM_USER + 4;
pub(crate) const WM_GPUI_FORCE_UPDATE_WINDOW: u32 = WM_USER + 5;
pub(crate) const WM_GPUI_KEYBOARD_LAYOUT_CHANGED: u32 = WM_USER + 6;
pub(crate) const WM_GPUI_GPU_DEVICE_LOST: u32 = WM_USER + 7;
pub(crate) const WM_GPUI_DISPLAYS_CHANGED: u32 = WM_USER + 10;
/// Arke: to the platform window: the GPU devices may go now (see `release_gpu_when_idle`).
pub(crate) const WM_GPUI_RELEASE_GPU: u32 = WM_USER + 11;

const SIZE_MOVE_LOOP_TIMER_ID: usize = 1;

/// Arke: `WM_APPCOMMAND` and the parts of its `lparam` (`GET_DEVICE_LPARAM`, `GET_APPCOMMAND_LPARAM`).
const WM_APPCOMMAND_MSG: u32 = 0x0319;
const APPCOMMAND_DEVICE_MASK: u32 = 0xF000;
const APPCOMMAND_DEVICE_KEY: u32 = 0;
const APPCOMMAND_BACK: u32 = 1;
const APPCOMMAND_FORWARD: u32 = 2;

/// zed#63821: height of the border DWM draws along the top edge of a window. It
/// is one physical pixel at every DPI, which is why this is not scaled.
const TOP_BORDER_HEIGHT: u32 = 1;

/// Coordinates window draws on the UI thread. Owned by the platform and
/// shared with every window (like `WindowsPlatformState::cursor_visible`),
/// because the coordination is inherently cross-window: while window A is
/// drawing, a re-entrant paint request for window B must be deferred.
pub(crate) struct DrawCoordinator {
    /// Whether some window is currently inside `draw_window`. Win32 can
    /// re-enter the window procedure while a draw is in progress (e.g.
    /// cross-thread `SendMessage` dispatch during message pumping, or modal
    /// message loops entered by COM calls), and drawing re-entrantly would
    /// nest GPUI draws. Nested draws are wasted work whose output is
    /// immediately redrawn, so we defer them instead.
    drawing: Cell<bool>,
}

impl DrawCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            drawing: Cell::new(false),
        }
    }

    fn try_begin_draw(&self) -> Option<DrawWindowGuard<'_>> {
        // This only covers the `draw_window` span (which extends past the GPUI
        // draw, through presentation and IME updates). Requests that arrive
        // re-entrantly during GPUI-initiated draws (e.g. key dispatch or
        // opening a window draws synchronously) are deferred by GPUI's
        // `on_request_frame` callback itself, which no-ops in that case.
        if self.drawing.get() {
            None
        } else {
            self.drawing.set(true);
            Some(DrawWindowGuard { coordinator: self })
        }
    }
}

struct DrawWindowGuard<'a> {
    coordinator: &'a DrawCoordinator,
}

impl Drop for DrawWindowGuard<'_> {
    fn drop(&mut self) {
        self.coordinator.drawing.set(false);
    }
}

impl WindowsWindowInner {
    pub(crate) fn handle_msg(
        self: &Rc<Self>,
        handle: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let handled = match msg {
            // `DefWindowProc` answers `MA_NOACTIVATE` for a left click on `HTCAPTION`.
            // The activation is only triggered when `DefWindowProc` handles the following `WM_NCLBUTTONDOWN`.
            // The GPUI event is dispatched in between, so a click handler runs while `active_window` is still
            // whichever window was active before the click. If that handler consumes the
            // press, `DefWindowProc` never sees it, so the window is never activated at all.
            // So, let's eagerly activate the window.
            // A left press in the client area is the exception, see `mouse_activate_answer`.
            WM_MOUSEACTIVATE => Some(self.handle_mouse_activate_msg(lparam)),
            WM_ACTIVATE => {
                self.state.activate_on_release.set(false);
                self.handle_activate_msg(wparam)
            }
            WM_CREATE => self.handle_create_msg(handle),
            WM_MOVE => self.handle_move_msg(handle, lparam),
            WM_SIZE => self.handle_size_msg(handle, wparam, lparam),
            WM_GETMINMAXINFO => self.handle_get_min_max_info_msg(lparam),
            WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => {
                // Arke (#1868): seen by `handle_resize_press`.
                if msg == WM_ENTERSIZEMOVE {
                    self.size_move_entered.set(true);
                }
                self.handle_size_move_loop(handle)
            }
            WM_EXITSIZEMOVE | WM_EXITMENULOOP => self.handle_size_move_loop_exit(handle),
            WM_TIMER => self.handle_timer_msg(handle, wparam),
            WM_NCCALCSIZE => self.handle_calc_client_size(handle, wparam, lparam),
            WM_DPICHANGED => self.handle_dpi_changed_msg(handle, wparam, lparam),
            WM_DISPLAYCHANGE => self.handle_display_change_msg(handle),
            WM_NCHITTEST => self.handle_hit_test_msg(handle, lparam),
            WM_PAINT => self.handle_paint_msg(handle),
            WM_CLOSE => self.handle_close_msg(),
            WM_DESTROY => self.handle_destroy_msg(handle),
            WM_MOUSEMOVE => self.handle_mouse_move_msg(handle, lparam, wparam),
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => self.handle_mouse_leave_msg(handle),
            WM_NCMOUSEMOVE => self.handle_nc_mouse_move_msg(handle, lparam),
            // Arke (#1868): a left press on a resize border (see `handle_resize_press`).
            WM_NCLBUTTONDOWN if is_resize_border(wparam.0 as u32) => {
                Some(self.handle_resize_press(handle, wparam, lparam))
            }
            // Treat double click as a second single click, since we track the double clicks ourselves.
            // If you don't interact with any elements, this will fall through to the windows default
            // behavior of toggling whether the window is maximized.
            WM_NCLBUTTONDBLCLK | WM_NCLBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, msg, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, msg, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, msg, MouseButton::Middle, wparam, lparam)
            }
            WM_NCLBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Middle, wparam, lparam)
            }
            WM_LBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Middle, lparam),
            // Arke: the second press of a quick pair arrives as a double click, which is a second
            // single press here (as for the other buttons; GPUI counts clicks itself). Left to
            // `DefWindowProc` it became a `WM_APPCOMMAND` as well, and one press stepped twice.
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_down_msg)
            }
            WM_LBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Middle, lparam),
            WM_XBUTTONUP => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_up_msg)
            }
            WM_CAPTURECHANGED => self.handle_capture_changed_msg(lparam),
            WM_MOUSEWHEEL => self.handle_mouse_wheel_msg(handle, wparam, lparam),
            WM_MOUSEHWHEEL => self.handle_mouse_horizontal_wheel_msg(handle, wparam, lparam),
            // Arke: a finger on a touch screen is a touch, not a mouse (see `touch.rs`).
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
                self.handle_pointer_msg(handle, wparam)
            }
            WM_POINTERCAPTURECHANGED => self.handle_pointer_capture_changed_msg(wparam),
            // Arke: touching a menu leaves focus in the window it belongs to, as clicking does.
            WM_POINTERACTIVATE if self.popup => Some(PA_NOACTIVATE as isize),
            // Arke: the system menu of a window made without `WS_SYSMENU` (see `system_menu.rs`).
            WM_SYSCOMMAND => self.handle_syscommand_msg(wparam, lparam),
            crate::system_menu::WM_POPUPSYSTEMMENU => self.handle_popup_system_menu_msg(lparam),
            WM_SYSKEYUP => self.handle_syskeyup_msg(wparam, lparam),
            WM_KEYUP => self.handle_keyup_msg(wparam, lparam),
            WM_CHAR => self.handle_char_msg(wparam),
            // Arke: clipboard managers that paste by sending `WM_PASTE` (see `handle_paste_msg`).
            WM_PASTE => self.handle_paste_msg(),
            // Arke: Browser Back / Forward sent by gesture and mouse software (see `handle_appcommand_msg`).
            WM_APPCOMMAND_MSG => self.handle_appcommand_msg(lparam),
            WM_IME_STARTCOMPOSITION => self.handle_ime_position(handle),
            WM_IME_COMPOSITION => self.handle_ime_composition(handle, lparam),
            // Arke: an input method asking where the text being composed is (see `handle_ime_request`).
            WM_IME_REQUEST => self.handle_ime_request(handle, wparam, lparam),
            WM_SETCURSOR => self.handle_set_cursor(handle, lparam),
            WM_SETTINGCHANGE => self.handle_system_settings_changed(handle, wparam, lparam),
            WM_INPUTLANGCHANGE => self.handle_input_language_changed(),
            WM_SHOWWINDOW => self.handle_window_visibility_changed(handle, wparam),
            DM_POINTERHITTEST => self.handle_dm_pointer_hit_test(wparam),
            WM_GETOBJECT => self.handle_wm_getobject(wparam, lparam),
            WM_GPUI_CURSOR_STYLE_CHANGED
            | WM_GPUI_FORCE_UPDATE_WINDOW
            | WM_GPUI_GPU_DEVICE_LOST => self.handle_gpui_events(handle, msg, wparam, lparam),
            _ => None,
        };
        if let Some(n) = handled {
            LRESULT(n)
        } else {
            unsafe { DefWindowProcW(handle, msg, wparam, lparam) }
        }
    }

    fn handle_move_msg(self: &Rc<Self>, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let origin = logical_point(
            lparam.signed_loword() as f32,
            lparam.signed_hiword() as f32,
            self.state.scale_factor.get(),
        );
        self.state.origin.set(origin);
        let size = self.state.logical_size.get();
        let center_x = origin.x.as_f32() + size.width.as_f32() / 2.;
        let center_y = origin.y.as_f32() + size.height.as_f32() / 2.;
        let monitor_bounds = self.state.display.get().bounds();
        if center_x < monitor_bounds.left().as_f32()
            || center_x > monitor_bounds.right().as_f32()
            || center_y < monitor_bounds.top().as_f32()
            || center_y > monitor_bounds.bottom().as_f32()
        {
            // center of the window may have moved to another monitor
            let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
            // minimize the window can trigger this event too, in this case,
            // monitor is invalid, we do nothing.
            if !monitor.is_invalid() && self.state.display.get().handle != monitor {
                // we will get the same monitor if we only have one
                self.set_display(WindowsDisplay::new(
                    WindowsDisplay::display_id_for_monitor(monitor),
                )?);
            }
        }
        if let Some(mut callback) = self.state.callbacks.moved.take() {
            callback();
            self.state.callbacks.moved.set(Some(callback));
        }
        Some(0)
    }

    fn handle_get_min_max_info_msg(&self, lparam: LPARAM) -> Option<isize> {
        let min_size = self.state.min_size.get()?;
        let scale_factor = self.state.scale_factor.get();
        let boarder_offset = &self.state.border_offset;

        unsafe {
            let minmax_info = &mut *(lparam.0 as *mut MINMAXINFO);
            minmax_info.ptMinTrackSize.x = min_size.width.scale(scale_factor).as_f32() as i32
                + boarder_offset.width_offset.get();
            minmax_info.ptMinTrackSize.y = min_size.height.scale(scale_factor).as_f32() as i32
                + boarder_offset.height_offset.get();
        }
        Some(0)
    }

    fn handle_size_msg(
        self: &Rc<Self>,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        // Minimizing and restoring both arrive as `WM_SIZE`; the deferred report
        // reads `IsIconic` at delivery, so one call covers both directions.
        self.report_visibility();

        // Don't resize the renderer when the window is minimized, but record that it was minimized so
        // that on restore the swap chain can be recreated via `update_drawable_size_even_if_unchanged`.
        if wparam.0 == SIZE_MINIMIZED as usize {
            self.state
                .restore_from_minimized
                .set(self.state.callbacks.request_frame.take());
            return Some(0);
        }

        // zed#63821: maximizing or restoring changes whether there is a border at all.
        self.update_frame_margins(handle);
        self.update_top_border();

        let width = lparam.loword().max(1) as i32;
        let height = lparam.hiword().max(1) as i32;
        let new_size = size(DevicePixels(width), DevicePixels(height));

        let scale_factor = self.state.scale_factor.get();
        let mut should_resize_renderer = false;
        if let Some(restore_from_minimized) = self.state.restore_from_minimized.take() {
            self.state
                .callbacks
                .request_frame
                .set(Some(restore_from_minimized));
        } else {
            should_resize_renderer = true;
        }
        // Arke: a swap chain given back while the window was minimized (`release_minimized_surface`)
        // is one pixel: it takes the window's size before the next frame, and that frame is drawn
        // in full, since the app let go of the images the old one showed meanwhile.
        if self.state.surface_release.take_on_restore() {
            should_resize_renderer = true;
            self.state.force_render_pending.set(true);
        }

        self.handle_size_change(new_size, scale_factor, should_resize_renderer);
        Some(0)
    }

    fn handle_size_change(
        &self,
        device_size: Size<DevicePixels>,
        scale_factor: f32,
        should_resize_renderer: bool,
    ) {
        let new_logical_size = device_size.to_pixels(scale_factor);

        self.state.logical_size.set(new_logical_size);
        // Arke: only noted; the next frame resizes the swap chain (`WindowsWindow::draw`, #1340).
        if should_resize_renderer {
            self.state.renderer.borrow_mut().resize(device_size);
        }
        if let Some(mut callback) = self.state.callbacks.resize.take() {
            callback(new_logical_size, scale_factor);
            self.state.callbacks.resize.set(Some(callback));
        }
    }

    fn handle_size_move_loop(&self, handle: HWND) -> Option<isize> {
        unsafe {
            let ret = SetTimer(
                Some(handle),
                SIZE_MOVE_LOOP_TIMER_ID,
                USER_TIMER_MINIMUM,
                None,
            );
            if ret == 0 {
                log::error!(
                    "unable to create timer: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        None
    }

    fn handle_size_move_loop_exit(&self, handle: HWND) -> Option<isize> {
        unsafe {
            KillTimer(Some(handle), SIZE_MOVE_LOOP_TIMER_ID).log_err();
        }
        None
    }

    fn handle_timer_msg(&self, handle: HWND, wparam: WPARAM) -> Option<isize> {
        if wparam.0 == SIZE_MOVE_LOOP_TIMER_ID {
            let mut runnables = self.main_receiver.clone().try_iter();
            while let Some(Ok(runnable)) = runnables.next() {
                WindowsDispatcher::execute_runnable(runnable);
            }
            // Arke: a window the vsync thread ticks gets its frames from the `WM_PAINT` it
            // invalidates, once per vblank, which the size and move loop dispatches too. Drawing
            // here as well rendered a second frame out of step with the display (this timer runs
            // at about 64 Hz) while an edge was dragged (#1340).
            if self.state.frames.is_idle() {
                self.handle_paint_msg(handle)
            } else {
                Some(0)
            }
        } else {
            None
        }
    }

    fn handle_paint_msg(&self, handle: HWND) -> Option<isize> {
        self.draw_window(handle, false)
    }

    fn handle_close_msg(&self) -> Option<isize> {
        let mut callback = self.state.callbacks.should_close.take()?;
        let should_close = callback();
        self.state.callbacks.should_close.set(Some(callback));
        if should_close { None } else { Some(0) }
    }

    fn handle_destroy_msg(&self, handle: HWND) -> Option<isize> {
        // Arke: each step is named for the stall log and timed (`close_steps.rs`, #1409).
        let mut steps = CloseSteps::default();
        // Arke: the registered drop target holds this window's state, renderer and GPU memory
        // included, and OLE lets go of it only if told while the window still exists. A window
        // closed from its title bar was gone by the time upstream told it (when the app drops
        // the window), so each one kept some 90 MB of GPU memory for as long as the app ran.
        // Popups take no drops (see `WindowsWindow::new`).
        if !self.popup {
            steps.run(&crate::ui_activity::CLOSE_DROP_TARGET, || {
                unsafe { windows::Win32::System::Ole::RevokeDragDrop(handle) }.log_err()
            });
        }
        let callback = { self.state.callbacks.close.take() };
        // Re-enable parent window if this was a modal dialog
        if let Some(parent_hwnd) = self.parent_hwnd {
            steps.run(&crate::ui_activity::CLOSE_OWNER, || unsafe {
                let _ = EnableWindow(parent_hwnd, true);
                let _ = SetForegroundWindow(parent_hwnd);
            });
        }

        if let Some(callback) = callback {
            steps.run(&crate::ui_activity::CLOSE_HANDLERS, callback);
        }
        unsafe {
            PostMessageW(
                Some(self.platform_window_handle),
                WM_GPUI_CLOSE_ONE_WINDOW,
                WPARAM(self.validation_number),
                LPARAM(handle.0 as isize),
            )
            .log_err();
        }
        // Arke: accessibility, Direct Manipulation and the renderer let go of the window while it
        // still exists (#1409).
        self.release_window_resources(&mut steps);
        if self.popup {
            log::debug!("popup closed in {}", steps.summary());
        } else {
            log::info!("window closed in {}", steps.summary());
        }
        Some(0)
    }

    fn handle_mouse_move_msg(&self, handle: HWND, lparam: LPARAM, wparam: WPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE);
        self.restore_cursor_after_hide();

        let x = lparam.signed_loword() as f32;
        let y = lparam.signed_hiword() as f32;
        let scale_factor = self.state.scale_factor.get();
        let new_position = logical_point(x, y, scale_factor);

        let pressed_button = match MODIFIERKEYS_FLAGS(wparam.loword() as u32) {
            flags if flags.contains(MK_LBUTTON) => Some(MouseButton::Left),
            flags if flags.contains(MK_RBUTTON) => Some(MouseButton::Right),
            flags if flags.contains(MK_MBUTTON) => Some(MouseButton::Middle),
            flags if flags.contains(MK_XBUTTON1) => {
                Some(MouseButton::Navigate(NavigationDirection::Back))
            }
            flags if flags.contains(MK_XBUTTON2) => {
                Some(MouseButton::Navigate(NavigationDirection::Forward))
            }
            _ => None,
        };
        // A button this move shows up was released somewhere else.
        let down = MODIFIERKEYS_FLAGS(wparam.loword() as u32);
        let still = [
            (MK_LBUTTON, MouseButton::Left),
            (MK_RBUTTON, MouseButton::Right),
            (MK_MBUTTON, MouseButton::Middle),
            (MK_XBUTTON1, MouseButton::Navigate(NavigationDirection::Back)),
            (MK_XBUTTON2, MouseButton::Navigate(NavigationDirection::Forward)),
        ]
        .into_iter()
        .filter(|(flag, _)| down.contains(*flag))
        .fold(0, |bits, (_, button)| bits | button_bit(button));
        let pressed = &self.state.pressed_buttons;
        pressed.set(pressed.get() & still);

        // Suppress synthetic WM_MOUSEMOVE events that Windows fires when a window
        // repaints under the cursor (e.g. command palette opening). These are not
        // real mouse movements and should not move the editor cursor or clobber
        // selections. A real move always has a different position OR a button held.
        if pressed_button.is_none() && new_position == self.state.mouse_position.get() {
            return Some(1);
        }
        self.state.mouse_position.set(new_position);

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: new_position,
            pressed_button,
            modifiers: current_modifiers(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));
        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_leave_msg(&self, handle: HWND) -> Option<isize> {
        self.state.hovered.set(false);
        // The next window's `WM_SETCURSOR` picks its own cursor, so we just clear
        // the flag for tight `is_cursor_visible()` semantics.
        self.state.cursor_visible.store(true, Ordering::Relaxed);
        if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
            callback(false);
            self.state
                .callbacks
                .hovered_status_change
                .set(Some(callback));
        }
        // Tell the window too: Windows sends no move once the pointer is out, so what the pointer
        // was resting on (a hover, a popup open for it) would stay as it was. Not when it only went
        // between the title bar and the rest of the window, which Windows tells the same way.
        if !is_under_pointer(handle)
            && let Some(mut func) = self.state.callbacks.input.take()
        {
            let _ = func(PlatformInput::MouseExited(MouseExitEvent {
                position: self.state.mouse_position.get(),
                pressed_button: None,
                modifiers: current_modifiers(),
            }));
            self.state.callbacks.input.set(Some(func));
        }

        Some(0)
    }

    /// Arke: Alt+Space. `DefWindowProc` turns the key into `SC_KEYMENU` with the space in `lparam`
    /// and opens the system menu, which a window without `WS_SYSMENU` doesn't have; the menu is
    /// shown here, at the corner of the window. Any other command is left to `DefWindowProc`.
    fn handle_syscommand_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let key_menu = (wparam.0 & 0xFFF0) == SC_KEYMENU as usize;
        if !self.own_system_menu || !key_menu || lparam.0 != isize::from(b' ') {
            return None;
        }
        self.show_system_menu(self.client_corner(), false);
        Some(0)
    }

    /// Arke: the taskbar asks a window to show its system menu (Shift+right click on its button)
    /// at the position in `lparam`, in screen pixels.
    fn handle_popup_system_menu_msg(&self, lparam: LPARAM) -> Option<isize> {
        if !self.own_system_menu {
            return None;
        }
        let mut at = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        if lparam.0 == 0 {
            // SAFETY: `at` is a valid `POINT` that `GetCursorPos` fills in.
            unsafe { GetCursorPos(&mut at) }.log_err();
        }
        self.show_system_menu(at, true);
        Some(0)
    }

    /// Arke: a key was let go. When it is Alt, a character that comes next is the one its keys on
    /// the number pad stand for (`TranslateMessage` posts it as Alt goes up).
    fn note_key_up(&self, wparam: WPARAM) {
        let alt = VIRTUAL_KEY(wparam.loword()) == VK_MENU;
        self.state.text_is_alt_code.set(alt);
    }

    fn handle_syskeyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        self.note_key_up(wparam);
        let input = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        })?;
        let mut func = self.state.callbacks.input.take()?;

        func(input);
        self.state.callbacks.input.set(Some(func));

        // Always return 0 to indicate that the message was handled, so we could properly handle `ModifiersChanged` event.
        Some(0)
    }

    // It's a known bug that you can't trigger `ctrl-shift-0`. See:
    // https://superuser.com/questions/1455762/ctrl-shift-number-key-combination-has-stopped-working-for-a-few-numbers
    pub(crate) fn handle_keydown_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        // Arke: before anything is dropped (the key an input method takes, `VK_PROCESSKEY`,
        // gives no key event, and its text arrives later): bit 30 is set when the key was down
        // already. Text a program sends as keys (`VK_PACKET`) is never a repeat.
        self.state.last_key_down_repeated.set(
            VIRTUAL_KEY(wparam.loword()) != VK_PACKET && lparam.0 & (0x1 << 30) != 0,
        );
        self.state.text_is_alt_code.set(false);
        let Some(input) = handle_key_event(
            wparam,
            lparam,
            &self.state,
            |keystroke, prefer_character_input| {
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: lparam.0 & (0x1 << 30) > 0,
                    prefer_character_input,
                })
            },
        ) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;

        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_keyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        self.note_key_up(wparam);
        let Some(input) = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        }) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_char_msg(&self, wparam: WPARAM) -> Option<isize> {
        let input = self.parse_char_message(wparam)?;
        self.with_input_handler(|input_handler| {
            input_handler.replace_text_in_range(None, &input);
        });

        Some(0)
    }

    /// Arke: `WM_PASTE` (what a clipboard manager sends to paste an item it just put on the
    /// clipboard, instead of typing Ctrl+V) is delivered as a Ctrl+V key press, so the focused
    /// element pastes as it does for the keyboard: text in a text box, files in the file list.
    /// Without this, `DefWindowProc` drops it, since the window has no edit control.
    fn handle_paste_msg(&self) -> Option<isize> {
        let mut func = self.state.callbacks.input.take()?;
        func(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: paste_keystroke(),
            is_held: false,
            prefer_character_input: false,
        }));
        self.state.callbacks.input.set(Some(func));
        Some(0)
    }

    /// Arke: `WM_APPCOMMAND` with `APPCOMMAND_BROWSER_BACKWARD` / `APPCOMMAND_BROWSER_FORWARD`,
    /// which gesture and mouse software send instead of a key or a side button, is delivered as
    /// the `back` / `forward` key (what `VK_BROWSER_BACK` / `VK_BROWSER_FORWARD` already are).
    /// A command that came from the keyboard is left alone: its `WM_KEYDOWN` was delivered
    /// already, and handling both would step twice.
    fn handle_appcommand_msg(&self, lparam: LPARAM) -> Option<isize> {
        let hi = u32::from(lparam.hiword());
        if hi & APPCOMMAND_DEVICE_MASK == APPCOMMAND_DEVICE_KEY {
            return None;
        }
        let key = match hi & !APPCOMMAND_DEVICE_MASK {
            APPCOMMAND_BACK => "back",
            APPCOMMAND_FORWARD => "forward",
            _ => return None,
        };
        let mut func = self.state.callbacks.input.take()?;
        func(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: key.to_string(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }));
        self.state.callbacks.input.set(Some(func));
        // TRUE: the command was handled.
        Some(1)
    }

    fn handle_mouse_activate_msg(&self, lparam: LPARAM) -> isize {
        if self.popup {
            // Arke: clicking a menu leaves focus in the window it belongs to.
            return MA_NOACTIVATE as isize;
        }
        let answer = mouse_activate_answer(u32::from(lparam.loword()), u32::from(lparam.hiword()));
        self.state.activate_on_release.set(answer == MA_NOACTIVATE);
        answer as isize
    }

    fn handle_mouse_down_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        if button == MouseButton::Left
            && let Some(answer) = self.caption_double_in_client(handle, lparam)
        {
            return Some(answer);
        }
        unsafe { SetCapture(handle) };
        let pressed = &self.state.pressed_buttons;
        pressed.set(pressed.get() | button_bit(button));

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let x = lparam.signed_loword();
        let y = lparam.signed_hiword();
        let physical_point = point(DevicePixels(x as i32), DevicePixels(y as i32));
        let click_count = self.state.click_state.update(button, physical_point);
        let scale_factor = self.state.scale_factor.get();

        let input = PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: logical_point(x as f32, y as f32, scale_factor),
            modifiers: current_modifiers(),
            click_count,
            // The press on an inactive window that will activate it on release.
            first_mouse: button == MouseButton::Left && self.state.activate_on_release.get(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_up_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        // Before releasing the capture: that sends `WM_CAPTURECHANGED`, which isn't a lost press.
        let pressed = &self.state.pressed_buttons;
        pressed.set(pressed.get() & !button_bit(button));
        unsafe { ReleaseCapture().log_err() };
        if button == MouseButton::Left && self.state.activate_on_release.take() {
            // The press that skipped activation ended on this window (a click, or a drag that
            // stayed in it): activate now, before the release reaches GPUI, so click handlers
            // run in an active window as they did when the press activated it. This process got
            // the input, so it may take the foreground.
            unsafe {
                if GetForegroundWindow() != handle {
                    let _ = SetForegroundWindow(handle);
                }
            }
        }

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let x = lparam.signed_loword() as f32;
        let y = lparam.signed_hiword() as f32;
        let click_count = self.state.click_state.current_count.get();
        let scale_factor = self.state.scale_factor.get();

        let input = PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: logical_point(x, y, scale_factor),
            modifiers: current_modifiers(),
            click_count,
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    /// Arke: a touch screen contact went down, moved or lifted. It is reported to GPUI as a touch
    /// event and not passed on, so Windows makes no mouse messages for it; GPUI's recognizer
    /// turns taps into clicks and drags into scrolling (#378). Other pointers (pen, touchpad)
    /// go to `DefWindowProc`, which makes mouse messages of them as before.
    fn handle_pointer_msg(&self, handle: HWND, wparam: WPARAM) -> Option<isize> {
        let pointer = u32::from(wparam.loword());
        let mut info = POINTER_INFO::default();
        // SAFETY: a valid out pointer.
        unsafe { GetPointerInfo(pointer, &raw mut info) }.ok()?;
        if info.pointerType != PT_TOUCH {
            return None;
        }
        let touches = &self.state.touches;
        crate::follow(pointer, info.pointerFlags);
        // Arke: Windows' drag loop of a drag out to other programs is running (#1621). It follows
        // the finger by the mouse pointer, which is set here to where the finger is, and has
        // nothing to do with GPUI's touch: the contact is kept apart from the next ones, and
        // reported as cancelled with them, as one that ends while GPUI can't take input.
        if in_modal_drag_loop() {
            if crate::touch_contact().is_none() {
                crate::hold_button(false);
            }
            crate::wake_drag_loop((info.ptPixelLocation.x, info.ptPixelLocation.y));
            return touches.missed(pointer, info.pointerFlags).then_some(0);
        }
        let Some(mut func) = self.state.callbacks.input.take() else {
            return touches.missed(pointer, info.pointerFlags).then_some(0);
        };
        let Some((id, phase)) = touches.event(pointer, info.pointerFlags) else {
            self.state.callbacks.input.set(Some(func));
            return None;
        };
        let mut at = info.ptPixelLocation;
        // SAFETY: `handle` is this window; a valid in/out pointer.
        unsafe { ScreenToClient(handle, &raw mut at).ok().log_err() };
        let position = logical_point(at.x as f32, at.y as f32, self.state.scale_factor.get());
        if !touches.moved_to(id, position) && phase == TouchPhase::Moved {
            self.state.callbacks.input.set(Some(func));
            return Some(0);
        }
        for unheard in touches.take_unheard() {
            func(touch_event(unheard, TouchPhase::Cancelled, position));
        }
        func(touch_event(id, phase, position));
        self.state.callbacks.input.set(Some(func));
        Some(0)
    }

    /// Arke: the window lost a pointer it was following; a touch on it is cancelled.
    fn handle_pointer_capture_changed_msg(&self, wparam: WPARAM) -> Option<isize> {
        let pointer = u32::from(wparam.loword());
        let touches = &self.state.touches;
        let Some(mut func) = self.state.callbacks.input.take() else {
            return touches
                .missed(pointer, POINTER_FLAGS(POINTER_FLAG_CANCELED.0))
                .then_some(0);
        };
        let Some(id) = touches.lost(pointer) else {
            self.state.callbacks.input.set(Some(func));
            return None;
        };
        let position = self.state.mouse_position.get();
        for unheard in touches.take_unheard() {
            func(touch_event(unheard, TouchPhase::Cancelled, position));
        }
        func(touch_event(id, TouchPhase::Cancelled, position));
        self.state.callbacks.input.set(Some(func));
        Some(0)
    }

    /// The mouse capture left this window. GPUI keeps a press armed (a click or a drag waiting
    /// for its release) until it hears a mouse up, but when another program takes the capture in
    /// the middle of a press (a program opened by a double-click coming up under the cursor) the
    /// release goes there, and the press stayed armed: the next move with no button down started
    /// a drag, and the next click dropped it. So each button still down is released here, outside
    /// the window so nothing takes it as a click or a drop, and with `click_count` 0 so the app can
    /// tell it from a real release.
    ///
    /// A window of this thread taking the capture (a menu loop, OLE drag and drop, the window's
    /// own move loop) is part of the press and is left alone; so is a change while an event is
    /// being dispatched, where GPUI can't take another. The app then finds out from the next move.
    fn handle_capture_changed_msg(&self, lparam: LPARAM) -> Option<isize> {
        let pressed = self.state.pressed_buttons.get();
        if pressed == 0 {
            return None;
        }
        let to = HWND(lparam.0 as _);
        if !to.is_invalid()
            && unsafe { GetWindowThreadProcessId(to, None) }
                == unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
        {
            return None;
        }
        // Arke: a press cut short by another program (Alt+Tab, a window popping up) is worth a line
        // in a problem report.
        log::info!(
            "mouse capture taken by another window ({:?}) with buttons {pressed:#x} down",
            to.0
        );
        let mut func = self.state.callbacks.input.take()?;
        self.state.pressed_buttons.set(0);
        for button in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            if pressed & button_bit(button) != 0 {
                func(lost_release(button));
            }
        }
        self.state.callbacks.input.set(Some(func));
        None
    }

    fn handle_xbutton_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
        handler: impl Fn(&Self, HWND, MouseButton, LPARAM) -> Option<isize>,
    ) -> Option<isize> {
        let nav_dir = match wparam.hiword() {
            XBUTTON1 => NavigationDirection::Back,
            XBUTTON2 => NavigationDirection::Forward,
            _ => return Some(1),
        };
        handler(self, handle, MouseButton::Navigate(nav_dir), lparam)
    }

    fn handle_mouse_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let mut modifiers = current_modifiers();
        // Arke: a pinch on a touchpad that Direct Manipulation didn't take reaches the window as
        // a wheel message with `MK_CONTROL` in its key state and no real Ctrl key down, so the
        // thread's key state (`current_modifiers`) says no Ctrl and the app scrolled instead of
        // zooming. Believe the message's own key state too (as Windows does for Ctrl+wheel).
        // Redo this when gpui-pre-windows is upgraded, until upstream has it.
        if u32::from(wparam.loword()) & MK_CONTROL.0 != 0 {
            modifiers.control = true;
        }

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_amount = match modifiers.shift {
            true => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_chars
                .get(),
            false => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_lines
                .get(),
        };

        let wheel_distance =
            (wparam.signed_hiword() as f32 / WHEEL_DELTA as f32) * wheel_scroll_amount as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: ScrollDelta::Lines(match modifiers.shift {
                true => Point {
                    x: wheel_distance,
                    y: 0.0,
                },
                false => Point {
                    y: wheel_distance,
                    x: 0.0,
                },
            }),
            modifiers,
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_horizontal_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_chars = self
            .system_settings()
            .mouse_wheel_settings
            .wheel_scroll_chars
            .get();

        let wheel_distance =
            (-wparam.signed_hiword() as f32 / WHEEL_DELTA as f32) * wheel_scroll_chars as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let event = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: ScrollDelta::Lines(Point {
                x: wheel_distance,
                y: 0.0,
            }),
            modifiers: current_modifiers(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !func(event).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn retrieve_caret_position(&self) -> Option<POINT> {
        self.with_input_handler_and_scale_factor(|input_handler, scale_factor| {
            Some(ime_caret_point(
                ime_caret_bounds(input_handler)?,
                scale_factor,
            ))
        })
    }

    fn handle_ime_position(&self, handle: HWND) -> Option<isize> {
        if let Some(caret_position) = self.retrieve_caret_position() {
            self.update_ime_position(handle, caret_position);
        }
        Some(0)
    }

    pub(crate) fn update_ime_position(&self, handle: HWND, caret_position: POINT) {
        let Some(ctx) = ImeContext::get(handle) else {
            return;
        };
        unsafe {
            ImmSetCompositionWindow(*ctx, &ime_composition_form(caret_position))
                .ok()
                .log_err();

            ImmSetCandidateWindow(*ctx, &ime_candidate_form(0, caret_position))
                .ok()
                .log_err();
        }
    }

    /// Arke: `WM_IME_REQUEST`. The bridge Windows runs between a window that speaks IMM32 and
    /// the input methods built on Text Services (the current Microsoft Pinyin, WeChat's and most
    /// Chinese ones) asks where a character of the composition is drawn
    /// (`IMR_QUERYCHARPOSITION`) before it falls back to the composition and candidate windows
    /// set when the composition started, and some input methods ask for those
    /// (`IMR_COMPOSITIONWINDOW`, `IMR_CANDIDATEWINDOW`) instead of reading what was set.
    /// Upstream left them all to `DefWindowProc`, which knows nothing of GPUI's text, so the
    /// candidate window went where the bridge guessed: a corner of the screen, or off it (#2140).
    fn handle_ime_request(&self, handle: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        if lparam.0 == 0 {
            return None;
        }
        match wparam.0 as u32 {
            IMR_QUERYCHARPOSITION => {
                // SAFETY: for this request `lparam` points to the input method's
                // `IMECHARPOSITION`, which it sized in `dwSize` (checked below).
                let query = unsafe { &mut *(lparam.0 as *mut IMECHARPOSITION) };
                if (query.dwSize as usize) < std::mem::size_of::<IMECHARPOSITION>() {
                    return None;
                }
                let char_pos = query.dwCharPos as usize;
                let (char_rect, document) =
                    self.with_input_handler_and_scale_factor(|input_handler, scale_factor| {
                        // `dwCharPos` counts from the start of the composition, or of the
                        // selection a composition about to start replaces.
                        let start = input_handler
                            .marked_text_range()
                            .map(|marked| marked.start)
                            .or_else(|| {
                                input_handler
                                    .selected_text_range(false)
                                    .map(|selection| selection.range.start)
                            })?;
                        let at = start + char_pos;
                        let char_bounds = input_handler
                            .bounds_for_range(at..at)
                            .or_else(|| ime_caret_bounds(input_handler))?;
                        let document = input_handler.element_bounds().unwrap_or(char_bounds);
                        Some((
                            ime_physical_rect(char_bounds, scale_factor),
                            ime_physical_rect(document, scale_factor),
                        ))
                    })?;
                let char_rect = client_rect_to_screen(handle, char_rect)?;
                let document = client_rect_to_screen(handle, document)?;
                query.pt = POINT {
                    x: char_rect.left,
                    y: char_rect.top,
                };
                query.cLineHeight = (char_rect.bottom - char_rect.top).max(1) as u32;
                query.rcDocument = document;
                Some(1)
            }
            IMR_COMPOSITIONWINDOW => {
                let caret = self.retrieve_caret_position()?;
                // SAFETY: for this request `lparam` points to a `COMPOSITIONFORM` to fill.
                let form = unsafe { &mut *(lparam.0 as *mut COMPOSITIONFORM) };
                *form = ime_composition_form(caret);
                Some(1)
            }
            IMR_CANDIDATEWINDOW => {
                let caret = self.retrieve_caret_position()?;
                // SAFETY: for this request `lparam` points to a `CANDIDATEFORM` to fill; its
                // `dwIndex` says which candidate window is asked about.
                let form = unsafe { &mut *(lparam.0 as *mut CANDIDATEFORM) };
                *form = ime_candidate_form(form.dwIndex, caret);
                Some(1)
            }
            _ => None,
        }
    }

    fn update_ime_enabled(&self, handle: HWND) {
        let (ime_enabled, field) = self
            .with_input_handler(|input_handler| {
                (
                    input_handler.query_accepts_text_input(),
                    input_handler.focus_id(),
                )
            })
            .unwrap_or((false, None));
        // Arke: a text field that just took the keyboard gets the window's input context back if
        // the window is left without one, whatever was last set here: the state kept here only
        // says what was set, and a field typed in with no context takes Latin letters only
        // (D#2075). Asked only when the field changes, so frames cost nothing more.
        let field_changed = self.state.ime_field.replace(field) != field;
        if field_changed && ime_enabled && self.state.ime_enabled.get() {
            cancel_composition(handle);
        }
        if ime_enabled == self.state.ime_enabled.get() {
            if ime_enabled && field_changed && ImeContext::get(handle).is_none() {
                unsafe {
                    ImmAssociateContextEx(handle, HIMC::default(), IACE_DEFAULT)
                        .ok()
                        .log_err();
                }
            }
            return;
        }
        self.state.ime_enabled.set(ime_enabled);
        unsafe {
            if ime_enabled {
                ImmAssociateContextEx(handle, HIMC::default(), IACE_DEFAULT)
                    .ok()
                    .log_err();
            } else {
                // The IME context is per-thread, so without this check a change in this
                // window's text input state could commit an IME composition happening in another window.
                if GetFocus() == handle
                    && let Some(ctx) = ImeContext::get(handle)
                {
                    ImmNotifyIME(*ctx, NI_COMPOSITIONSTR, CPS_COMPLETE, 0)
                        .ok()
                        .log_err();
                }
                ImmAssociateContextEx(handle, HIMC::default(), 0)
                    .ok()
                    .log_err();
            }
        }
    }

    fn handle_ime_composition(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let ctx = ImeContext::get(handle)?;
        self.handle_ime_composition_inner(*ctx, lparam)
    }

    fn handle_ime_composition_inner(&self, ctx: HIMC, lparam: LPARAM) -> Option<isize> {
        let lparam = lparam.0 as u32;
        if lparam == 0 {
            // Japanese IME may send this message with lparam = 0, which indicates that
            // there is no composition string.
            self.with_input_handler(|input_handler| {
                if changes_field("", input_handler.marked_text_range()) {
                    input_handler.replace_text_in_range(None, "");
                }
            })?;
            Some(0)
        } else {
            if lparam & GCS_RESULTSTR.0 > 0 {
                let comp_result = parse_ime_composition_string(ctx, GCS_RESULTSTR)?;
                let text = String::from_utf16_lossy(&comp_result);
                self.with_input_handler(|input_handler| {
                    if changes_field(&text, input_handler.marked_text_range()) {
                        input_handler.replace_text_in_range(None, &text);
                    }
                })?;
            }
            if lparam & GCS_COMPSTR.0 > 0 {
                let comp_string = parse_ime_composition_string(ctx, GCS_COMPSTR)?;
                let caret_pos =
                    (!comp_string.is_empty() && lparam & GCS_CURSORPOS.0 > 0).then(|| {
                        let cursor_pos = retrieve_composition_cursor_position(ctx);
                        let pos = if should_use_ime_cursor_position(ctx, cursor_pos) {
                            cursor_pos
                        } else {
                            comp_string.len()
                        };
                        pos..pos
                    });
                let text = String::from_utf16_lossy(&comp_string);
                self.with_input_handler(|input_handler| {
                    if changes_field(&text, input_handler.marked_text_range()) {
                        input_handler.replace_and_mark_text_in_range(None, &text, caret_pos);
                    }
                })?;
            }
            if lparam & (GCS_RESULTSTR.0 | GCS_COMPSTR.0) > 0 {
                return Some(0);
            }

            // currently, we don't care other stuff
            None
        }
    }

    fn handle_calc_client_size(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if !self.hide_title_bar || self.state.is_fullscreen() || wparam.0 == 0 {
            return None;
        }

        unsafe {
            let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
            let saved_top = (*params).rgrc[0].top;
            let result = DefWindowProcW(handle, WM_NCCALCSIZE, wparam, lparam);
            (*params).rgrc[0].top = saved_top;
            if self.state.is_maximized() {
                let dpi = GetDpiForWindow(handle);
                (*params).rgrc[0].top += get_frame_thicknessx(dpi);
            }
            Some(result.0 as isize)
        }
    }

    // zed#63821: Windows 10 top border, from `top_border_height` to `update_frame_margins`.
    /// Height, in physical pixels, of the system border along the top edge of
    /// the client area. Zero when the window does not need one.
    ///
    /// [`Self::handle_calc_client_size`] gives the whole top edge of the window
    /// rect to the client area so that the system title bar disappears. The
    /// left, right and bottom borders survive that, because `DefWindowProc`
    /// still insets the client rect by the resize frame on those sides, leaving
    /// room for DWM to draw them in. The top edge has no such room left.
    ///
    /// On Windows 11 that costs nothing: DWM paints the border in its own frame
    /// layer, composited over the top edge of the window (the same layer that
    /// gives every window rounded corners without the application taking part),
    /// so it does not care what the client rect says. On Windows 10 DWM only
    /// paints a top border where the window has frame area of its own, so the
    /// border disappears entirely.
    ///
    /// Windows 10 needs the border put back by hand. [`Self::update_frame_margins`]
    /// extends the DWM frame exactly this far into the client area and the
    /// renderer leaves that row alone ([`Self::top_border_color`]), so DWM
    /// draws the real border into it.
    ///
    /// The one alternative, leaving a pixel of *non-client* area for it
    /// (`rgrc[0].top + 1`), was measured and rejected: DWM does draw a correct
    /// border, and a full native caption above the window along with it, which
    /// is the thing the pixel is there to get rid of. DWM draws either the
    /// whole top frame or none of it.
    pub(crate) fn top_border_height(&self) -> u32 {
        if !self.needs_win10_top_border() {
            return 0;
        }
        // A maximized or fullscreen window has no visible border: its resize
        // frame hangs off the edges of the monitor and is clipped away.
        if self.state.is_maximized() || self.state.is_fullscreen() {
            return 0;
        }
        TOP_BORDER_HEIGHT
    }

    /// Whether this window has to put its top border back by hand, which only
    /// windows that hide the system title bar need, and only on Windows 10.
    ///
    /// Arke: never an anchored popup (a menu level). It is a `WS_POPUP` with no
    /// frame, so there is no border to restore, and it is never activated, so it
    /// would carry the inactive border at all times.
    pub(crate) fn needs_win10_top_border(&self) -> bool {
        self.hide_title_bar && !self.popup && is_windows_10()
    }

    /// Show the inactive top border, or hide it and let DWM draw the active one.
    ///
    /// Deliberately not part of the rendered frame: the border changes on every
    /// focus change, GPUI does not redraw a window whose scene has not changed,
    /// and forcing a redraw costs a whole frame - measured at 45-60ms - during
    /// which the row still shows the previous state while DWM has already
    /// switched, which reads as a flash. Swapping a composition visual instead
    /// takes a commit and lands with DWM's own change.
    pub(crate) fn update_top_border(&self) {
        if !self.needs_win10_top_border() {
            return;
        }
        let visible = !self.state.active.get() && self.top_border_height() > 0;
        // A draw may be in flight when activation changes; the next one applies
        // the same state anyway, so there is nothing to retry.
        if let Ok(renderer) = self.state.renderer.try_borrow() {
            renderer.set_top_border_visible(visible).log_err();
        }
    }

    /// Extend the DWM frame exactly [`TOP_BORDER_HEIGHT`] pixels into the client
    /// area, so that DWM draws its own border there and the renderer can leave
    /// that row transparent for it to show through.
    ///
    /// The margin has to be exactly the border height. Extending by the whole
    /// top frame instead (as an app that keeps `WS_CAPTION` would) makes DWM
    /// fill it with caption rather than border. Extending at all also makes DWM
    /// render the border of a light-themed window pure white, which is why
    /// these windows ask for a dark frame regardless of theme; see
    /// [`configure_dwm_dark_mode`].
    pub(crate) fn update_frame_margins(&self, handle: HWND) {
        if !self.needs_win10_top_border() {
            return;
        }
        // Retracts to nothing while maximized or fullscreen, where
        // `top_border_height` is zero because there is no visible border.
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: self.top_border_height() as i32,
            cyBottomHeight: 0,
        };
        let extended = unsafe { DwmExtendFrameIntoClientArea(handle, &margins) };
        // Arke (#1868): kept for the resize border's log line (`note_resize_inputs`).
        self.frame_margins_result.set(Some(
            extended.as_ref().map_or_else(|err| err.code().0, |_| 0),
        ));
        extended.log_err();
    }

    fn handle_activate_msg(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        let activated = wparam.loword() > 0;

        // zed#63821: the inactive top border follows activation.
        self.state.active.set(activated);
        self.update_top_border();

        // Arke: noted as told only when it was; a borrowed adapter is told on the next tree
        // update instead (`a11y_tree_update`).
        let events = self
            .state
            .a11y
            .try_borrow_mut()
            .ok()
            .and_then(|mut a11y| {
                let a11y = a11y.as_mut()?;
                a11y.told_focused = activated;
                a11y.adapter.update_window_focus_state(activated)
            });
        if let Some(events) = events {
            events.raise();
        }

        let this = self.clone();

        if !activated {
            this.state.cursor_visible.store(true, Ordering::Relaxed);
        }

        // When the window is activated (gains focus), reset the modifier tracking state.
        // This fixes the issue where Alt-Tab away and back leaves stale modifier state
        // (especially the Alt key) because Windows doesn't always send key-up events to
        // windows that have lost focus.
        if activated {
            this.state.last_reported_modifiers.set(None);
            this.state.last_reported_capslock.set(None);

            if let Some(mut func) = this.state.callbacks.input.take() {
                let input = PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: current_modifiers(),
                    capslock: current_capslock(),
                });
                func(input);
                this.state.callbacks.input.set(Some(func));
            }
        }

        self.executor
            .spawn(async move {
                if let Some(mut func) = this.state.callbacks.active_status_change.take() {
                    func(activated);
                    this.state.callbacks.active_status_change.set(Some(func));
                }
            })
            .detach();

        None
    }

    fn handle_wm_getobject(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let result = {
            let mut a11y = self.state.a11y.borrow_mut();
            let a11y = a11y.as_mut()?;
            a11y.adapter.handle_wm_getobject(
                accesskit_windows::WPARAM(wparam.0),
                accesskit_windows::LPARAM(lparam.0),
                &mut a11y.activation_handler,
            )?
        };
        // The borrow above must be dropped before calling `.into()`, because
        // it calls `UiaReturnRawElementProvider` which may send a nested
        // `WM_GETOBJECT` back into this window procedure.
        let lresult: accesskit_windows::LRESULT = result.into();
        Some(lresult.0)
    }

    fn handle_create_msg(&self, handle: HWND) -> Option<isize> {
        if self.hide_title_bar {
            // zed#63821
            self.update_frame_margins(handle);
            notify_frame_changed(handle);
            Some(0)
        } else {
            None
        }
    }

    fn handle_dpi_changed_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let new_dpi = wparam.loword() as f32;

        let is_maximized = self.state.is_maximized();
        let new_scale_factor = new_dpi / USER_DEFAULT_SCREEN_DPI as f32;
        self.state.scale_factor.set(new_scale_factor);
        self.state.border_offset.update(handle).log_err();

        self.state
            .direct_manipulation
            .set_scale_factor(new_scale_factor);

        if is_maximized {
            // Get the monitor and its work area at the new DPI
            let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
            let mut monitor_info: MONITORINFO = unsafe { std::mem::zeroed() };
            monitor_info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool() {
                let work_area = monitor_info.rcWork;
                let width = work_area.right - work_area.left;
                let height = work_area.bottom - work_area.top;

                // Update the window size to match the new monitor work area
                // This will trigger WM_SIZE which will handle the size change
                unsafe {
                    SetWindowPos(
                        handle,
                        None,
                        work_area.left,
                        work_area.top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    )
                    .context("unable to set maximized window position after dpi has changed")
                    .log_err();
                }

                // SetWindowPos may not send WM_SIZE for maximized windows in some cases,
                // so we manually update the size to ensure proper rendering
                let device_size = size(DevicePixels(width), DevicePixels(height));
                self.handle_size_change(device_size, new_scale_factor, true);
            }
        } else {
            // For non-maximized windows, use the suggested RECT from the system
            let rect = unsafe { &*(lparam.0 as *const RECT) };
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            // this will emit `WM_SIZE` and `WM_MOVE` right here
            // even before this function returns
            // the new size is handled in `WM_SIZE`
            unsafe {
                SetWindowPos(
                    handle,
                    None,
                    rect.left,
                    rect.top,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .context("unable to set window position after dpi has changed")
                .log_err();
            }
        }

        Some(0)
    }

    fn handle_display_change_msg(self: &Rc<Self>, handle: HWND) -> Option<isize> {
        let new_monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if new_monitor.is_invalid() {
            log::error!("No monitor detected!");
            return None;
        }
        let new_display = WindowsDisplay::new(WindowsDisplay::display_id_for_monitor(new_monitor))?;
        self.set_display(new_display);
        Some(0)
    }

    // Windows can deliver `WM_DISPLAYCHANGE` and `WM_MOVE` while GPUI is
    // updating a window (e.g. a clipboard read during a draw pumps sent
    // messages), so report the change after that update completes.
    fn set_display(self: &Rc<Self>, display: WindowsDisplay) {
        self.state.display.set(display);
        let this = self.clone();
        self.executor
            .spawn(async move {
                if let Some(mut callback) = this.state.callbacks.display_changed.take() {
                    callback();
                    this.state.callbacks.display_changed.set(Some(callback));
                }
            })
            .detach();
    }

    fn handle_hit_test_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        if self.popup {
            // Arke: a popup is all client area, or lets the mouse through: all of it while a
            // menu fades out, and outside its hit area (the room around a menu's panel for the
            // shadow), so a press there reaches what is below, as File Explorer's menus do.
            // Windows passes such a press only to a window of this thread: over the desktop or
            // another program the popup takes it itself, and closes, rather than it going nowhere.
            let through = self.mouse_passthrough.get()
                || self.hit_area.get().is_some_and(|area| {
                    let screen = POINT {
                        x: lparam.signed_loword().into(),
                        y: lparam.signed_hiword().into(),
                    };
                    let mut at = screen;
                    let outside = unsafe { ScreenToClient(handle, &mut at) }.as_bool()
                        && !(area.left <= at.x
                            && at.x < area.right
                            && area.top <= at.y
                            && at.y < area.bottom)
                        && thread_window_under(handle, screen);
                    // A press passed on to the window below closes the menu: logged (only for a
                    // press, not every move) so a click on a row that lands outside the panel
                    // shows where the panel was taken to be (#2266).
                    if outside && is_virtual_key_pressed(VK_LBUTTON) {
                        let mut window = RECT::default();
                        let _ = unsafe { GetWindowRect(handle, &mut window) };
                        log::info!(
                            "popup lets a left press through: screen ({}, {}), client ({}, {}), \
                             hit area ({}, {})-({}, {}), window ({}, {})-({}, {})",
                            screen.x,
                            screen.y,
                            at.x,
                            at.y,
                            area.left,
                            area.top,
                            area.right,
                            area.bottom,
                            window.left,
                            window.top,
                            window.right,
                            window.bottom,
                        );
                    }
                    outside
                });
            return Some(if through {
                HTTRANSPARENT as isize
            } else {
                HTCLIENT as isize
            });
        }
        if self.state.is_fullscreen() {
            return None;
        }

        let screen_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        let mut cursor_point = screen_point;
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };

        let mut client = RECT::default();
        let client_known = unsafe { GetClientRect(handle, &mut client) }.is_ok();
        let in_client = !client_known || in_client_area(cursor_point, &client);

        // Arke (#1868): a window without the system title bar is resized by the borders worked
        // out in `resize_border_at`, the one place for all eight. The system answers the frame
        // it keeps left, right and below; the top has no frame left (see
        // `handle_calc_client_size`), so its band lies inside the client area. On Windows 10
        // 1809 (LTSC 2019) the other three sides didn't resize either: a side whose frame is too
        // thin gets the band inside the client area as the top does, and a frame where the
        // system gives no resize border gets this answer instead.
        if self.hide_title_bar
            && self.is_resizable
            && !self.state.is_maximized()
            && client_known
            && let Some(window) = window_rect(handle)
        {
            // The client area's corner on screen; `ScreenToClient` only shifts the point.
            let client_left = screen_point.x - cursor_point.x;
            let client_top = screen_point.y - cursor_point.y;
            let frame = FrameInsets {
                left: client_left - window.left,
                top: client_top - window.top,
                right: window.right - (client_left + client.right),
                bottom: window.bottom - (client_top + client.bottom),
            };
            let at = POINT {
                x: screen_point.x - window.left,
                y: screen_point.y - window.top,
            };
            let size = (window.right - window.left, window.bottom - window.top);
            let metrics = ResizeMetrics::of(handle);
            let band = metrics.band();
            let own = resize_border_at(at, size, frame, band);
            // Outside the client area the system is asked first (see `frame_answer`).
            let system = (!in_client)
                .then(|| unsafe { DefWindowProcW(handle, WM_NCHITTEST, WPARAM(0), lparam) }.0);
            // What the borders are decided from, once per window: a report from 1809 still showed
            // only the top resizing, and the answers alone don't tell why.
            if (system.is_some() || own.is_some()) && !self.resize_inputs_noted.replace(true) {
                self.note_resize_inputs(handle, window, frame, metrics, own, system);
            }
            if let Some(system) = system {
                return Some(frame_answer(own, system));
            }
            if let Some(hit) = own {
                return Some(hit as isize);
            }
        }

        // Arke (#658): the frame around the client area (the resize borders left, right and
        // below, and the system's title bar when it draws one) is the system's to answer. The
        // window controls are areas of the client, and the app answers for the point where it
        // last saw the pointer, not this one: asked out here, a title bar the pointer just left
        // could take the border's place. So it isn't asked.
        if !in_client {
            return None;
        }

        self.window_control_at(cursor_point)
            .and_then(|area| match area {
                WindowControlArea::Drag if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Drag => None,
                WindowControlArea::Close => Some(HTCLOSE as _),
                WindowControlArea::Max if self.is_resizable => Some(HTMAXBUTTON as _),
                WindowControlArea::Max if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Max => Some(HTNOWHERE as _),
                WindowControlArea::Min if self.is_minimizable => Some(HTMINBUTTON as _),
                WindowControlArea::Min if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Min => Some(HTNOWHERE as _),
            })
    }

    /// Arke: the window control the app draws at `client` (physical pixels in the client area),
    /// if any. Asked for this point, which the system asks about, as File Explorer answers; the
    /// point where the app last saw the pointer is a move behind (the pointer jumped onto the
    /// maximize button: no snap layouts, #658). Not asked during a modal drag or an input
    /// callback, when the app can't answer (see `begin_modal_drag`).
    fn window_control_at(&self, client: POINT) -> Option<WindowControlArea> {
        if in_modal_drag() {
            return None;
        }
        let mut callback = self.state.callbacks.hit_test_window_control.take()?;
        let scale_factor = self.state.scale_factor.get();
        let area = callback(logical_point(
            client.x as f32,
            client.y as f32,
            scale_factor,
        ));
        self.state
            .callbacks
            .hit_test_window_control
            .set(Some(callback));
        area
    }

    /// Arke (#1754): a left press in the client area at `lparam` (client pixels). If it is the
    /// second press of a double click begun on the title bar and the app has the title bar there
    /// too, the system's hit test found the client area this time (it couldn't ask the app), and
    /// the press does what a double click on the title bar does. Returns the answer then.
    fn caption_double_in_client(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let client = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        let mut screen = client;
        if !unsafe { ClientToScreen(handle, &mut screen) }.as_bool() {
            self.state.caption_clicks.forget();
            return None;
        }
        // Message times are milliseconds that wrap around; the bits are what count.
        let time = unsafe { GetMessageTime() }.cast_unsigned();
        let rule = self.state.click_state.system_rule();
        if !self
            .state
            .caption_clicks
            .press_in_client(time, screen, rule)
        {
            return None;
        }
        let area = self.window_control_at(client);
        let title_bar = area == Some(WindowControlArea::Drag) && self.is_movable;
        log::info!(
            "title bar: the second press of a double click arrived as a client press (the app has \
             {area:?} there){}",
            if title_bar {
                "; taken as a double click on the title bar"
            } else {
                ""
            }
        );
        if !title_bar {
            return None;
        }
        let at = LPARAM(((screen.y as u16 as isize) << 16) | (screen.x as u16 as isize));
        Some(
            unsafe { DefWindowProcW(handle, WM_NCLBUTTONDBLCLK, WPARAM(HTCAPTION as usize), at) }.0,
        )
    }

    /// Arke (#1868): logs, once per window, everything its resize borders are decided from: the
    /// Windows build, the DPIs, the system's sizing frame and padded border, the window's size and
    /// frame, the band and whether each side is resized by its frame or from inside its edge, the
    /// window style, whether `DwmExtendFrameIntoClientArea` succeeded, and the system's own
    /// answer in the middle of each side's frame. Called on the first hit test that lands on the
    /// frame or a resize border; `own` and `system` are the answers for that point.
    fn note_resize_inputs(
        &self,
        handle: HWND,
        window: RECT,
        frame: FrameInsets,
        metrics: ResizeMetrics,
        own: Option<u32>,
        system: Option<isize>,
    ) {
        let band = metrics.band();
        let (width, height) = (window.right - window.left, window.bottom - window.top);
        let side = |inset: i32| {
            if frame_resizes_side(inset, band) {
                "frame"
            } else {
                "inside"
            }
        };
        // The system's answer at a point in the middle of a side's frame, if it has one there.
        let system_at = |inset: i32, x: i32, y: i32| {
            let lparam = screen_lparam(x, y);
            (inset > 0)
                .then(|| unsafe { DefWindowProcW(handle, WM_NCHITTEST, WPARAM(0), lparam) }.0)
        };
        let middle_x = window.left + width / 2;
        let middle_y = window.top + height / 2;
        let left_x = window.left + frame.left / 2;
        let right_x = window.right - 1 - frame.right / 2;
        let bottom_y = window.bottom - 1 - frame.bottom / 2;
        let system_left = system_at(frame.left, left_x, middle_y);
        let system_right = system_at(frame.right, right_x, middle_y);
        let system_bottom = system_at(frame.bottom, middle_x, bottom_y);
        let style = unsafe { get_window_long(handle, GWL_STYLE) } as u32;
        let ex_style = unsafe { get_window_long(handle, GWL_EXSTYLE) } as u32;
        let system_dpi = unsafe { GetDpiForSystem() };
        log::info!(
            "resize border: build {}, dpi {} (system {system_dpi}), sizing frame {} + padded border \
             {} = band {band} px; window {width}x{height}, frame {} {} {} {} px (left top right \
             bottom), resized by {} {} {} {}; style {style:#010x} ex {ex_style:#010x}, zoomed {}, \
             frame margins {}; the system answers {} {} {} (left right bottom); here {} by the \
             system, {} used",
            windows_build_number(),
            metrics.dpi,
            metrics.size_frame,
            metrics.padded_border,
            frame.left,
            frame.top,
            frame.right,
            frame.bottom,
            side(frame.left),
            side(frame.top),
            side(frame.right),
            side(frame.bottom),
            unsafe { IsZoomed(handle) }.as_bool(),
            self.frame_margins_result
                .get()
                .map_or_else(|| "not set".to_owned(), |hr| format!("{hr:#010x}")),
            answer_text(system_left),
            answer_text(system_right),
            answer_text(system_bottom),
            answer_text(system),
            match (system, own) {
                (Some(system), _) => frame_answer(own, system).to_string(),
                (None, Some(hit)) => hit.to_string(),
                (None, None) => "none".to_owned(),
            },
        );
    }

    /// Arke (#1868): a left press on a resize border goes to `DefWindowProc`, which runs the
    /// system's resize loop and returns once it ends, and not to the app (see
    /// `handle_nc_mouse_down_msg`). The first press of each window logs whether that loop
    /// started, so a report tells a border the system won't resize by from one that isn't hit.
    fn handle_resize_press(&self, handle: HWND, wparam: WPARAM, lparam: LPARAM) -> isize {
        self.size_move_entered.set(false);
        let result = unsafe { DefWindowProcW(handle, WM_NCLBUTTONDOWN, wparam, lparam) };
        if !self.resize_press_noted.replace(true) {
            let style = unsafe { get_window_long(handle, GWL_STYLE) } as u32;
            log::info!(
                "resize border: a press on {} {} the system's resize loop (style {style:#010x})",
                wparam.0,
                if self.size_move_entered.get() {
                    "started"
                } else {
                    "did not start"
                },
            );
        }
        result.0
    }

    fn handle_nc_mouse_move_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE | TME_NONCLIENT);
        self.restore_cursor_after_hide();

        let mut func = self.state.callbacks.input.take()?;
        let scale_factor = self.state.scale_factor.get();

        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            pressed_button: None,
            modifiers: current_modifiers(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { None }
    }

    fn handle_nc_mouse_down_msg(
        &self,
        handle: HWND,
        msg: u32,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        // Arke (#658, zed-industries/zed#67410): a left press on a resize border starts the
        // system's resize loop in `DefWindowProc`, which also takes the release. It doesn't reach
        // the app: a listener that kept it (stopped its propagation) would leave the window
        // unable to resize, and the others would be left holding a press with no release.
        if button == MouseButton::Left && is_resize_border(wparam.0 as u32) {
            return None;
        }
        // Arke (#1754): what a left press on the title bar is, by the system's message and its own
        // double-click rule (see `CaptionPress`).
        let caption = (button == MouseButton::Left && wparam.0 as u32 == HTCAPTION).then(|| {
            let at = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            let time = unsafe { GetMessageTime() }.cast_unsigned();
            let rule = self.state.click_state.system_rule();
            self.state
                .caption_clicks
                .press(msg == WM_NCLBUTTONDBLCLK, time, at, rule)
        });
        if button == MouseButton::Left && caption.is_none() {
            // On the frame or a caption button: no double click on the title bar goes on.
            self.state.caption_clicks.forget();
        }
        // Arke (#1754): whether the app was told about this press (see `release_taken_press`).
        let mut told = false;
        let mut click_count = 0;
        if let Some(mut func) = self.state.callbacks.input.take() {
            told = true;
            let scale_factor = self.state.scale_factor.get();
            let mut cursor_point = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
            let physical_point = point(DevicePixels(cursor_point.x), DevicePixels(cursor_point.y));
            click_count = self.state.click_state.update(button, physical_point);

            let input = PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
                modifiers: current_modifiers(),
                click_count,
                first_mouse: false,
            });
            let handled = !func(input).propagate;
            self.state.callbacks.input.set(Some(func));

            if handled {
                if let Some(caption) = caption {
                    log_caption_press(msg, caption, click_count, "the app took it");
                }
                return Some(0);
            }
        } else {
        };

        // Arke (#1754): the second press of a double click on the title bar that the system
        // reported as a single press does what the system does with a double click there
        // (maximize or restore), instead of starting the move loop.
        if caption == Some(CaptionPress::Missed) {
            log_caption_press(
                msg,
                CaptionPress::Missed,
                click_count,
                "taken as a double click",
            );
            return Some(unsafe { DefWindowProcW(handle, WM_NCLBUTTONDBLCLK, wparam, lparam) }.0);
        }
        if let Some(caption) = caption {
            let what = match caption {
                CaptionPress::Double => "the system's double click",
                CaptionPress::Single | CaptionPress::Missed => "a single press",
            };
            log_caption_press(msg, caption, click_count, what);
        }

        // Since these are handled in handle_nc_mouse_up_msg we must prevent the default window proc
        if button == MouseButton::Left {
            match wparam.0 as u32 {
                HTMINBUTTON => self.state.nc_button_pressed.set(Some(HTMINBUTTON)),
                HTMAXBUTTON => self.state.nc_button_pressed.set(Some(HTMAXBUTTON)),
                HTCLOSE => self.state.nc_button_pressed.set(Some(HTCLOSE)),
                _ => {
                    // Arke (#1754): `DefWindowProc` runs here rather than after this returns, so
                    // what it did with the press can be told to the app.
                    let answer = unsafe { DefWindowProcW(handle, msg, wparam, lparam) };
                    if told {
                        self.release_taken_press(button);
                    }
                    return Some(answer.0);
                }
            };
            Some(0)
        } else {
            None
        }
    }

    /// Arke (#1754): `DefWindowProc` has handled a press of `button` on the frame that the app was
    /// told about. On the title bar it runs the system's move loop, which ends on the release and
    /// keeps it: no `WM_NCLBUTTONUP` follows. The app went on holding the press until the pointer
    /// next moved, and Arke takes a second press of a button it holds for a press whose release
    /// went elsewhere: it kept the second press of a double click for itself, so `DefWindowProc`
    /// never saw the `WM_NCLBUTTONDBLCLK` and the window wasn't maximized. A double click made
    /// by hand got through because the move the system sends after its loop came first; one a
    /// program sends (`SendInput`) has its second press queued already, ahead of that move. So
    /// a release the system kept is told to the app now, as for a press another window took
    /// (`handle_capture_changed_msg`). A press it didn't keep (the button is still down, as after
    /// the double click itself) gets its own release as before.
    fn release_taken_press(&self, button: MouseButton) {
        let Some(release) = taken_release(button, is_virtual_key_pressed(button_vk(button))) else {
            return;
        };
        let Some(mut func) = self.state.callbacks.input.take() else {
            return;
        };
        func(release);
        self.state.callbacks.input.set(Some(func));
    }

    fn handle_nc_mouse_up_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if let Some(mut func) = self.state.callbacks.input.take() {
            let scale_factor = self.state.scale_factor.get();

            let mut cursor_point = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
            let input = PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
                modifiers: current_modifiers(),
                click_count: 1,
            });
            let handled = !func(input).propagate;
            self.state.callbacks.input.set(Some(func));

            if handled {
                return Some(0);
            }
        } else {
        }

        // Arke: a right click on the title bar opens the system menu, which `DefWindowProc` shows
        // only for a window with `WS_SYSMENU` (see `system_menu.rs`). It gets here only when the
        // app didn't take the click.
        if button == MouseButton::Right && wparam.0 as u32 == HTCAPTION && self.own_system_menu {
            let at = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            self.show_system_menu(at, false);
            return Some(0);
        }

        let last_pressed = self.state.nc_button_pressed.take();
        if button == MouseButton::Left
            && let Some(last_pressed) = last_pressed
        {
            let handled = match (wparam.0 as u32, last_pressed) {
                (HTMINBUTTON, HTMINBUTTON) if self.is_minimizable => {
                    unsafe { ShowWindowAsync(handle, SW_MINIMIZE).ok().log_err() };
                    true
                }
                (HTMINBUTTON, HTMINBUTTON) => true,
                (HTMAXBUTTON, HTMAXBUTTON) if self.is_resizable => {
                    if self.state.is_maximized() {
                        unsafe { ShowWindowAsync(handle, SW_NORMAL).ok().log_err() };
                    } else {
                        unsafe { ShowWindowAsync(handle, SW_MAXIMIZE).ok().log_err() };
                    }
                    true
                }
                (HTMAXBUTTON, HTMAXBUTTON) => true,
                (HTCLOSE, HTCLOSE) => {
                    unsafe {
                        PostMessageW(Some(handle), WM_CLOSE, WPARAM::default(), LPARAM::default())
                            .log_err()
                    };
                    true
                }
                _ => false,
            };
            if handled {
                return Some(0);
            }
        }

        None
    }

    fn handle_cursor_changed(&self, lparam: LPARAM) -> Option<isize> {
        let had_cursor = self.state.current_cursor.get().is_some();

        self.state.current_cursor.set(if lparam.0 == 0 {
            None
        } else {
            Some(HCURSOR(lparam.0 as _))
        });

        if had_cursor != self.state.current_cursor.get().is_some() {
            unsafe { SetCursor(self.state.current_cursor.get()) };
        }

        Some(0)
    }

    fn handle_set_cursor(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        if unsafe { !IsWindowEnabled(handle).as_bool() }
            || is_resize_border(u32::from(lparam.loword()))
        {
            return None;
        }
        let cursor = if self.state.cursor_visible.load(Ordering::Relaxed) {
            self.state.current_cursor.get()
        } else {
            None
        };
        unsafe {
            SetCursor(cursor);
        };
        Some(0)
    }

    fn handle_system_settings_changed(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != 0 {
            self.state.click_state.system_update(wparam.0);
            self.state.border_offset.update(handle).log_err();
            // system settings may emit a window message which wants to take the refcell self.state, so drop it

            self.system_settings().update(wparam.0);
        } else {
            self.handle_system_theme_changed(handle, lparam)?;
        };

        Some(0)
    }

    fn handle_system_theme_changed(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        // lParam is a pointer to a string that indicates the area containing the system parameter
        // that was changed.
        let parameter = PCWSTR::from_raw(lparam.0 as _);
        if unsafe { !parameter.is_null() && !parameter.is_empty() }
            && let Some(parameter_string) = unsafe { parameter.to_string() }.log_err()
        {
            log::info!("System settings changed: {}", parameter_string);
            if parameter_string.as_str() == "ImmersiveColorSet" {
                let new_appearance = system_appearance()
                    .context("unable to get system appearance when handling ImmersiveColorSet")
                    .log_err()?;

                let changed = new_appearance != self.state.appearance.get();
                self.state.appearance.set(new_appearance);
                // Arke: also when only the accent color changed, which this message reports too.
                let mut callback = self.state.callbacks.appearance_changed.take()?;

                callback();
                self.state.callbacks.appearance_changed.set(Some(callback));
                if changed {
                    // zed#63821: keeps the dark frame the Windows 10 top border needs.
                    configure_dwm_dark_mode(handle, new_appearance, self.needs_win10_top_border());
                }
            }
        }
        Some(0)
    }

    fn handle_input_language_changed(&self) -> Option<isize> {
        unsafe {
            PostMessageW(
                Some(self.platform_window_handle),
                WM_GPUI_KEYBOARD_LAYOUT_CHANGED,
                WPARAM(self.validation_number),
                LPARAM(0),
            )
            .log_err();
        }
        Some(0)
    }

    fn handle_window_visibility_changed(
        self: &Rc<Self>,
        handle: HWND,
        wparam: WPARAM,
    ) -> Option<isize> {
        self.report_visibility();
        if wparam.0 == 1 {
            self.draw_window(handle, false);
        }
        None
    }

    // The window procedure can run while GPUI is updating this window (e.g.
    // `ShowWindow` from an action handler), so deliver observers after that
    // update completes, as activation does. The state is read at delivery so
    // a burst of messages collapses to the final value.
    fn report_visibility(self: &Rc<Self>) {
        // Arke: hidden and minimized windows aren't ticked; tick again once shown, so whatever
        // changed meanwhile gets drawn.
        self.state.frames.wake();
        if self.state.last_visibility.get().is_none() {
            return;
        }
        let this = self.clone();
        self.executor
            .spawn(async move {
                let visibility = this.visibility();
                if this.state.last_visibility.get() == Some(visibility) {
                    return;
                }
                this.state.last_visibility.set(Some(visibility));
                if let Some(mut callback) = this.state.callbacks.visibility_change.take() {
                    callback(visibility);
                    this.state.callbacks.visibility_change.set(Some(callback));
                }
            })
            .detach();
    }

    fn handle_gpui_events(
        &self,
        handle: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != self.validation_number {
            return None;
        }
        match message {
            WM_GPUI_CURSOR_STYLE_CHANGED => self.handle_cursor_changed(lparam),
            WM_GPUI_FORCE_UPDATE_WINDOW => self.draw_window(handle, true),
            WM_GPUI_GPU_DEVICE_LOST => self.handle_device_lost(lparam),
            _ => unreachable!(),
        }
    }

    fn handle_device_lost(&self, lparam: LPARAM) -> Option<isize> {
        if lparam.0 == 0 {
            return None;
        }
        let devices = lparam.0 as *const DirectXDevices;
        let devices = unsafe { &*devices };
        if let Err(err) = self
            .state
            .renderer
            .borrow_mut()
            .handle_device_lost(&devices)
        {
            panic!("Device lost: {err}");
        }
        // Make sure the first `draw_window` after recovery (whether it comes
        // from the forced WM_GPUI_FORCE_UPDATE_WINDOW or a stray WM_PAINT in
        // between) is treated as a forced render so it both clears
        // `skip_draws` and bypasses the view cache.
        self.state.force_render_pending.set(true);
        Some(0)
    }

    fn handle_dm_pointer_hit_test(&self, wparam: WPARAM) -> Option<isize> {
        self.state.direct_manipulation.on_pointer_hit_test(wparam);
        // Arke: Direct Manipulation's touchpad gestures are only read when the window draws
        // (`draw_window`), and an idle window doesn't draw until something wakes it. Without
        // this, a two-finger scroll over a window that had been left alone (behind another
        // program, say) did nothing until a click woke it (#258).
        self.state.frames.wake();
        None
    }

    #[inline]
    fn draw_window(&self, handle: HWND, force_render: bool) -> Option<isize> {
        let Some(_guard) = self.state.draw_coordinator.try_begin_draw() else {
            log::debug!("deferring re-entrant draw of window {handle:?}");
            if force_render {
                self.state.force_render_pending.set(true);
            }
            // Validate the region so a nested message pump doesn't keep
            // re-dispatching WM_PAINT for the still-invalid region in a busy
            // loop until the in-progress draw unwinds. The vsync thread
            // re-invalidates every window on each vsync (see
            // `begin_vsync_thread`), so the deferred frame still gets drawn,
            // at most one vsync late. Arke: only busy windows are ticked, so
            // mark this one busy.
            self.state.frames.wake();
            unsafe { ValidateRect(Some(handle), None).ok().log_err() };
            return Some(0);
        };
        let mut request_frame = self.state.callbacks.request_frame.take()?;

        self.state.direct_manipulation.update();

        let events = self.state.direct_manipulation.drain_events();
        if !events.is_empty() {
            if let Some(mut func) = self.state.callbacks.input.take() {
                for event in events {
                    func(event);
                }
                self.state.callbacks.input.set(Some(func));
            }
        }

        let force_render = force_render || self.state.force_render_pending.take();
        if force_render {
            // Re-enable drawing after a device loss recovery. The forced render
            // will rebuild the scene with fresh atlas textures.
            self.state.renderer.borrow_mut().mark_drawable();
        }
        let (signal_at, signal_source) = self.state.frame_signal.take().map_or(
            (None, FrameRequestSource::NativeCallback),
            |(at, source)| (Some(at), source),
        );
        // Arke: the window goes idle unless GPUI presents or asks for another frame meanwhile.
        self.state.frames.begin_frame();
        request_frame(RequestFrameOptions {
            require_presentation: false,
            force_render,
            signal_at,
            signal_source,
        });
        // Arke: a touchpad gesture's updates are read in this function, so the window keeps
        // drawing while one runs or glides on (#258).
        if self.state.direct_manipulation.interacting() {
            self.state.frames.wake();
        }
        self.state.frames.end_frame();

        self.state.callbacks.request_frame.set(Some(request_frame));
        self.update_ime_enabled(handle);
        unsafe { ValidateRect(Some(handle), None).ok().log_err() };

        Some(0)
    }

    #[inline]
    fn parse_char_message(&self, wparam: WPARAM) -> Option<String> {
        let code_point = wparam.loword();

        // https://www.unicode.org/versions/Unicode16.0.0/core-spec/chapter-3/#G2630
        match code_point {
            0xD800..=0xDBFF => {
                // High surrogate, wait for low surrogate
                self.state.pending_surrogate.set(Some(code_point));
                None
            }
            0xDC00..=0xDFFF => {
                if let Some(high_surrogate) = self.state.pending_surrogate.take() {
                    // Low surrogate, combine with pending high surrogate
                    String::from_utf16(&[high_surrogate, code_point]).ok()
                } else {
                    // Invalid low surrogate without a preceding high surrogate
                    log::warn!(
                        "Received low surrogate without a preceding high surrogate: {code_point:x}"
                    );
                    None
                }
            }
            _ => {
                self.state.pending_surrogate.set(None);
                char::from_u32(code_point as u32)
                    .filter(|c| !c.is_control())
                    .map(|c| c.to_string())
            }
        }
    }

    /// Clear the hidden flag and restore the cursor immediately
    fn restore_cursor_after_hide(&self) {
        if !self.state.cursor_visible.swap(true, Ordering::Relaxed) {
            unsafe {
                SetCursor(self.state.current_cursor.get());
            }
        }
    }

    fn start_tracking_mouse(&self, handle: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
        if !self.state.hovered.get() {
            self.state.hovered.set(true);
            unsafe {
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: flags,
                    hwndTrack: handle,
                    dwHoverTime: HOVER_DEFAULT,
                })
                .log_err()
            };
            if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
                callback(true);
                self.state
                    .callbacks
                    .hovered_status_change
                    .set(Some(callback));
            }
        }
    }

    fn with_input_handler<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler) -> R,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let result = f(&mut input_handler);
        self.state.input_handler.set(Some(input_handler));
        Some(result)
    }

    fn with_input_handler_and_scale_factor<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler, f32) -> Option<R>,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let scale_factor = self.state.scale_factor.get();

        let result = f(&mut input_handler, scale_factor);
        self.state.input_handler.set(Some(input_handler));
        result
    }
}

/// Arke: whether the pointer is on the window `handle` now, title bar included, with no other
/// window over it there.
fn is_under_pointer(handle: HWND) -> bool {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == handle }
}

/// Arke: where the caret of the focused text is, for the input method (logical pixels, client
/// area): the selection a composition replaces, from its start, or, when the text can't say (not
/// laid out yet), the text field itself. Upstream told the input method nothing then, and its
/// candidate window went to a corner of the screen, or with some input methods didn't show (#2140).
fn ime_caret_bounds(input_handler: &mut PlatformInputHandler) -> Option<Bounds<Pixels>> {
    input_handler
        .selected_text_range(false)
        .and_then(|selection| input_handler.bounds_for_range(selection.range))
        .or_else(|| input_handler.element_bounds())
}

/// The point the composition and candidate windows are placed at for `caret` (logical pixels,
/// client area): its left edge, half way down, in physical pixels of the client area.
pub(crate) fn ime_caret_point(caret: Bounds<Pixels>, scale_factor: f32) -> POINT {
    POINT {
        x: (caret.origin.x.as_f32() * scale_factor) as i32,
        y: (caret.origin.y.as_f32() * scale_factor) as i32
            + ((caret.size.height.as_f32() * scale_factor) as i32 / 2),
    }
}

/// Arke: `bounds` (logical pixels) in physical pixels.
fn ime_physical_rect(bounds: Bounds<Pixels>, scale_factor: f32) -> RECT {
    RECT {
        left: (bounds.left().as_f32() * scale_factor) as i32,
        top: (bounds.top().as_f32() * scale_factor) as i32,
        right: (bounds.right().as_f32() * scale_factor) as i32,
        bottom: (bounds.bottom().as_f32() * scale_factor) as i32,
    }
}

/// Arke: `rect` in the client area of `handle` on the screen.
fn client_rect_to_screen(handle: HWND, rect: RECT) -> Option<RECT> {
    let mut top_left = POINT {
        x: rect.left,
        y: rect.top,
    };
    let mut bottom_right = POINT {
        x: rect.right,
        y: rect.bottom,
    };
    unsafe {
        if !ClientToScreen(handle, &mut top_left).as_bool()
            || !ClientToScreen(handle, &mut bottom_right).as_bool()
        {
            return None;
        }
    }
    Some(RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    })
}

/// The composition window at `caret` (`ime_caret_point`), set when a composition starts and
/// answered when an input method asks.
fn ime_composition_form(caret: POINT) -> COMPOSITIONFORM {
    COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: caret,
        ..Default::default()
    }
}

/// Candidate window `index` at `caret` (`ime_caret_point`), set when a composition starts and
/// answered when an input method asks.
fn ime_candidate_form(index: u32, caret: POINT) -> CANDIDATEFORM {
    CANDIDATEFORM {
        dwIndex: index,
        dwStyle: CFS_CANDIDATEPOS,
        ptCurrentPos: caret,
        ..Default::default()
    }
}

struct ImeContext {
    hwnd: HWND,
    himc: HIMC,
}

impl ImeContext {
    fn get(hwnd: HWND) -> Option<Self> {
        let himc = unsafe { ImmGetContext(hwnd) };
        if himc.is_invalid() {
            return None;
        }
        Some(Self { hwnd, himc })
    }
}

impl std::ops::Deref for ImeContext {
    type Target = HIMC;
    fn deref(&self) -> &HIMC {
        &self.himc
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        unsafe {
            ImmReleaseContext(self.hwnd, self.himc).ok().log_err();
        }
    }
}

fn handle_key_event<F>(
    wparam: WPARAM,
    lparam: LPARAM,
    state: &WindowsWindowState,
    f: F,
) -> Option<PlatformInput>
where
    F: FnOnce(Keystroke, bool) -> PlatformInput,
{
    let virtual_key = VIRTUAL_KEY(wparam.loword());
    let modifiers = current_modifiers();

    match virtual_key {
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN => {
            if state
                .last_reported_modifiers
                .get()
                .is_some_and(|prev_modifiers| prev_modifiers == modifiers)
            {
                return None;
            }
            state.last_reported_modifiers.set(Some(modifiers));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock: current_capslock(),
            }))
        }
        VK_PACKET => None,
        VK_CAPITAL => {
            let capslock = current_capslock();
            if state
                .last_reported_capslock
                .get()
                .is_some_and(|prev_capslock| prev_capslock == capslock)
            {
                return None;
            }
            state.last_reported_capslock.set(Some(capslock));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock,
            }))
        }
        vkey => {
            let keystroke = parse_normal_key(vkey, lparam, modifiers)?;
            Some(f(keystroke.0, keystroke.1))
        }
    }
}

/// The key press `WM_PASTE` stands for. It carries its own modifiers: the key state of the
/// thread isn't Ctrl-down when a program only sent the message.
fn paste_keystroke() -> Keystroke {
    Keystroke {
        modifiers: Modifiers::control(),
        key: "v".to_string(),
        key_char: None,
    }
}

fn parse_immutable(vkey: VIRTUAL_KEY) -> Option<String> {
    Some(
        match vkey {
            VK_SPACE => "space",
            VK_BACK => "backspace",
            VK_RETURN => "enter",
            VK_TAB => "tab",
            VK_UP => "up",
            VK_DOWN => "down",
            VK_RIGHT => "right",
            VK_LEFT => "left",
            VK_HOME => "home",
            VK_END => "end",
            VK_PRIOR => "pageup",
            VK_NEXT => "pagedown",
            VK_BROWSER_BACK => "back",
            VK_BROWSER_FORWARD => "forward",
            VK_ESCAPE => "escape",
            VK_INSERT => "insert",
            VK_DELETE => "delete",
            VK_APPS => "menu",
            VK_F1 => "f1",
            VK_F2 => "f2",
            VK_F3 => "f3",
            VK_F4 => "f4",
            VK_F5 => "f5",
            VK_F6 => "f6",
            VK_F7 => "f7",
            VK_F8 => "f8",
            VK_F9 => "f9",
            VK_F10 => "f10",
            VK_F11 => "f11",
            VK_F12 => "f12",
            VK_F13 => "f13",
            VK_F14 => "f14",
            VK_F15 => "f15",
            VK_F16 => "f16",
            VK_F17 => "f17",
            VK_F18 => "f18",
            VK_F19 => "f19",
            VK_F20 => "f20",
            VK_F21 => "f21",
            VK_F22 => "f22",
            VK_F23 => "f23",
            VK_F24 => "f24",
            _ => return None,
        }
        .to_string(),
    )
}

fn parse_normal_key(
    vkey: VIRTUAL_KEY,
    lparam: LPARAM,
    mut modifiers: Modifiers,
) -> Option<(Keystroke, bool)> {
    let (key_char, prefer_character_input) = process_key(vkey, lparam.hiword());

    let key = parse_immutable(vkey).or_else(|| {
        let scan_code = lparam.hiword() & 0xFF;
        get_keystroke_key(vkey, scan_code as u32, &mut modifiers)
    })?;

    Some((
        Keystroke {
            modifiers,
            key,
            key_char,
        },
        prefer_character_input,
    ))
}

fn process_key(vkey: VIRTUAL_KEY, scan_code: u16) -> (Option<String>, bool) {
    let mut keyboard_state = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut keyboard_state).is_err() {
            return (None, false);
        }
    }

    let mut buffer_c = [0u16; 8];
    let result_c = unsafe {
        ToUnicode(
            vkey.0 as u32,
            scan_code as u32,
            Some(&keyboard_state),
            &mut buffer_c,
            0x4,
        )
    };

    if result_c == 0 {
        return (None, false);
    }

    let c = &buffer_c[..result_c.unsigned_abs() as usize];
    let key_char = String::from_utf16(c)
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().next().unwrap().is_control());

    if result_c < 0 {
        return (key_char, true);
    }

    if key_char.is_none() {
        return (None, false);
    }

    // Workaround for some bug that makes the compiler think keyboard_state is still zeroed out
    let keyboard_state = std::hint::black_box(keyboard_state);
    let ctrl_down = (keyboard_state[VK_CONTROL.0 as usize] & 0x80) != 0;
    let alt_down = (keyboard_state[VK_MENU.0 as usize] & 0x80) != 0;
    let win_down = (keyboard_state[VK_LWIN.0 as usize] & 0x80) != 0
        || (keyboard_state[VK_RWIN.0 as usize] & 0x80) != 0;

    let has_modifiers = ctrl_down || alt_down || win_down;
    if !has_modifiers {
        return (key_char, false);
    }

    let mut state_no_modifiers = keyboard_state;
    state_no_modifiers[VK_CONTROL.0 as usize] = 0;
    state_no_modifiers[VK_LCONTROL.0 as usize] = 0;
    state_no_modifiers[VK_RCONTROL.0 as usize] = 0;
    state_no_modifiers[VK_MENU.0 as usize] = 0;
    state_no_modifiers[VK_LMENU.0 as usize] = 0;
    state_no_modifiers[VK_RMENU.0 as usize] = 0;
    state_no_modifiers[VK_LWIN.0 as usize] = 0;
    state_no_modifiers[VK_RWIN.0 as usize] = 0;

    let mut buffer_c_no_modifiers = [0u16; 8];
    let result_c_no_modifiers = unsafe {
        ToUnicode(
            vkey.0 as u32,
            scan_code as u32,
            Some(&state_no_modifiers),
            &mut buffer_c_no_modifiers,
            0x4,
        )
    };

    let c_no_modifiers = &buffer_c_no_modifiers[..result_c_no_modifiers.unsigned_abs() as usize];
    (
        key_char,
        result_c != result_c_no_modifiers || c != c_no_modifiers,
    )
}

/// Arke: whether an input method's `text` changes a field whose composition is `marked`. With
/// nothing being composed, empty text (a composition given up that this field never had) would
/// replace what is selected.
fn changes_field(text: &str, marked: Option<Range<usize>>) -> bool {
    !text.is_empty() || marked.is_some()
}

/// Arke: gives up what the input method is composing in `handle`, if anything: the text belongs
/// to the field that had the keyboard before. Left alone, the input method would still take the
/// new field's keys, and put the text there.
fn cancel_composition(handle: HWND) {
    // The input context is the thread's: another window's composition stays.
    if unsafe { GetFocus() } != handle {
        return;
    }
    let Some(ctx) = ImeContext::get(handle) else {
        return;
    };
    if unsafe { ImmGetCompositionStringW(*ctx, GCS_COMPSTR, None, 0) } > 0 {
        unsafe { ImmNotifyIME(*ctx, NI_COMPOSITIONSTR, CPS_CANCEL, 0) }
            .ok()
            .log_err();
    }
}

fn parse_ime_composition_string(ctx: HIMC, comp_type: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
    unsafe {
        let string_len = ImmGetCompositionStringW(ctx, comp_type, None, 0);
        if string_len >= 0 {
            let mut buffer = vec![0u8; string_len as usize + 2];
            ImmGetCompositionStringW(
                ctx,
                comp_type,
                Some(buffer.as_mut_ptr() as _),
                string_len as _,
            );
            let wstring = std::slice::from_raw_parts::<u16>(
                buffer.as_mut_ptr().cast::<u16>(),
                string_len as usize / 2,
            );
            Some(wstring.to_vec())
        } else {
            None
        }
    }
}

#[inline]
fn retrieve_composition_cursor_position(ctx: HIMC) -> usize {
    unsafe { ImmGetCompositionStringW(ctx, GCS_CURSORPOS, None, 0) as usize }
}

fn should_use_ime_cursor_position(ctx: HIMC, cursor_pos: usize) -> bool {
    let attrs_size = unsafe { ImmGetCompositionStringW(ctx, GCS_COMPATTR, None, 0) } as usize;
    if attrs_size == 0 {
        return false;
    }

    let mut attrs = vec![0u8; attrs_size];
    let result = unsafe {
        ImmGetCompositionStringW(
            ctx,
            GCS_COMPATTR,
            Some(attrs.as_mut_ptr() as *mut _),
            attrs_size as u32,
        )
    };
    if result <= 0 {
        return false;
    }

    // Keep the cursor adjacent to the inserted text by only using the suggested position
    // if it's adjacent to unconverted text.
    let at_cursor_is_input = cursor_pos < attrs.len() && attrs[cursor_pos] == (ATTR_INPUT as u8);
    let before_cursor_is_input = cursor_pos > 0
        && (cursor_pos - 1) < attrs.len()
        && attrs[cursor_pos - 1] == (ATTR_INPUT as u8);

    at_cursor_is_input || before_cursor_is_input
}

#[inline]
fn is_virtual_key_pressed(vkey: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vkey.0 as i32) < 0 }
}

#[inline]
pub(crate) fn current_modifiers() -> Modifiers {
    Modifiers {
        control: is_virtual_key_pressed(VK_CONTROL),
        alt: is_virtual_key_pressed(VK_MENU),
        shift: is_virtual_key_pressed(VK_SHIFT),
        platform: is_virtual_key_pressed(VK_LWIN) || is_virtual_key_pressed(VK_RWIN),
        function: false,
    }
}

#[inline]
pub(crate) fn current_capslock() -> Capslock {
    let on = unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 1 } > 0;
    Capslock { on }
}

// there is some additional non-visible space when talking about window
// borders on Windows:
// - SM_CXSIZEFRAME: The resize handle.
// - SM_CXPADDEDBORDER: Additional border space that isn't part of the resize handle.
fn get_frame_thicknessx(dpi: u32) -> i32 {
    let resize_frame_thickness = unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) };
    let padding_thickness = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    resize_frame_thickness + padding_thickness
}

/// Arke (#1868): the resize border's width at 96 DPI when the system metrics give less: the
/// width Windows 10 and 11 give it by default (a 4 px sizing frame and a 4 px padded border).
const DEFAULT_RESIZE_BAND: i32 = 8;

/// Arke (#1868): the width of the band along the window's edges that resizes it, in physical
/// pixels at `dpi`, from the system's sizing frame and padded border at that DPI. Never less than
/// the default width scaled to `dpi`, so a metric that comes back empty can't leave a border too
/// thin to grab; a `dpi` of 0 (no window) counts as 96.
pub(crate) fn resize_band_width(size_frame: i32, padded_border: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 {
        96
    } else {
        dpi.min(i32::MAX as u32) as i32
    };
    let floor = (DEFAULT_RESIZE_BAND * dpi + 48) / 96;
    (size_frame.max(0) + padded_border.max(0)).max(floor)
}

/// Arke (#1868): the window's DPI and the system's sizing frame and padded border at that DPI,
/// which the resize band is made from.
#[derive(Clone, Copy, Debug)]
struct ResizeMetrics {
    dpi: u32,
    size_frame: i32,
    padded_border: i32,
}

impl ResizeMetrics {
    fn of(handle: HWND) -> Self {
        let dpi = unsafe { GetDpiForWindow(handle) };
        let (size_frame, padded_border) = unsafe {
            (
                GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi),
                GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi),
            )
        };
        Self {
            dpi,
            size_frame,
            padded_border,
        }
    }

    /// [`resize_band_width`] for these metrics.
    fn band(self) -> i32 {
        resize_band_width(self.size_frame, self.padded_border, self.dpi)
    }
}

/// Arke (#1868): the `lParam` of a hit test at screen point (`x`, `y`): the coordinates as signed
/// 16-bit words, x low and y high (`MAKELPARAM`).
fn screen_lparam(x: i32, y: i32) -> LPARAM {
    let low = u32::from(x as i16 as u16);
    let high = u32::from(y as i16 as u16);
    LPARAM(((high << 16) | low) as i32 as isize)
}

/// Arke (#1868): a hit-test answer for the log, or `none` when there was none to ask.
fn answer_text(answer: Option<isize>) -> String {
    answer.map_or_else(|| "none".to_owned(), |answer| answer.to_string())
}

/// Arke (#1868): the window's rectangle on screen, frame included.
fn window_rect(handle: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(handle, &mut rect) }.log_err()?;
    Some(rect)
}

/// Arke (#1868): how far the client area lies inside the window's rectangle on each side, in
/// physical pixels: the frame the system keeps there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameInsets {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

/// Arke (#1868): which resize border, if any, the point `at` is on, for every edge and corner of a
/// window without the system title bar. `at` is relative to the window rectangle's top left,
/// `size` is that rectangle's width and height, `frame` the system's frame on each side and
/// `band` the width from [`resize_band_width`].
///
/// A side whose frame is at least half the band is resized by that frame, which is where the
/// system answers the resize borders on Windows 10 and 11 (left, right and below). A side with
/// less (the top, which the title bar was taken from, or any side where the client area reaches
/// the window's edge, as it may on Windows 10 1809) is resized by a band that wide reaching into
/// the window from its edge. A corner takes the ends of its two edges, as far as twice the
/// band along each, so it is easy to hit.
pub(crate) fn resize_border_at(
    at: POINT,
    size: (i32, i32),
    frame: FrameInsets,
    band: i32,
) -> Option<u32> {
    let (width, height) = size;
    if at.x < 0 || at.y < 0 || at.x >= width || at.y >= height {
        return None;
    }
    let reach = |inset: i32| {
        if frame_resizes_side(inset, band) {
            inset
        } else {
            band
        }
    };
    let (left, top, right, bottom) = (
        reach(frame.left),
        reach(frame.top),
        reach(frame.right),
        reach(frame.bottom),
    );
    let on_left = at.x < left;
    let on_right = at.x >= width - right;
    let on_top = at.y < top;
    let on_bottom = at.y >= height - bottom;
    let corner = band * 2;
    let near_left = at.x < left.max(corner);
    let near_right = at.x >= width - right.max(corner);
    let near_top = at.y < top.max(corner);
    let near_bottom = at.y >= height - bottom.max(corner);
    let hit = if (on_top && near_left) || (on_left && near_top) {
        HTTOPLEFT
    } else if (on_top && near_right) || (on_right && near_top) {
        HTTOPRIGHT
    } else if (on_bottom && near_left) || (on_left && near_bottom) {
        HTBOTTOMLEFT
    } else if (on_bottom && near_right) || (on_right && near_bottom) {
        HTBOTTOMRIGHT
    } else if on_top {
        HTTOP
    } else if on_bottom {
        HTBOTTOM
    } else if on_left {
        HTLEFT
    } else if on_right {
        HTRIGHT
    } else {
        return None;
    };
    Some(hit)
}

/// Arke (#1868): whether a side whose frame is `inset` wide is resized by that frame (outside the
/// client area), rather than by a band `band` wide inside the window's edge: a frame at least half
/// the band.
pub(crate) const fn frame_resizes_side(inset: i32, band: i32) -> bool {
    inset * 2 >= band
}

/// Arke (#1868): the answer for a point on the frame outside the client area, from the window's
/// own (`own`, [`resize_border_at`]) and the system's (`system`, `DefWindowProc`). The system's
/// where it has a resize border, so its corners stay as they are; the window's own at the top,
/// whose frame the system no longer has, and where the system has no resize border (it answered
/// `HTBORDER` on Windows 10 1809). Where the window has no resize border of its own, the system's.
pub(crate) fn frame_answer(own: Option<u32>, system: isize) -> isize {
    match own {
        Some(hit @ (HTTOP | HTTOPLEFT | HTTOPRIGHT)) => hit as isize,
        Some(hit) if !is_resize_border(system as u32) => hit as isize,
        _ => system,
    }
}

/// Arke: whether hit-test code `hit` is one of the resize borders, where the system shows the
/// resize cursor and a left press starts its resize loop.
pub(crate) const fn is_resize_border(hit: u32) -> bool {
    matches!(
        hit,
        HTLEFT
            | HTRIGHT
            | HTTOP
            | HTTOPLEFT
            | HTTOPRIGHT
            | HTBOTTOM
            | HTBOTTOMLEFT
            | HTBOTTOMRIGHT
    )
}

/// Arke (#658): whether `at`, in client coordinates, is in the client area `client` (from
/// `GetClientRect`; right and bottom exclusive). Outside it is the window's frame, which the
/// system hit-tests (see `handle_hit_test_msg`).
pub(crate) const fn in_client_area(at: POINT, client: &RECT) -> bool {
    client.left <= at.x && at.x < client.right && client.top <= at.y && at.y < client.bottom
}

/// What `WM_MOUSEACTIVATE` answers for a press on an inactive window, from the hit-test code and
/// the mouse message (the low and high words of its `lParam`).
///
/// A left press in the client area doesn't activate the window yet, as in File Explorer: a file
/// can be dragged from a window behind another program onto that program, and the window stays
/// behind instead of coming to the front and covering it. The window is activated when the
/// button is released over it. Every other press (title bar, caption buttons, borders, right
/// and middle button) activates at once.
pub(crate) fn mouse_activate_answer(hit_test: u32, mouse_message: u32) -> u32 {
    if hit_test == HTCLIENT && mouse_message == WM_LBUTTONDOWN {
        MA_NOACTIVATE
    } else {
        MA_ACTIVATE
    }
}

/// Arke: whether a visible window of this thread other than `popup` (the window the popup belongs
/// to, the menu a submenu was opened from) is under screen point `at`. Windows passes a press a
/// popup lets through (`HTTRANSPARENT`) only to those.
fn thread_window_under(popup: HWND, at: POINT) -> bool {
    struct Search {
        popup: HWND,
        at: POINT,
        found: bool,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: `data` is the `Search` passed below, alive while EnumThreadWindows runs.
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut rect = RECT::default();
        if hwnd != search.popup
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
            && unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
            && rect.left <= search.at.x
            && search.at.x < rect.right
            && rect.top <= search.at.y
            && search.at.y < rect.bottom
        {
            search.found = true;
            return FALSE;
        }
        TRUE
    }
    let mut search = Search {
        popup,
        at,
        found: false,
    };
    // Ignored: it reports an error when `visit` stops it early, which is a find.
    let _ = unsafe {
        EnumThreadWindows(
            windows::Win32::System::Threading::GetCurrentThreadId(),
            Some(visit),
            LPARAM((&raw mut search) as isize),
        )
    };
    search.found
}

/// Arke: a touch event for GPUI's recognizer (see `handle_pointer_msg`).
fn touch_event(id: TouchId, phase: TouchPhase, position: Point<Pixels>) -> PlatformInput {
    PlatformInput::Touch(TouchEvent {
        id,
        phase,
        position,
        predicted_position: None,
        force: None,
    })
}

/// Arke (#1754): one line per left press on the title bar, so a problem report shows what each
/// was: the message the system sent (a double click or not), what Arke made of it, GPUI's own
/// click count, and what became of it. Presses on the title bar are rare: nothing to throttle.
fn log_caption_press(message: u32, press: CaptionPress, click_count: usize, outcome: &str) {
    log::info!(
        "title bar press: {} ({press:?}), click count {click_count}: {outcome}",
        crate::ui_activity::message_name(message).unwrap_or("?"),
    );
}

/// Arke: the release of a press of `button` whose real release this window never got: far
/// outside the window, so nothing takes it as a click or a drop, and with `click_count` 0 so the
/// app can tell it from a real one. One for every such press (another window took the capture,
/// or the system's move loop kept the release).
fn lost_release(button: MouseButton) -> PlatformInput {
    PlatformInput::MouseUp(MouseUpEvent {
        button,
        position: point(px(-100_000.), px(-100_000.)),
        modifiers: current_modifiers(),
        click_count: 0,
    })
}

/// Arke (#1754): what to tell the app once `DefWindowProc` has handled a press of `button` on the
/// frame: if the button is up already (`still_down` false), the system kept its release, and the
/// press ends with [`lost_release`]. Still down, its release comes as a message of its own.
fn taken_release(button: MouseButton, still_down: bool) -> Option<PlatformInput> {
    (!still_down).then(|| lost_release(button))
}

/// Arke: the virtual key whose state says whether `button` is down, as of the messages this
/// thread has taken so far (`GetKeyState`).
const fn button_vk(button: MouseButton) -> VIRTUAL_KEY {
    match button {
        MouseButton::Left => VK_LBUTTON,
        MouseButton::Right => VK_RBUTTON,
        MouseButton::Middle => VK_MBUTTON,
        MouseButton::Navigate(NavigationDirection::Back) => VK_XBUTTON1,
        MouseButton::Navigate(NavigationDirection::Forward) => VK_XBUTTON2,
    }
}

/// One bit per mouse button, for the window state's `pressed_buttons`.
const fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        MouseButton::Navigate(NavigationDirection::Back) => 8,
        MouseButton::Navigate(NavigationDirection::Forward) => 16,
    }
}

fn notify_frame_changed(handle: HWND) {
    unsafe {
        SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED
                | SWP_NOACTIVATE
                | SWP_NOCOPYBITS
                | SWP_NOMOVE
                | SWP_NOOWNERZORDER
                | SWP_NOREPOSITION
                | SWP_NOSENDCHANGING
                | SWP_NOSIZE
                | SWP_NOZORDER,
        )
        .log_err();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FrameInsets, button_vk, changes_field, frame_answer, frame_resizes_side, ime_caret_point,
        ime_physical_rect, in_client_area, is_resize_border, lost_release, mouse_activate_answer,
        paste_keystroke, resize_band_width, resize_border_at, screen_lparam, taken_release,
    };
    use crate::HiLoWord;
    use gpui::{MouseButton, NavigationDirection, PlatformInput};
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// #1754: a press on the title bar whose release the system's move loop kept ends with a
    /// release the app can tell from a real one (no click, outside the window), so the second
    /// press of a double click isn't taken for a press whose release went elsewhere. One whose
    /// button is still down (the double click itself, which maximizes at once) waits for its
    /// own release.
    #[test]
    fn a_release_the_system_kept_is_told_as_a_lost_one() {
        let Some(PlatformInput::MouseUp(up)) = taken_release(MouseButton::Left, false) else {
            panic!("the release the move loop kept must be told");
        };
        assert_eq!(up.button, MouseButton::Left);
        assert_eq!(up.click_count, 0, "not a click");
        assert!(
            up.position.x.as_f32() < -10_000. && up.position.y.as_f32() < -10_000.,
            "outside the window, so nothing takes it as a click or a drop"
        );
        assert!(taken_release(MouseButton::Left, true).is_none());
        assert!(taken_release(MouseButton::Right, true).is_none());
        // The same release as for a press another window took.
        let Some(PlatformInput::MouseUp(taken)) = taken_release(MouseButton::Middle, false) else {
            panic!("a release");
        };
        let PlatformInput::MouseUp(lost) = lost_release(MouseButton::Middle) else {
            panic!("a release");
        };
        assert_eq!(
            (taken.button, taken.position, taken.click_count),
            (lost.button, lost.position, lost.click_count)
        );
    }

    #[test]
    fn each_button_is_read_from_its_own_key() {
        assert_eq!(button_vk(MouseButton::Left), VK_LBUTTON);
        assert_eq!(button_vk(MouseButton::Right), VK_RBUTTON);
        assert_eq!(button_vk(MouseButton::Middle), VK_MBUTTON);
        assert_ne!(
            button_vk(MouseButton::Navigate(NavigationDirection::Back)),
            button_vk(MouseButton::Navigate(NavigationDirection::Forward))
        );
    }

    /// #1868: Windows 10 1809 (LTSC 2019) at 150%, as reported: a 12 px frame left, right and
    /// below (the client area starts at the window's top), a 12 px band, and the system answering
    /// `HTBORDER` (18) on the frame. Every side and corner is a resize border.
    #[test]
    fn windows_10_1809_at_150_percent_resizes_by_every_edge() {
        let band = resize_band_width(6, 6, 144);
        assert_eq!(band, 12);
        let frame = FrameInsets {
            left: 12,
            top: 0,
            right: 12,
            bottom: 12,
        };
        // A 1707x1027 window at scale 1.5 and its frame.
        let size = (2560 + 24, 1540 + 12);
        let hit = |x, y| resize_border_at(at(x, y), size, frame, band);
        let on_frame = |x, y| frame_answer(hit(x, y), HTBORDER as isize);
        // Left, right and below: the frame outside the client area.
        assert_eq!(on_frame(0, 700), HTLEFT as isize);
        assert_eq!(on_frame(11, 700), HTLEFT as isize);
        assert_eq!(on_frame(2583, 700), HTRIGHT as isize);
        assert_eq!(on_frame(2572, 700), HTRIGHT as isize);
        assert_eq!(on_frame(1200, 1540), HTBOTTOM as isize);
        assert_eq!(on_frame(1200, 1551), HTBOTTOM as isize);
        assert_eq!(on_frame(0, 1551), HTBOTTOMLEFT as isize);
        assert_eq!(on_frame(2583, 1551), HTBOTTOMRIGHT as isize);
        // The top: a band inside the client area, corners included.
        assert_eq!(hit(1200, 0), Some(HTTOP));
        assert_eq!(hit(1200, 11), Some(HTTOP));
        assert_eq!(hit(1200, 12), None);
        assert_eq!(hit(5, 5), Some(HTTOPLEFT));
        assert_eq!(hit(2580, 5), Some(HTTOPRIGHT));
        // The client area away from the edges is the app's.
        assert_eq!(hit(1200, 700), None);
        assert_eq!(hit(12, 700), None);
    }

    /// #1868: a side is resized by its frame when the frame is at least half the band, and from
    /// inside its edge when it is thinner.
    #[test]
    fn a_side_is_resized_by_a_frame_half_the_band_or_wider() {
        assert!(frame_resizes_side(12, 12));
        assert!(frame_resizes_side(6, 12));
        assert!(!frame_resizes_side(5, 12));
        assert!(!frame_resizes_side(0, 12));
        assert!(!frame_resizes_side(0, 8));
        assert!(frame_resizes_side(4, 8));
    }

    /// #1868: on the frame the system's resize borders are kept, the window's own replaces an
    /// answer that isn't one (`HTBORDER` on 1809), and the top is always the window's.
    #[test]
    fn the_frame_keeps_the_systems_resize_borders_and_replaces_the_rest() {
        let border = HTBORDER as isize;
        assert_eq!(frame_answer(Some(HTBOTTOM), border), HTBOTTOM as isize);
        assert_eq!(frame_answer(Some(HTLEFT), border), HTLEFT as isize);
        assert_eq!(
            frame_answer(Some(HTBOTTOMRIGHT), border),
            HTBOTTOMRIGHT as isize
        );
        // The system's own resize borders stay, its corners included.
        assert_eq!(
            frame_answer(Some(HTBOTTOM), HTBOTTOMRIGHT as isize),
            HTBOTTOMRIGHT as isize
        );
        assert_eq!(frame_answer(Some(HTLEFT), HTLEFT as isize), HTLEFT as isize);
        // The top is the window's, whatever the system says.
        assert_eq!(
            frame_answer(Some(HTTOPLEFT), HTLEFT as isize),
            HTTOPLEFT as isize
        );
        assert_eq!(frame_answer(Some(HTTOP), border), HTTOP as isize);
        // Where the window has no border of its own, the system answers.
        assert_eq!(frame_answer(None, HTNOWHERE as isize), HTNOWHERE as isize);
        assert_eq!(frame_answer(None, border), border);
    }

    /// #1868: the points the system is asked about for the log carry their coordinates the way a
    /// hit test's `lParam` does, negative ones (a monitor left of the main one) included.
    #[test]
    fn a_screen_point_makes_a_hit_test_lparam() {
        for (x, y) in [
            (0, 0),
            (1200, 1551),
            (-5, 700),
            (-2560, -40),
            (32767, -32768),
        ] {
            let lparam = screen_lparam(x, y);
            assert_eq!(i32::from(lparam.signed_loword()), x);
            assert_eq!(i32::from(lparam.signed_hiword()), y);
        }
    }

    /// #1868: the band is the system's sizing frame plus its padded border, and never thinner
    /// than the default width at that DPI, whatever the metrics say.
    #[test]
    fn the_resize_band_has_a_sane_width() {
        assert_eq!(resize_band_width(4, 4, 96), 8);
        assert_eq!(resize_band_width(6, 6, 144), 12);
        assert_eq!(resize_band_width(8, 8, 192), 16);
        // Wider metrics are kept.
        assert_eq!(resize_band_width(10, 4, 96), 14);
        // Empty or failed metrics fall back to the default at that DPI.
        assert_eq!(resize_band_width(0, 0, 96), 8);
        assert_eq!(resize_band_width(0, 0, 144), 12);
        assert_eq!(resize_band_width(4, 0, 120), 10);
        assert_eq!(resize_band_width(-1, -1, 96), 8);
        // No DPI counts as 96.
        assert_eq!(resize_band_width(0, 0, 0), 8);
    }

    const WINDOW: (i32, i32) = (816, 608);
    const BAND: i32 = 8;

    fn at(x: i32, y: i32) -> POINT {
        POINT { x, y }
    }

    /// #1868: Windows 10 and 11 keep an 8 px frame left, right and below and none on top. The
    /// borders are that frame and an 8 px band at the top; the client area is left alone.
    #[test]
    fn the_resize_borders_follow_the_systems_frame() {
        let frame = FrameInsets {
            left: 8,
            top: 0,
            right: 8,
            bottom: 8,
        };
        let hit = |x, y| resize_border_at(at(x, y), WINDOW, frame, BAND);
        assert_eq!(hit(0, 300), Some(HTLEFT));
        assert_eq!(hit(7, 300), Some(HTLEFT));
        assert_eq!(hit(8, 300), None);
        assert_eq!(hit(807, 300), None);
        assert_eq!(hit(808, 300), Some(HTRIGHT));
        assert_eq!(hit(815, 300), Some(HTRIGHT));
        assert_eq!(hit(400, 599), None);
        assert_eq!(hit(400, 600), Some(HTBOTTOM));
        assert_eq!(hit(400, 0), Some(HTTOP));
        assert_eq!(hit(400, 7), Some(HTTOP));
        assert_eq!(hit(400, 8), None);
        assert_eq!(hit(400, 300), None);
        // Outside the window.
        assert_eq!(hit(-1, 300), None);
        assert_eq!(hit(816, 300), None);
        assert_eq!(hit(400, 608), None);
    }

    /// #1868: a client area reaching the window's edges leaves no frame to resize by. Each edge
    /// then gets the band inside it, as the top always has.
    #[test]
    fn a_window_without_a_frame_is_resized_from_inside_its_edges() {
        let frame = FrameInsets {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let hit = |x, y| resize_border_at(at(x, y), WINDOW, frame, BAND);
        assert_eq!(hit(0, 300), Some(HTLEFT));
        assert_eq!(hit(7, 300), Some(HTLEFT));
        assert_eq!(hit(8, 300), None);
        assert_eq!(hit(808, 300), Some(HTRIGHT));
        assert_eq!(hit(807, 300), None);
        assert_eq!(hit(400, 600), Some(HTBOTTOM));
        assert_eq!(hit(400, 599), None);
        assert_eq!(hit(400, 3), Some(HTTOP));
        // A frame thinner than half the band counts as none.
        let thin = FrameInsets {
            left: 1,
            top: 0,
            right: 3,
            bottom: 2,
        };
        let hit = |x, y| resize_border_at(at(x, y), WINDOW, thin, BAND);
        assert_eq!(hit(6, 300), Some(HTLEFT));
        assert_eq!(hit(809, 300), Some(HTRIGHT));
        assert_eq!(hit(401, 601), Some(HTBOTTOM));
    }

    /// #1868: each corner takes its two edges' ends, up to twice the band along each, with or
    /// without a frame.
    #[test]
    fn the_corners_take_the_ends_of_their_edges() {
        for frame in [
            FrameInsets {
                left: 8,
                top: 0,
                right: 8,
                bottom: 8,
            },
            FrameInsets {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        ] {
            let hit = |x, y| resize_border_at(at(x, y), WINDOW, frame, BAND);
            assert_eq!(hit(0, 0), Some(HTTOPLEFT), "{frame:?}");
            assert_eq!(hit(15, 2), Some(HTTOPLEFT), "{frame:?}");
            assert_eq!(hit(2, 15), Some(HTTOPLEFT), "{frame:?}");
            assert_eq!(hit(16, 2), Some(HTTOP), "{frame:?}");
            assert_eq!(hit(2, 16), Some(HTLEFT), "{frame:?}");
            assert_eq!(hit(815, 0), Some(HTTOPRIGHT), "{frame:?}");
            assert_eq!(hit(800, 2), Some(HTTOPRIGHT), "{frame:?}");
            assert_eq!(hit(813, 15), Some(HTTOPRIGHT), "{frame:?}");
            assert_eq!(hit(0, 607), Some(HTBOTTOMLEFT), "{frame:?}");
            assert_eq!(hit(15, 605), Some(HTBOTTOMLEFT), "{frame:?}");
            assert_eq!(hit(2, 592), Some(HTBOTTOMLEFT), "{frame:?}");
            assert_eq!(hit(815, 607), Some(HTBOTTOMRIGHT), "{frame:?}");
            assert_eq!(hit(800, 605), Some(HTBOTTOMRIGHT), "{frame:?}");
            assert_eq!(hit(813, 592), Some(HTBOTTOMRIGHT), "{frame:?}");
            assert_eq!(hit(813, 591), Some(HTRIGHT), "{frame:?}");
            assert_eq!(hit(799, 605), Some(HTBOTTOM), "{frame:?}");
        }
    }

    /// `WM_PASTE` is the key press Ctrl+V: that is what Arke's paste bindings match.
    #[test]
    fn wm_paste_is_ctrl_v() {
        let keystroke = paste_keystroke();
        assert_eq!(keystroke.key, "v");
        assert!(keystroke.modifiers.control);
        assert!(!keystroke.modifiers.shift && !keystroke.modifiers.alt);
    }

    /// #658: the frame left, right and below a window without the system title bar (outside the
    /// client area) is left to the system, which answers the resize borders there; the app's
    /// window controls are only asked about the client area.
    #[test]
    fn the_frame_around_the_client_area_is_the_systems() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let at = |x, y| POINT { x, y };
        for inside in [at(0, 0), at(799, 0), at(0, 599), at(799, 599), at(400, 300)] {
            assert!(in_client_area(inside, &client), "{inside:?}");
        }
        // The resize borders: left (negative x), right (x from the width on), below (y from the
        // height on), and the corners between them.
        for frame in [
            at(-1, 300),
            at(-8, 300),
            at(800, 300),
            at(807, 300),
            at(400, 600),
            at(400, 607),
            at(-4, 604),
            at(804, 604),
            at(400, -1),
        ] {
            assert!(!in_client_area(frame, &client), "{frame:?}");
        }
    }

    /// #658: a left press on any of these goes to the system's resize loop and not to the app.
    #[test]
    fn the_resize_borders_are_told_apart_from_the_rest() {
        for hit in [
            HTLEFT,
            HTRIGHT,
            HTTOP,
            HTTOPLEFT,
            HTTOPRIGHT,
            HTBOTTOM,
            HTBOTTOMLEFT,
            HTBOTTOMRIGHT,
        ] {
            assert!(is_resize_border(hit), "{hit}");
        }
        for hit in [
            HTCLIENT,
            HTCAPTION,
            HTCLOSE,
            HTMAXBUTTON,
            HTMINBUTTON,
            HTBORDER,
            HTNOWHERE,
            HTSYSMENU,
        ] {
            assert!(!is_resize_border(hit), "{hit}");
        }
    }

    #[test]
    fn left_presses_in_the_client_area_wait_for_the_release() {
        assert_eq!(
            mouse_activate_answer(HTCLIENT, WM_LBUTTONDOWN),
            MA_NOACTIVATE
        );
    }

    #[test]
    fn other_presses_activate_at_once() {
        for (hit, message) in [
            (HTCAPTION, WM_LBUTTONDOWN),
            (HTCLOSE, WM_LBUTTONDOWN),
            (HTMAXBUTTON, WM_LBUTTONDOWN),
            (HTBOTTOMRIGHT, WM_LBUTTONDOWN),
            (HTCLIENT, WM_RBUTTONDOWN),
            (HTCLIENT, WM_MBUTTONDOWN),
            (HTCLIENT, WM_XBUTTONDOWN),
        ] {
            assert_eq!(
                mouse_activate_answer(hit, message),
                MA_ACTIVATE,
                "{hit} {message}"
            );
        }
    }

    /// The input method is given physical pixels of the client area: the caret's left edge half
    /// way down for its windows, the character's whole box when it asks where one is (#2140).
    #[test]
    fn empty_text_changes_only_a_composition() {
        assert!(!changes_field("", None));
        assert!(changes_field("", Some(0..1)));
        assert!(changes_field("a", None));
        assert!(changes_field("a", Some(0..1)));
    }

    #[test]
    fn ime_positions_are_physical_pixels() {
        let caret = gpui::Bounds::new(
            gpui::point(gpui::px(100.), gpui::px(40.)),
            gpui::size(gpui::px(0.), gpui::px(20.)),
        );
        assert_eq!(ime_caret_point(caret, 1.), POINT { x: 100, y: 50 });
        assert_eq!(ime_caret_point(caret, 1.5), POINT { x: 150, y: 75 });
        let field = gpui::Bounds::new(
            gpui::point(gpui::px(10.), gpui::px(40.)),
            gpui::size(gpui::px(200.), gpui::px(24.)),
        );
        assert_eq!(
            ime_physical_rect(field, 2.),
            RECT {
                left: 20,
                top: 80,
                right: 420,
                bottom: 128,
            }
        );
    }
}
