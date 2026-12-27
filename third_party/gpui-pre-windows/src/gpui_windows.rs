#![cfg(target_os = "windows")]

mod clipboard;
mod close_steps;
mod destination_list;
mod dialog;
mod direct_manipulation;
mod direct_write;
mod directx_atlas;
mod directx_devices;
mod directx_renderer;
mod dispatcher;
mod display;
mod drop_effect;
mod events;
mod frame_gate;
mod keyboard;
mod platform;
mod system_menu;
mod system_notifications;
mod system_settings;
mod touch;
mod ui_activity;
mod util;
mod virtual_drop;
mod vsync;
mod window;
mod wrapper;

pub(crate) use clipboard::*;
pub(crate) use close_steps::*;
pub(crate) use destination_list::*;
pub(crate) use direct_write::*;
pub(crate) use directx_atlas::*;
pub(crate) use directx_devices::*;
pub(crate) use directx_renderer::*;
pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use frame_gate::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use system_notifications::*;
pub(crate) use system_settings::*;
pub(crate) use touch::*;
// Arke: where a finger is, for a drag out to other programs (see `begin_modal_drag`).
pub use touch::touch_contact;
pub(crate) use util::*;
pub(crate) use vsync::*;
pub(crate) use window::*;
pub(crate) use wrapper::*;

pub use platform::WindowsPlatform;
// Arke: the adapter windows render with, for textures other processes share (`gpui::SharedTexture`),
// and a way to wait for the devices made ahead, no longer than the first window does.
pub use directx_devices::{adapter_luid, when_devices_ready};
// Arke: letting the GPU devices go while no window is needed, and making them again ahead of one
// (see `platform.rs`).
// The same detector tells the app as the user goes away and comes back.
pub use platform::{on_user_presence, prepare_gpu, release_gpu_when_idle};
// Arke: a minimized window's swap chain given back when memory is short (see `window.rs`).
pub use window::release_minimized_surface;
// Arke: the keys and the effect of drags from other programs (see `drop_effect.rs`).
pub use drop_effect::{
    DropEffect, drop_allows, dragged_with_right_button, set_drop_effect, set_drop_may_wait,
};
// Arke: drops of virtual files (see `virtual_drop.rs`).
pub use virtual_drop::{
    SHELL_DROP_ROOT, VIRTUAL_DROP_ROOT, before_drop_returns, drop_paths, is_shell_drop,
    is_virtual_drop, take_dropped_data_object,
};
// Arke: menus in popup windows (see `WindowKind::AnchoredPopup` in `window.rs`).
pub use window::{set_popup_hit_area, set_popup_mouse_passthrough};
// Arke: Windows' modal drag loop runs inside event dispatch (see `begin_modal_drag`).
pub use window::{ModalDragGuard, begin_modal_drag};
// Arke: for a task that handles messages itself while it waits.
pub use dispatcher::run_tasks_in_nested_loop;
pub use platform::handle_message;
// Arke: the integration API's `WM_COPYDATA` channel and window classes (see `window.rs`), and
// the app's cleanup as a window is destroyed.
pub use window::{COPYDATA_ID, set_copydata_handler, set_destroy_handler};
// Arke: what the UI thread is busy with, for the app's stall log (see `ui_activity.rs`).
pub use ui_activity::{UiActivity, UiWork, message_name, ui_activity, wait_for_busy};

pub(crate) use windows::Win32::Foundation::HWND;
