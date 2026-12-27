// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's own processes: their priority and memory while they wait in the background (the
//! resident Arke, the context menu host), and how the helper processes Arke starts are started.

use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::System::Memory::{
    GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MAX_ENABLE,
    QUOTA_LIMITS_HARDWS_MIN_DISABLE, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_CREATION_FLAGS, SetPriorityClass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EnumWindows, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible,
};
use windows::core::{BOOL, Owned};

use crate::types::ResourceCounts;

/// No console window for a console process.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
/// No console at all for the new process, not even an inherited one.
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// `command` starts its process without a console window (a debug build of Arke is a console
/// program).
pub fn without_console(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW)
}

/// `command` starts its process with no console at all, not even this one's: a script reading this
/// process's output isn't held open by it.
pub fn without_any_console(command: &mut Command) -> &mut Command {
    command.creation_flags(DETACHED_PROCESS)
}

/// Starts a helper that works in the background (the thumbnail host): no console window, below
/// normal priority.
///
/// On one PC no helper started at that priority at all ("file not found"), while the menu host, the
/// same exe started without it, did (#2885): it is started as that one then, and its priority
/// lowered once it runs.
///
/// # Errors
/// Why it couldn't be started the first way, when the other fails too.
pub fn start_background_helper(command: &mut Command) -> std::io::Result<Child> {
    let first = match command
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .spawn()
    {
        Ok(child) => return Ok(child),
        Err(err) => err,
    };
    match without_console(command).spawn() {
        Ok(child) => {
            log::info!("helper: not started below normal priority ({first}), started without");
            // SAFETY: the child's handle is open for as long as `child` is.
            let lowered = unsafe {
                SetPriorityClass(
                    HANDLE(child.as_raw_handle().cast()),
                    PROCESS_CREATION_FLAGS(BELOW_NORMAL_PRIORITY_CLASS),
                )
            };
            if let Err(err) = lowered {
                log::info!("helper: stays at normal priority: {err}");
            }
            Ok(child)
        }
        Err(second) => {
            let exe = Path::new(command.get_program());
            log::info!(
                "helper: not started at normal priority either ({second}); its exe is there: {:?}",
                exe.try_exists()
            );
            Err(first)
        }
    }
}

/// Lets what the user just asked for bring its window to the front, while Arke owns the foreground;
/// Windows takes the leave back at the user's next click or key. Not for one process: the window
/// is seldom the helper's own. A menu command runs in the menu host, a packaged app's in a process
/// Windows starts for it, and that starts the program (#2337); leave given to the host alone does
/// not reach the program.
pub fn allow_foreground() {
    // Ignored: only a hint to Windows. When it is refused (this process isn't in front itself),
    // the window opens behind Arke's instead of in front, and there is nothing else to try.
    // SAFETY: plain Win32 call, no pointers.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// Whether the window in front on the desktop is one of this process's, and can be seen. A window
/// minimized with nothing to take its place stays the thread's active one, and at times the
/// foreground one.
pub fn owns_foreground() -> bool {
    // SAFETY: nothing is passed; the result is only compared and asked about.
    let front = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    // SAFETY: pid is a valid out pointer; a window that is gone (or none) leaves it 0.
    unsafe { GetWindowThreadProcessId(front, Some(&raw mut pid)) };
    // SAFETY: as above.
    pid == std::process::id() && !unsafe { IsIconic(front) }.as_bool()
}

/// Keeps this process's standard input and output to itself: programs started from here don't
/// inherit them, so nothing they print lands among a helper's answers to Arke, and they don't hold
/// its pipes open once it ends.
pub fn keep_stdio_private() {
    use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    use windows::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
        // SAFETY: plain Win32 call; the handle stays the process's.
        let Ok(handle) = (unsafe { GetStdHandle(which) }) else {
            continue;
        };
        // SAFETY: `handle` is this process's own; only its inherit flag changes.
        let set = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
        if let Err(err) = set {
            log::debug!("standard handle still inherited: {err}");
        }
    }
}

/// Moves this process's pages out of its working set; they stay in memory as standby pages until
/// Windows needs the memory. False when that failed.
pub fn trim_working_set() -> bool {
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle, valid for the whole call.
    unsafe { K32EmptyWorkingSet(process) }.as_bool()
}

/// Puts a hard limit of `cap` bytes on this process's working set; the limits it had before.
pub fn cap_working_set(cap: usize) -> Option<(usize, usize)> {
    let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the out pointers are valid locals.
    unsafe { GetProcessWorkingSetSizeEx(process, &raw mut min, &raw mut max, &raw mut flags) }
        .ok()
        .ok()?;
    // SAFETY: `process` is this process's pseudo handle; no pointers.
    unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            min.min(cap / 2),
            cap,
            QUOTA_LIMITS_HARDWS_MAX_ENABLE | QUOTA_LIMITS_HARDWS_MIN_DISABLE,
        )
    }
    .ok()?;
    Some((min, max))
}

/// Takes off the limit [`cap_working_set`] put on, back to the limits it gave (`min`, `max`).
pub fn lift_working_set_cap(min: usize, max: usize) -> Result<(), impl std::fmt::Display> {
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; no pointers.
    unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            min,
            max,
            QUOTA_LIMITS_HARDWS_MAX_DISABLE | QUOTA_LIMITS_HARDWS_MIN_DISABLE,
        )
    }
}

/// Whether this process still has a visible window (extension dialogs, progress windows).
pub fn has_visible_window() -> bool {
    unsafe extern "system" fn check(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: hwnd comes from EnumWindows; pid is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        // SAFETY: hwnd comes from EnumWindows.
        if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            // SAFETY: lparam is the &mut bool passed below, valid until EnumWindows returns.
            unsafe { *(lparam.0 as *mut bool) = true };
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found = false;
    // Ignored: EnumWindows reports an error when the callback stops it early, which is what it
    // does on finding a window, so the error says nothing; `found` holds the answer.
    // SAFETY: the callback only uses the address of `found` while EnumWindows runs.
    let _ = unsafe { EnumWindows(Some(check), LPARAM((&raw mut found) as isize)) };
    found
}

/// Memory priority low (or normal) and EcoQoS on (or left to Windows) for the whole process.
pub fn set_background_priority(background: bool) {
    use windows::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    set_memory_priority_low(background);
    // Control 0 with state 0 hands the decision back to Windows (its default).
    let throttle = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: if background {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
        StateMask: if background {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the structure is the one its information
    // class takes, passed with its size.
    if let Err(err) = unsafe {
        SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw const throttle).cast(),
            u32::try_from(size_of::<PROCESS_POWER_THROTTLING_STATE>()).unwrap_or(12),
        )
    } {
        log::debug!("could not set power throttling: {err}");
    }
}

/// Memory priority low (or normal) for the whole process: under memory pressure Windows takes
/// low-priority pages first. Costs nothing while memory is plentiful.
pub fn set_memory_priority_low(low: bool) {
    use windows::Win32::System::Threading::{
        MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
        ProcessMemoryPriority, SetProcessInformation,
    };
    let memory = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: if low {
            MEMORY_PRIORITY_LOW
        } else {
            MEMORY_PRIORITY_NORMAL
        },
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; the structure is the one its information
    // class takes, passed with its size.
    if let Err(err) = unsafe {
        SetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw const memory).cast(),
            u32::try_from(size_of::<MEMORY_PRIORITY_INFORMATION>()).unwrap_or(4),
        )
    } {
        log::debug!("could not set memory priority: {err}");
    }
}

/// The job helper processes run in, created once and kept open until Arke exits (as a raw value:
/// handles aren't Send).
static JOB: OnceLock<Option<isize>> = OnceLock::new();

/// Puts a helper process (the thumbnail host) in a job object that ends its processes when Arke's
/// last handle to it closes, which happens when Arke exits however it exits. Without it a
/// thumbnail host stuck in a decoder would outlive Arke.
pub fn end_with_arke(child: &Child) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let job = JOB.get_or_init(|| {
        // SAFETY: plain Win32 call; no pointers.
        let job = unsafe { CreateJobObjectW(None, None) }.ok()?;
        // SAFETY: the job was just created and only this closure holds it: closed when it cannot
        // be set up, kept open below once it is.
        let job = unsafe { Owned::new(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job` is open; the limit struct is fully initialized and passed with its size.
        unsafe {
            SetInformationJobObject(
                *job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .ok()?;
        let raw = (*job).0 as isize;
        // Deliberately kept open for the process's lifetime: closing Arke's last handle to the job
        // is what ends the helpers.
        std::mem::forget(job);
        Some(raw)
    });
    if let Some(job) = *job {
        // SAFETY: both handles are valid: the job is kept open, the child is alive here.
        let assigned = unsafe {
            AssignProcessToJobObject(HANDLE(job as *mut _), HANDLE(child.as_raw_handle().cast()))
        };
        if let Err(err) = assigned {
            log::info!("thumbnail host: not in a job ({err}); it may outlive Arke if stuck");
        }
    }
}

/// Whether `child` is in the job [`end_with_arke`] puts helpers in (tests). `child` must still run.
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::expect_used,
    reason = "tests only: a helper outside a job stops the test"
)]
pub fn in_helper_job(child: &Child) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::IsProcessInJob;
    let job = JOB.get().copied().flatten().expect("a job");
    let mut inside = BOOL::default();
    // SAFETY: both handles are valid while the child is alive and the job is kept open.
    unsafe {
        IsProcessInJob(
            HANDLE(child.as_raw_handle().cast()),
            Some(HANDLE(job as *mut _)),
            &raw mut inside,
        )
    }
    .expect("IsProcessInJob");
    inside.as_bool()
}

/// Whether the process `pid` is still running (tests).
#[cfg(any(test, feature = "test-support"))]
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::STILL_ACTIVE;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 call; no pointers.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let process = unsafe { Owned::new(process) };
    let mut code = 0u32;
    // SAFETY: `process` is open; the exit code is a valid out pointer.
    let read = unsafe { GetExitCodeProcess(*process, &raw mut code) };
    read.is_ok() && code == STILL_ACTIVE.0 as u32
}

/// What the crash filter of [`on_crash`] calls.
static CRASH_HANDLER: OnceLock<fn(&Crash<'_>)> = OnceLock::new();

/// A crash about to end the process, as [`on_crash`] reports it.
pub struct Crash<'a> {
    /// The exception code (`0xC0000005` for an access violation).
    pub code: u32,
    /// Where it happened.
    pub address: usize,
    /// The module `address` is in, as its path and the offset in it.
    pub module: String,
    /// For an access violation or a failed page read: whether it was a read, a write or running
    /// code, and the address it touched. A small address there means a null pointer; a wild one
    /// means data that was already corrupted.
    pub access: Option<(&'static str, usize)>,
    /// The faulting thread's registers, to walk its stack from.
    context: Option<&'a windows::Win32::System::Diagnostics::Debug::CONTEXT>,
}

impl Crash<'_> {
    /// The callers on the faulting thread's stack, innermost first, at most `max`, each as
    /// `module+0xoffset` (the return address: one past the call). Unwound with the modules' own
    /// unwind tables, so neither symbols nor frame pointers are needed; with the build's PDB each
    /// offset names a function. Reads the stack, which may itself be damaged: ask only once what
    /// [`Crash::module`] says is written down.
    pub fn stack(&self, max: usize) -> Vec<String> {
        let Some(context) = self.context else {
            return Vec::new();
        };
        return_addresses(context, max)
            .into_iter()
            .map(|address| module_offset(address, false))
            .collect()
    }
}

/// Calls `handler` when a crash is about to end the process (a last-chance exception filter), with
/// what is known of it ([`Crash`]). Windows then goes on with error reporting and termination.
pub fn on_crash(handler: fn(&Crash<'_>)) {
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
    };

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the pointer from Windows is null or valid for the duration of the callback;
        // read only.
        let info = unsafe { info.as_ref() };
        // SAFETY: as above, for the exception record and context it points to.
        let record = info.and_then(|i| unsafe { i.ExceptionRecord.as_ref() });
        // SAFETY: as above.
        let context = info.and_then(|i| unsafe { i.ContextRecord.as_ref() });
        let (code, address) = record.map_or((0u32, 0usize), |r| {
            (
                r.ExceptionCode.0.cast_unsigned(),
                r.ExceptionAddress as usize,
            )
        });
        let access = record.and_then(|r| {
            access_of(
                r.ExceptionCode.0.cast_unsigned(),
                r.NumberParameters,
                &r.ExceptionInformation,
            )
        });
        let crash = Crash {
            code,
            address,
            module: module_at(address),
            access,
            context,
        };
        if let Some(handler) = CRASH_HANDLER.get() {
            handler(&crash);
        }
        // EXCEPTION_CONTINUE_SEARCH: Windows proceeds with error reporting and termination.
        0
    }

    let _ = CRASH_HANDLER.set(handler);
    // SAFETY: registers a process-wide callback; the callback is a 'static fn.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

/// What an access violation (`0xC0000005`) or failed page read (`0xC0000006`) touched: its first
/// two parameters are the kind of access (0 read, 1 write, 8 running code) and the address.
fn access_of(code: u32, parameters: u32, information: &[usize]) -> Option<(&'static str, usize)> {
    const ACCESS_VIOLATION: u32 = 0xC000_0005;
    const IN_PAGE_ERROR: u32 = 0xC000_0006;
    if !matches!(code, ACCESS_VIOLATION | IN_PAGE_ERROR) || parameters < 2 {
        return None;
    }
    let kind = match information.first()? {
        0 => "read",
        1 => "write",
        8 => "execute",
        _ => "access",
    };
    Some((kind, *information.get(1)?))
}

/// A `CONTEXT` on a 16-byte boundary, as the unwinding calls want it: they save and restore the
/// vector registers with aligned moves, and windows-rs doesn't declare the alignment.
#[repr(C, align(16))]
struct Aligned(windows::Win32::System::Diagnostics::Debug::CONTEXT);

/// The return addresses up the stack whose registers `context` holds, innermost first, at most
/// `max`. Each function's unwind table (`RtlLookupFunctionEntry`, `RtlVirtualUnwind`) says how to
/// step out of it; a function without one is a leaf, which returns to what the stack pointer
/// (x64) or link register (ARM64) holds.
#[cfg(target_arch = "x86_64")]
fn return_addresses(
    context: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
    max: usize,
) -> Vec<usize> {
    use windows::Win32::System::Diagnostics::Debug::{
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    let mut aligned = Aligned(*context);
    let context = &mut aligned.0;
    let mut out = Vec::with_capacity(max);
    while out.len() < max {
        let (pc, sp) = (context.Rip, context.Rsp);
        let mut base = 0u64;
        // SAFETY: only looks the address up in the loaded modules' tables.
        let entry = unsafe { RtlLookupFunctionEntry(pc, &raw mut base, None) };
        if entry.is_null() {
            if sp == 0 || !sp.is_multiple_of(8) {
                break;
            }
            // SAFETY: the stack pointer of the faulting thread, 8-aligned: the leaf's return
            // address is there. A damaged stack may fault here, which ends the process as the
            // crash would have, after its first line was written.
            context.Rip = unsafe { (sp as *const u64).read() };
            context.Rsp = sp + 8;
        } else {
            let mut data = std::ptr::null_mut();
            let mut frame = 0u64;
            // SAFETY: `entry` is the function entry found for `pc` in the module at `base`;
            // `context` is a copy it updates to the caller's registers.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    pc,
                    entry,
                    &raw mut *context,
                    &raw mut data,
                    &raw mut frame,
                    None,
                );
            }
        }
        // Done at the outermost frame, or if a step went nowhere (a damaged stack).
        if context.Rip == 0 || (context.Rip == pc && context.Rsp == sp) {
            break;
        }
        out.push(context.Rip as usize);
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn return_addresses(
    context: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
    max: usize,
) -> Vec<usize> {
    use windows::Win32::System::Diagnostics::Debug::{
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    let mut aligned = Aligned(*context);
    let context = &mut aligned.0;
    let mut out = Vec::with_capacity(max);
    while out.len() < max {
        let (pc, sp) = (context.Pc as usize, context.Sp as usize);
        let mut base = 0usize;
        // SAFETY: only looks the address up in the loaded modules' tables.
        let entry = unsafe { RtlLookupFunctionEntry(pc, &raw mut base, None) };
        if entry.is_null() {
            // SAFETY: the union's named registers and its array are the same 31 registers.
            context.Pc = unsafe { context.Anonymous.Anonymous.Lr };
        } else {
            let mut data = std::ptr::null_mut();
            let mut frame = 0usize;
            // SAFETY: as on x64.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    pc,
                    entry,
                    &raw mut *context,
                    &raw mut data,
                    &raw mut frame,
                    None,
                );
            }
        }
        if context.Pc == 0 || (context.Pc as usize == pc && context.Sp as usize == sp) {
            break;
        }
        out.push(context.Pc as usize);
    }
    out
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn return_addresses(
    _context: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
    _max: usize,
) -> Vec<usize> {
    Vec::new()
}

/// Path of the module (DLL or exe) containing `address`, and the offset of `address` in it.
fn module_at(address: usize) -> String {
    module_offset(address, true)
}

/// The module containing `address` (its path, or with `full` false just its file name) and the
/// offset of `address` in it; `?` outside any module.
fn module_offset(address: usize, full: bool) -> String {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the second argument is any address inside the module, not a
    // string; `module` is the out parameter.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            windows::core::PCWSTR(address as *const u16),
            &raw mut module,
        )
    };
    if found.is_err() {
        return "?".into();
    }
    let mut buf = [0u16; 520];
    // SAFETY: `buf` is a correctly sized output buffer.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
    let name = if full {
        path.as_str()
    } else {
        path.rsplit('\\').next().unwrap_or(&path)
    };
    // The offset into the module: with its PDB, it names the function, whatever the load address.
    format!("{name}+0x{:X}", address.wrapping_sub(module.0 as usize))
}

/// Whether the process `pid` still runs: also one this process may not open, such as another
/// user's or an administrator's.
pub fn process_running(pid: u32) -> bool {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: only requests wait access; no pointers.
    let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(handle) => handle,
        Err(error) => return error.code() == ERROR_ACCESS_DENIED.to_hresult(),
    };
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let handle = unsafe { Owned::new(handle) };
    // SAFETY: `handle` is open with wait access; a zero timeout only polls.
    unsafe { WaitForSingleObject(*handle, 0) == WAIT_TIMEOUT }
}

/// This process's memory in bytes: its peak working set, working set, peak private bytes and
/// private bytes (committed memory only it uses).
pub fn memory_use() -> Option<(u64, u64, u64, u64)> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is this process's pseudo handle; counters is a PROCESS_MEMORY_COUNTERS of
    // size `cb`, valid for the call.
    unsafe { GetProcessMemoryInfo(process, &raw mut counters, cb) }.ok()?;
    Some((
        counters.PeakWorkingSetSize as u64,
        counters.WorkingSetSize as u64,
        counters.PeakPagefileUsage as u64,
        counters.PagefileUsage as u64,
    ))
}

/// How many handles, GDI objects, USER objects and threads this process holds. The first three
/// are one call each; the thread count lists the system's threads (a snapshot), so read it where
/// a few milliseconds don't matter (a report, the log, a background thread), never per frame.
pub fn resource_counts() -> ResourceCounts {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources, GetProcessHandleCount,
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    let mut handles = 0u32;
    // SAFETY: `process` is this process's pseudo handle; `handles` is valid for the call.
    let handles = unsafe { GetProcessHandleCount(process, &raw mut handles) }
        .ok()
        .map(|()| handles);
    // SAFETY: `process` is this process's pseudo handle; no pointers.
    let gdi = unsafe { GetGuiResources(process, GR_GDIOBJECTS) };
    // SAFETY: as above.
    let user = unsafe { GetGuiResources(process, GR_USEROBJECTS) };
    let threads = (|| {
        let me = std::process::id();
        // SAFETY: a snapshot of every thread in the system; no pointers.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.ok()?;
        // SAFETY: CreateToolhelp32Snapshot returned a new handle that only this closure holds.
        let snapshot = unsafe { Owned::new(snapshot) };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut count = 0u32;
        // SAFETY: `entry.dwSize` is set; `entry` is valid for the call.
        let mut more = unsafe { Thread32First(*snapshot, &raw mut entry) }.is_ok();
        while more {
            if entry.th32OwnerProcessID == me {
                count += 1;
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(*snapshot, &raw mut entry) }.is_ok();
        }
        Some(count)
    })();
    ResourceCounts {
        handles,
        gdi: Some(gdi),
        user: Some(user),
        threads,
    }
}

/// This process's private working set in bytes: the "Memory" Task Manager shows for it (shared
/// libraries and mapped files left out). `None` on a Windows too old to count it.
pub fn private_working_set() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    let cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX2>()).ok()?;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
        cb,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    let at: *mut PROCESS_MEMORY_COUNTERS = (&raw mut counters).cast();
    // SAFETY: `at` is a PROCESS_MEMORY_COUNTERS_EX2 of size `cb`, which begins with the fields of
    // PROCESS_MEMORY_COUNTERS; `cb` tells the call how much it may fill. Valid for the call.
    unsafe { GetProcessMemoryInfo(process, at, cb) }.ok()?;
    let private = counters.PrivateWorkingSetSize as u64;
    // An older Windows fills only the fields it knows.
    (private != 0).then_some(private)
}

/// The video memory this process uses, summed over the graphics adapters (software ones left
/// out): what the adapters' own memory holds (dedicated) and what is in the system's memory
/// (shared), in bytes, as DXGI counts each process's use. `None` when DXGI can't say.
pub fn gpu_memory() -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP,
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1,
    };
    use windows::core::Interface as _;
    // SAFETY: no pointers; the factory is released when dropped.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let (mut dedicated, mut shared, mut any) = (0u64, 0u64, false);
    for at in 0.. {
        // SAFETY: an index past the last adapter fails (DXGI_ERROR_NOT_FOUND), which ends this.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(at) }) else {
            break;
        };
        // SAFETY: `adapter` is a live adapter of the factory.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let Ok(adapter) = adapter.cast::<IDXGIAdapter3>() else {
            continue;
        };
        let used = |group: DXGI_MEMORY_SEGMENT_GROUP| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: `info` is valid for the call; node 0 is every adapter's first.
            unsafe { adapter.QueryVideoMemoryInfo(0, group, &raw mut info) }
                .ok()
                .map(|()| info.CurrentUsage)
        };
        if let (Some(local), Some(non_local)) = (
            used(DXGI_MEMORY_SEGMENT_GROUP_LOCAL),
            used(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL),
        ) {
            dedicated += local;
            shared += non_local;
            any = true;
        }
    }
    any.then_some((dedicated, shared))
}

/// Makes stdout/stderr reach the terminal that started this process (a GUI program has no console
/// of its own). Returns whether it attached to the parent's console (false when the handles
/// already work: debug build, redirected output).
pub fn attach_parent_console() -> bool {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    if has_stdout() {
        return false;
    }
    // SAFETY: no pointers; fails harmlessly when the parent has no console (Explorer).
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return false;
    }
    if !has_stdout() {
        // Std handles weren't set up by attaching: point them at the console directly.
        open_conout();
    }
    true
}

fn has_stdout() -> bool {
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: reads this process's standard handle; nothing is passed.
    unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok_and(|h| !h.0.is_null())
}

fn open_conout() {
    use std::os::windows::io::IntoRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
    else {
        return;
    };
    // Kept open for the rest of the process as its stdout and stderr.
    let handle = HANDLE(file.into_raw_handle());
    // Logged, not returned: without it the output just doesn't reach the terminal.
    // SAFETY: handle is an open console handle that is never closed.
    if let Err(err) = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle) } {
        log::debug!("could not point stdout at the console: {err}");
    }
    // SAFETY: handle is an open console handle that is never closed.
    if let Err(err) = unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) } {
        log::debug!("could not point stderr at the console: {err}");
    }
}

/// Waits up to `timeout` for the process `pid` to end; returns at once when there is no such
/// process.
pub fn wait_for_process(pid: u32, timeout: std::time::Duration) {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: only requests wait access; no pointers.
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        // SAFETY: OpenProcess returned a new handle that only this function holds.
        let handle = unsafe { Owned::new(handle) };
        // Ignored: the caller goes on the same way whether the process ended or the wait timed
        // out.
        // SAFETY: `handle` is open with wait access.
        let _ = unsafe { WaitForSingleObject(*handle, ms) };
    }
}

/// This thread at background priority: CPU, disk and memory.
pub fn set_thread_background_priority() -> Result<(), impl std::fmt::Display> {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    // SAFETY: no arguments; the pseudo handle of the current thread needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is this thread's pseudo handle.
    unsafe { SetThreadPriority(thread, THREAD_MODE_BACKGROUND_BEGIN) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Diagnostics::Debug::{CONTEXT, RtlCaptureContext};

    /// A process that may not be opened still runs: here the system's own, which always has id 4.
    #[test]
    fn a_process_closed_to_this_one_still_runs() {
        assert!(process_running(std::process::id()));
        assert!(process_running(4));
        // Ids are multiples of 4, and none is that high.
        assert!(!process_running(u32::MAX - 3));
    }

    /// The stack this test's thread is on, walked from a context captured three calls deep.
    #[inline(never)]
    fn walk_from_here(max: usize) -> Vec<usize> {
        let mut context = Aligned(CONTEXT::default());
        // SAFETY: fills `context`, 16-byte aligned, with this thread's registers.
        unsafe { RtlCaptureContext(&raw mut context.0) };
        return_addresses(&context.0, max)
    }

    #[inline(never)]
    fn middle(max: usize) -> Vec<usize> {
        std::hint::black_box(walk_from_here(std::hint::black_box(max)))
    }

    #[inline(never)]
    fn outer(max: usize) -> Vec<usize> {
        std::hint::black_box(middle(std::hint::black_box(max)))
    }

    /// The walk goes up through each caller (no symbols or frame pointers needed), each frame in
    /// this test's exe, and stops at `max`.
    #[test]
    fn a_stack_is_walked_through_each_caller() {
        let deep = outer(256);
        let shallow = middle(256);
        assert!(deep.len() >= 4 && deep.len() < 256, "{deep:?}");
        // One call more, one frame more. The frames up to `middle`'s return address are the same
        // either way (a debug build has one more, in the capture call's wrapper); then come
        // `outer`'s and this test's two different call sites, and above it the stacks are the same.
        assert_eq!(deep.len(), shallow.len() + 1);
        let same = deep
            .iter()
            .zip(&shallow)
            .take_while(|(a, b)| a == b)
            .count();
        assert!((1..=2).contains(&same), "{same}: {deep:X?} {shallow:X?}");
        assert_eq!(deep[same + 2..], shallow[same + 1..]);
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        for frame in &deep[..3] {
            let named = module_offset(*frame, false);
            assert!(named.starts_with(&name), "{named}");
        }
        assert_eq!(outer(2).len(), 2);
    }

    /// Set for the child run of [`crash_child`]: only then does it crash.
    const CRASH_CHILD: &str = "ARKE_TEST_CRASH_CHILD";

    /// What the child's crash handler prints: the crash line and the stack, one line each.
    #[expect(
        clippy::print_stderr,
        reason = "the parent test reads the child's stderr"
    )]
    fn print_crash(crash: &Crash<'_>) {
        let access = crash.access.map(|(kind, at)| format!("{kind} of 0x{at:X}"));
        eprintln!(
            "CRASH 0x{:08X} {} {}",
            crash.code,
            crash.module,
            access.unwrap_or_default()
        );
        eprintln!("STACK {}", crash.stack(32).join(" < "));
    }

    #[inline(never)]
    fn read_bad_pointer() -> u8 {
        // SAFETY: none: reading the 0x10 page faults on purpose, which is what this test needs.
        unsafe { std::ptr::read_volatile(std::hint::black_box(0x10 as *const u8)) }
    }

    /// Run by [`a_crash_reports_where_it_came_from`] in a child process: crashes on a thread.
    #[test]
    #[ignore = "crashes on purpose; run as a child process"]
    fn crash_child() {
        use windows::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
        };
        if std::env::var_os(CRASH_CHILD).is_none() {
            return;
        }
        // SAFETY: plain call; no error dialog for the crash below.
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS) };
        on_crash(print_crash);
        let _ = std::thread::Builder::new()
            .name("crasher".into())
            .spawn(|| std::hint::black_box(read_bad_pointer()))
            .unwrap()
            .join();
    }

    /// A real crash, through the last-chance filter: its code, what it read, the module and
    /// offset, and the callers up its thread's stack.
    #[test]
    fn a_crash_reports_where_it_came_from() {
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(&exe)
            .args([
                "--exact",
                "windows::process::tests::crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env(CRASH_CHILD, "1")
            .output()
            .unwrap();
        assert!(!out.status.success());
        let text = String::from_utf8_lossy(&out.stderr);
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let crash = text.lines().find(|l| l.starts_with("CRASH ")).expect(&text);
        assert!(crash.starts_with("CRASH 0xC0000005 "), "{crash}");
        assert!(crash.ends_with("read of 0x10"), "{crash}");
        assert!(crash.contains(&format!("{name}+0x")), "{crash}");
        let stack = text.lines().find(|l| l.starts_with("STACK ")).expect(&text);
        let frames: Vec<&str> = stack["STACK ".len()..].split(" < ").collect();
        assert!(frames.len() >= 3, "{stack}");
        assert!(frames[0].starts_with(&format!("{name}+0x")), "{stack}");
        // Up to where the thread started, in the system's own modules.
        assert!(
            frames
                .iter()
                .any(|f| f.to_lowercase().starts_with("kernel32.dll+0x")),
            "{stack}"
        );
    }

    /// Access violations say what they touched; other exceptions say nothing.
    #[test]
    fn an_access_violation_says_what_it_touched() {
        assert_eq!(
            access_of(0xC000_0005, 2, &[1, 0x1234]),
            Some(("write", 0x1234))
        );
        assert_eq!(access_of(0xC000_0005, 2, &[0, 0x10]), Some(("read", 0x10)));
        assert_eq!(
            access_of(0xC000_0006, 3, &[8, 0x20, 0]),
            Some(("execute", 0x20))
        );
        assert_eq!(access_of(0xC000_0005, 1, &[0, 0x10]), None);
        assert_eq!(access_of(0xC000_00FD, 2, &[0, 0x10]), None);
    }

    /// A short module name is the file name alone; an address in no module reads `?`.
    #[test]
    fn module_offsets_name_the_module() {
        let here = module_offset as fn(usize, bool) -> String as usize;
        let exe = std::env::current_exe().unwrap();
        let short = module_offset(here, false);
        assert!(
            short.starts_with(&*exe.file_name().unwrap().to_string_lossy()),
            "{short}"
        );
        assert!(!short.contains('\\'), "{short}");
        assert!(module_offset(here, true).contains('\\'));
        assert_eq!(module_offset(16, false), "?");
    }
}
