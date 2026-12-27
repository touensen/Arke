use anyhow::{Context, Result};
use gpui_util::ResultExt;
use itertools::Itertools;
use windows::Win32::{
    Foundation::HMODULE,
    Graphics::{
        Direct3D::{
            D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
        },
        Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG,
            D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS, D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS,
            D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
        },
        // Arke: `IDXGIDevice3` for `release_idle_memory`.
        Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_DEBUG, DXGI_CREATE_FACTORY_FLAGS,
            IDXGIAdapter1, IDXGIDevice3, IDXGIFactory6,
        },
    },
};
use windows::core::Interface;

// Arke: for `PendingDevices` and the per-device `ShaderCache`.
use std::{
    sync::{Arc, mpsc},
    time::Instant,
};

use crate::ShaderCache;

pub(crate) fn try_to_recover_from_device_lost<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    (0..5)
        .map(|i| {
            if i > 0 {
                // Add a small delay before retrying
                std::thread::sleep(std::time::Duration::from_millis(100 + i * 10));
            }
            f()
        })
        .find_or_last(Result::is_ok)
        .unwrap()
        .context("DirectXRenderer failed to recover from lost device after multiple attempts")
}

/// Arke: the LUID of the adapter the devices were last made on (0 until then), high part over
/// low part.
static ADAPTER_LUID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Arke: the LUID of the graphics adapter windows render with (`LUID::HighPart` in the upper 32
/// bits), so another process can make textures this one can open (see `gpui::SharedTexture`);
/// `None` before the devices are made. It changes when they are made again after a device lost.
pub fn adapter_luid() -> Option<u64> {
    let luid = ADAPTER_LUID.load(std::sync::atomic::Ordering::Relaxed);
    (luid != 0).then_some(luid)
}

#[derive(Clone)]
pub(crate) struct DirectXDevices {
    pub(crate) adapter: IDXGIAdapter1,
    pub(crate) dxgi_factory: IDXGIFactory6,
    pub(crate) device: ID3D11Device,
    pub(crate) device_context: ID3D11DeviceContext,
    /// Arke: the renderer's shaders for `device`, shared by every window (see [`ShaderCache`]).
    pub(crate) shaders: Arc<ShaderCache>,
}

impl DirectXDevices {
    pub(crate) fn new() -> Result<Self> {
        let debug_layer_available = check_debug_layer_available();
        let dxgi_factory =
            get_dxgi_factory(debug_layer_available).context("Creating DXGI factory")?;
        let (adapter, device, device_context, feature_level) =
            get_adapter(&dxgi_factory, debug_layer_available).context("Getting DXGI adapter")?;
        match feature_level {
            D3D_FEATURE_LEVEL_11_1 => {
                log::info!("Created device with Direct3D 11.1 feature level.")
            }
            D3D_FEATURE_LEVEL_11_0 => {
                log::info!("Created device with Direct3D 11.0 feature level.")
            }
            D3D_FEATURE_LEVEL_10_1 => {
                log::info!("Created device with Direct3D 10.1 feature level.")
            }
            _ => unreachable!(),
        }
        // Arke: which adapter renders, for processes that share textures with this one.
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let luid = desc.AdapterLuid;
            ADAPTER_LUID.store(
                (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart),
                std::sync::atomic::Ordering::Relaxed,
            );
        }

        Ok(Self {
            adapter,
            dxgi_factory,
            device,
            device_context,
            shaders: Arc::new(ShaderCache::default()),
        })
    }

    /// Arke: gives back the memory the driver still holds for windows that are gone, keeping the
    /// device. Only for when no window is open: it unbinds everything from the immediate context,
    /// and a window's renderer binds what it draws with again (its rasterizer state when it is
    /// made, the rest every frame).
    ///
    /// Direct3D 11 destroys released objects (a closed window's swap chain buffers, atlas textures
    /// and instance buffers) only once the context is flushed, and with no window nothing draws or
    /// flushes; `ClearState` also lets go of what the last frame left bound. `Trim` then frees the
    /// buffers the driver keeps to speed up later work (Microsoft asks apps to call it when they
    /// go idle). The next frame makes those again as it needs them.
    pub(crate) fn release_idle_memory(&self) {
        unsafe {
            self.device_context.ClearState();
            self.device_context.Flush();
        }
        match self.device.cast::<IDXGIDevice3>() {
            Ok(dxgi_device) => unsafe { dxgi_device.Trim() },
            Err(error) => log::debug!("can't trim the DirectX device: {error}"),
        }
    }
}

/// Arke: whether the devices are being made ahead ([`PendingDevices`]), and whether they are there.
struct Ahead {
    started: bool,
    ready: bool,
    waiting: Vec<Box<dyn FnOnce() + Send>>,
}

static AHEAD: parking_lot::Mutex<Ahead> = parking_lot::Mutex::new(Ahead {
    started: false,
    ready: false,
    waiting: Vec::new(),
});

/// Arke: runs `f` once the devices made ahead exist (or couldn't be made): right away when they
/// already do, or when none are being made ahead (a headless start, a test platform). For work
/// that overlaps the devices being made and shouldn't be waited for any longer than the first
/// window waits for them. `f` runs on the thread that makes the devices, so it must be quick.
/// Returns whether `f` waits for them (`false`: it has run already).
pub fn when_devices_ready(f: impl FnOnce() + Send + 'static) -> bool {
    let mut ahead = AHEAD.lock();
    if ahead.started && !ahead.ready {
        ahead.waiting.push(Box::new(f));
        true
    } else {
        drop(ahead);
        f();
        false
    }
}

/// Arke: the devices are being made ahead from now on.
fn devices_ahead_started() {
    AHEAD.lock().started = true;
}

/// Arke: the devices made ahead exist, or won't (failed, not needed). Runs what waited for them.
fn devices_ahead_ready() {
    let waiting = {
        let mut ahead = AHEAD.lock();
        ahead.ready = true;
        std::mem::take(&mut ahead.waiting)
    };
    for f in waiting {
        f();
    }
}

/// Arke: tells [`when_devices_ready`]'s waiters the devices are settled however the thread making
/// them ends (a panic included).
struct ReadyOnDrop;

impl Drop for ReadyOnDrop {
    fn drop(&mut self) {
        devices_ahead_ready();
    }
}

/// Arke: DirectX devices being made on a thread of their own.
///
/// Making the devices loads the graphics driver, and with the renderer's shaders that took about
/// 220 ms of a 370 ms cold start on the UI thread, before the app could do anything else. The
/// platform starts this as soon as it knows it will likely be windowed, so the work overlaps the
/// text system, the platform window and the app's own startup. The thread hands the devices over
/// as soon as they exist and then makes the shaders while holding the device's [`ShaderCache`],
/// so the first window waits only for whichever of the two it still lacks.
///
/// The devices are made exactly as [`DirectXDevices::new`] makes them on the UI thread (the same
/// adapter, the same flags), and device loss is handled as before once they are in use.
pub(crate) struct PendingDevices {
    receiver: mpsc::Receiver<Result<DirectXDevices>>,
    started: Instant,
}

impl PendingDevices {
    pub(crate) fn start() -> Self {
        let started = Instant::now();
        devices_ahead_started();
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("DirectXDevices".to_owned())
            .spawn(move || {
                let _settled = ReadyOnDrop;
                let devices = match DirectXDevices::new() {
                    Ok(devices) => devices,
                    Err(error) => {
                        sender.send(Err(error)).ok();
                        return;
                    }
                };
                log::info!(
                    "DirectX devices made in {:.1} ms on another thread",
                    started.elapsed().as_secs_f64() * 1000.0
                );
                let shaders = devices.shaders.clone();
                let device = devices.device.clone();
                // Taken before the devices are handed over, so a window made meanwhile waits for
                // these shaders instead of making its own.
                let mut cached = shaders.lock();
                if sender.send(Ok(devices)).is_err() {
                    // Not needed after all (the platform started headless).
                    return;
                }
                // The devices are there; the shaders below are the first window's to wait for.
                devices_ahead_ready();
                let shaders_started = Instant::now();
                if ShaderCache::fill(&mut cached, &device)
                    .context("Making the renderer's shaders ahead")
                    .log_err()
                    .is_some()
                {
                    log::info!(
                        "renderer shaders made in {:.1} ms on another thread",
                        shaders_started.elapsed().as_secs_f64() * 1000.0
                    );
                }
            });
        if let Err(error) = spawned {
            // The sender is gone with the closure, so `wait` makes the devices itself.
            log::warn!("can't make the DirectX devices on another thread: {error}");
            devices_ahead_ready();
        }
        Self { receiver, started }
    }

    /// Waits for the devices. If the thread couldn't start, or ended without sending them (it
    /// panicked), they are made here instead, as without this thread.
    pub(crate) fn wait(self) -> Result<DirectXDevices> {
        let waiting = Instant::now();
        let result = match self.receiver.recv() {
            Ok(result) => result,
            Err(mpsc::RecvError) => return DirectXDevices::new(),
        };
        log::info!(
            "waited {:.1} ms for the DirectX devices, {:.1} ms after they were started",
            waiting.elapsed().as_secs_f64() * 1000.0,
            self.started.elapsed().as_secs_f64() * 1000.0
        );
        result
    }
}

#[inline]
fn check_debug_layer_available() -> bool {
    #[cfg(debug_assertions)]
    {
        use windows::Win32::Graphics::Dxgi::{DXGIGetDebugInterface1, IDXGIInfoQueue};

        unsafe { DXGIGetDebugInterface1::<IDXGIInfoQueue>(0) }
            .log_err()
            .is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

#[inline]
fn get_dxgi_factory(debug_layer_available: bool) -> Result<IDXGIFactory6> {
    let factory_flag = if debug_layer_available {
        DXGI_CREATE_FACTORY_DEBUG
    } else {
        #[cfg(debug_assertions)]
        log::warn!(
            "Failed to get DXGI debug interface. DirectX debugging features will be disabled."
        );
        DXGI_CREATE_FACTORY_FLAGS::default()
    };
    unsafe { Ok(CreateDXGIFactory2(factory_flag)?) }
}

#[inline]
fn get_adapter(
    dxgi_factory: &IDXGIFactory6,
    debug_layer_available: bool,
) -> Result<(
    IDXGIAdapter1,
    ID3D11Device,
    ID3D11DeviceContext,
    D3D_FEATURE_LEVEL,
)> {
    // Arke: a development aid, not a setting (see `third_party/README.md`): with
    // `ARKE_RENDER_WARP` set, the device is made on the software adapter, to measure what a
    // graphics driver costs in memory, threads and handles and what drawing without it costs.
    if std::env::var_os("ARKE_RENDER_WARP").is_some() {
        match warp_adapter(dxgi_factory, debug_layer_available) {
            Ok(found) => return Ok(found),
            Err(error) => log::warn!("ARKE_RENDER_WARP is set but WARP can't be used: {error:#}"),
        }
    }
    for adapter_index in 0.. {
        let adapter: IDXGIAdapter1 = unsafe { dxgi_factory.EnumAdapters(adapter_index)?.cast()? };
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let gpu_name = String::from_utf16_lossy(&desc.Description)
                .trim_matches(char::from(0))
                .to_string();
            log::info!("Using GPU: {}", gpu_name);
        }
        // Check to see whether the adapter supports Direct3D 11 and create
        // the device if it does.
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL::default();
        if let Some(device) = get_device(
            &adapter,
            Some(&mut context),
            Some(&mut feature_level),
            debug_layer_available,
        )
        .log_err()
        {
            return Ok((adapter, device, context.unwrap(), feature_level));
        }
    }

    unreachable!()
}

/// Arke: the device on WARP, Windows' software renderer (`ARKE_RENDER_WARP`).
fn warp_adapter(
    dxgi_factory: &IDXGIFactory6,
    debug_layer_available: bool,
) -> Result<(
    IDXGIAdapter1,
    ID3D11Device,
    ID3D11DeviceContext,
    D3D_FEATURE_LEVEL,
)> {
    let adapter: IDXGIAdapter1 =
        unsafe { dxgi_factory.EnumWarpAdapter() }.context("Getting the WARP adapter")?;
    log::info!("Using WARP (ARKE_RENDER_WARP is set)");
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut feature_level = D3D_FEATURE_LEVEL::default();
    let device = get_device(
        &adapter,
        Some(&mut context),
        Some(&mut feature_level),
        debug_layer_available,
    )?;
    Ok((adapter, device, context.unwrap(), feature_level))
}

#[inline]
fn get_device(
    adapter: &IDXGIAdapter1,
    context: Option<*mut Option<ID3D11DeviceContext>>,
    feature_level: Option<*mut D3D_FEATURE_LEVEL>,
    debug_layer_available: bool,
) -> Result<ID3D11Device> {
    let mut device: Option<ID3D11Device> = None;
    let device_flags = if debug_layer_available {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_DEBUG
    } else {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT
    };
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            device_flags,
            // 4x MSAA is required for Direct3D Feature Level 10.1 or better
            Some(&[
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
            ]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            feature_level,
            context,
        )?;
    }
    let device = device.unwrap();
    let mut data = D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS::default();
    unsafe {
        device
            .CheckFeatureSupport(
                D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS,
                &mut data as *mut _ as _,
                std::mem::size_of::<D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS>() as u32,
            )
            .context("Checking GPU device feature support")?;
    }
    if data
        .ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x
        .as_bool()
    {
        Ok(device)
    } else {
        Err(anyhow::anyhow!(
            "Required feature StructuredBuffer is not supported by GPU/driver"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_made_ahead_bring_their_shaders() -> Result<()> {
        let devices = PendingDevices::start().wait()?;
        // The thread holds the cache from before it hands the devices over until the shaders
        // are made, so once the lock is free they are there.
        assert!(devices.shaders.lock().is_some());
        // Clones (every window's copy) share them.
        let window_copy = devices.clone();
        assert!(Arc::ptr_eq(&devices.shaders, &window_copy.shaders));
        Ok(())
    }

    /// Arke: what the last window left behind is given back, and the device goes on working for
    /// the next window.
    #[test]
    fn releasing_idle_memory_keeps_the_device() -> Result<()> {
        use gpui::{AtlasKey, DevicePixels, ImageId, PlatformAtlas, RenderImageParams, Size};
        use std::borrow::Cow;

        let devices = DirectXDevices::new()?;
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let size = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let mut pixels = || -> Result<Option<(Size<DevicePixels>, Cow<'static, [u8]>)>> {
            Ok(Some((size, Cow::Owned(vec![0u8; 64 * 64 * 4]))))
        };
        // A closed window's atlas.
        let atlas = crate::DirectXAtlas::new(&devices.device, &devices.device_context);
        atlas
            .get_or_insert_with(key.clone(), &mut pixels)?
            .context("no tile")?;
        drop(atlas);

        devices.release_idle_memory();
        // Again, with nothing left to give back.
        devices.release_idle_memory();
        unsafe { devices.device.GetDeviceRemovedReason() }?;

        // The next window's atlas on the same device.
        let atlas = crate::DirectXAtlas::new(&devices.device, &devices.device_context);
        atlas
            .get_or_insert_with(key, &mut pixels)?
            .context("no tile after the release")?;
        Ok(())
    }
}
