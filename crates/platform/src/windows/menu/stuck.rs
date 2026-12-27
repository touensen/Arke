// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a whole menu read that takes too long is stuck in (#726).
//!
//! A read that gives no answer is killed after a while, and all that was left in the log was
//! that it took too long: not which extension held it up. The read keeps track of where it is
//! ([`Phase`]: the extensions adding their items, or a submenu being filled), and
//! [`whole_read_stuck`] says so, with the modules whose code is on the reading thread's stack:
//! the menu thread is paused for as long as it takes to copy its stack (no lock is taken while it
//! is paused: it might hold the one asked for), and the addresses found there are matched to the
//! modules loaded afterwards. A stale address left on the stack can name a module that isn't
//! involved, so it is a hint for the log, not proof; the innermost come first.

use std::cell::Cell;
use std::ffi::c_void;
use std::time::Instant;

use parking_lot::Mutex;
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext};
use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::ProcessStatus::{
    K32EnumProcessModules, K32GetModuleFileNameExW, K32GetModuleInformation, MODULEINFO,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
};
use windows::core::Owned;

/// Where a whole read is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// `QueryContextMenu`: the extensions loading and adding their items.
    Adding,
    /// Going through the items.
    Reading,
    /// A submenu being filled, by its label.
    Submenu(String),
}

impl Phase {
    fn describe(&self) -> String {
        match self {
            Self::Adding => "the extensions adding their items".into(),
            Self::Reading => "reading the items".into(),
            Self::Submenu(label) => format!("filling \"{label}\""),
        }
    }
}

/// The whole read under way.
struct Busy {
    since: Instant,
    /// The thread reading it.
    thread: u32,
    phase: Phase,
}

static BUSY: Mutex<Option<Busy>> = Mutex::new(None);

thread_local! {
    /// This thread reads a whole menu now, so [`phase`] is kept.
    static TRACKED: Cell<bool> = const { Cell::new(false) };
}

/// A whole read starts on this thread.
pub(super) fn begin() {
    TRACKED.set(true);
    *BUSY.lock() = Some(Busy {
        since: Instant::now(),
        // SAFETY: plain call.
        thread: unsafe { GetCurrentThreadId() },
        phase: Phase::Adding,
    });
}

/// The whole read on this thread is done.
pub(super) fn end() {
    TRACKED.set(false);
    *BUSY.lock() = None;
}

/// The whole read on this thread is now at `phase` (made only when one is under way here).
pub(super) fn phase(phase: impl FnOnce() -> Phase) {
    if TRACKED.get()
        && let Some(busy) = BUSY.lock().as_mut()
    {
        busy.phase = phase();
    }
}

/// Debug builds: with `ARKE_TEST_MENU_STALL` set to `ext:secs`, a menu for an item with that
/// extension takes that many seconds more, as one held up by a hung extension, to test what
/// happens then.
pub(super) fn stall_for_testing(paths: &[std::path::PathBuf]) {
    #[cfg(debug_assertions)]
    if let Some((ext, secs)) = std::env::var("ARKE_TEST_MENU_STALL").ok().and_then(|v| {
        v.split_once(':')
            .map(|(e, s)| (e.to_owned(), s.parse().ok()))
    }) && paths
        .first()
        .and_then(|p| p.extension())
        .is_some_and(|e| e.eq_ignore_ascii_case(&ext))
    {
        std::thread::sleep(std::time::Duration::from_secs(secs.unwrap_or(15)));
    }
    #[cfg(not(debug_assertions))]
    let _ = paths;
}

/// A whole read that has been going on for a while, as [`whole_read_stuck`] found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StuckRead {
    /// How long it has been going on, in whole seconds.
    pub secs: u64,
    /// Where it is, for the log.
    pub phase: String,
    /// File names of the modules with code on the reading thread's stack, innermost first, the
    /// ones every read goes through (and Arke's own) left out.
    pub modules: Vec<String>,
}

/// The whole menu read under way, if any: where it is and the modules on its stack. Pauses the
/// reading thread for a moment; call it only for a read that is taking far too long.
pub fn whole_read_stuck() -> Option<StuckRead> {
    let (since, thread, phase) = BUSY
        .lock()
        .as_ref()
        .map(|busy| (busy.since, busy.thread, busy.phase.clone()))?;
    let own = std::env::current_exe().ok().and_then(|exe| {
        exe.file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
    });
    let modules = stack_modules(thread)
        .unwrap_or_default()
        .into_iter()
        .filter(|name| {
            let name = name.to_ascii_lowercase();
            !COMMON.contains(&name.as_str()) && own.as_ref() != Some(&name)
        })
        .take(MODULES_KEPT)
        .collect();
    Some(StuckRead {
        // Rounded: the caller times its wait from a little before the read began.
        secs: (since.elapsed() + std::time::Duration::from_millis(500)).as_secs(),
        phase: phase.describe(),
        modules,
    })
}

/// Stack copied, at most: 64 KB.
const STACK_WORDS: usize = 8 * 1024;
/// Modules reported, at most.
const MODULES_KEPT: usize = 6;
/// Modules every read goes through, by lower-case file name: left out of the report.
const COMMON: &[&str] = &[
    "ntdll.dll",
    "kernelbase.dll",
    "kernel32.dll",
    "win32u.dll",
    "user32.dll",
    "ucrtbase.dll",
    "msvcrt.dll",
    "combase.dll",
    "rpcrt4.dll",
    "xtajit64.dll",
    "xtajit64se.dll",
];

/// The modules whose code is on thread `id`'s stack, innermost first, each once.
fn stack_modules(id: u32) -> Option<Vec<String>> {
    // Made before the thread is paused: allocating while it is could wait on a heap lock it holds.
    let mut words = vec![0usize; STACK_WORDS];
    // SAFETY: plain call; no pointers.
    let thread =
        unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, false, id) }.ok()?;
    // SAFETY: OpenThread returned a new handle that only this function holds.
    let thread = unsafe { Owned::new(thread) };
    // SAFETY: the handle has THREAD_SUSPEND_RESUME.
    if unsafe { SuspendThread(*thread) } == u32::MAX {
        return None;
    }
    let copied = copy_stack(*thread, &mut words);
    // SAFETY: as above; paused just now.
    unsafe { ResumeThread(*thread) };
    let (pc, len) = copied?;
    let modules = loaded_modules();
    let mut out: Vec<String> = Vec::new();
    for address in std::iter::once(pc).chain(words[..len].iter().copied()) {
        let Some(name) = modules
            .iter()
            .find(|(base, end, _)| (*base..*end).contains(&address))
            .map(|(_, _, name)| name)
        else {
            continue;
        };
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    Some(out)
}

/// The paused `thread`'s program counter, and its stack from the stack pointer up copied into
/// `words` (how many were copied). Takes no lock and allocates nothing: the thread may hold one.
fn copy_stack(thread: HANDLE, words: &mut [usize]) -> Option<(usize, usize)> {
    let mut context = Aligned(
        // SAFETY: CONTEXT is plain data; all zeros is a valid value.
        unsafe { std::mem::zeroed() },
    );
    context.0.ContextFlags = control_flags();
    // SAFETY: the handle has THREAD_GET_CONTEXT; the context is 16-byte aligned, as the call
    // wants.
    unsafe { GetThreadContext(thread, &raw mut context.0) }.ok()?;
    let (sp, pc) = sp_pc(&context.0);
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: info is writable and its size is passed.
    let got = unsafe {
        VirtualQuery(
            Some(sp as *const c_void),
            &raw mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if got == 0 || info.State != MEM_COMMIT {
        return Some((pc, 0));
    }
    let end = info.BaseAddress as usize + info.RegionSize;
    let len = (end.saturating_sub(sp) / size_of::<usize>()).min(words.len());
    // SAFETY: [sp, end) is committed memory of the paused thread's stack, in this process.
    unsafe { std::ptr::copy_nonoverlapping(sp as *const usize, words.as_mut_ptr(), len) };
    Some((pc, len))
}

/// `CONTEXT`, 16-byte aligned as `GetThreadContext` wants.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

#[cfg(target_arch = "x86_64")]
fn control_flags() -> windows::Win32::System::Diagnostics::Debug::CONTEXT_FLAGS {
    windows::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_AMD64
}

#[cfg(target_arch = "aarch64")]
fn control_flags() -> windows::Win32::System::Diagnostics::Debug::CONTEXT_FLAGS {
    windows::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_ARM64
}

#[cfg(target_arch = "x86_64")]
fn sp_pc(context: &CONTEXT) -> (usize, usize) {
    (context.Rsp as usize, context.Rip as usize)
}

#[cfg(target_arch = "aarch64")]
fn sp_pc(context: &CONTEXT) -> (usize, usize) {
    (context.Sp as usize, context.Pc as usize)
}

/// The modules loaded in this process: start, end and file name.
fn loaded_modules() -> Vec<(usize, usize, String)> {
    // SAFETY: a pseudo-handle; nothing to close.
    let process = unsafe { GetCurrentProcess() };
    let mut handles = vec![HMODULE::default(); 1024];
    let mut needed = 0u32;
    // SAFETY: handles has room for the size passed; needed is writable.
    let listed = unsafe {
        K32EnumProcessModules(
            process,
            handles.as_mut_ptr(),
            u32::try_from(handles.len() * size_of::<HMODULE>()).unwrap_or(u32::MAX),
            &raw mut needed,
        )
    };
    if !listed.as_bool() {
        return Vec::new();
    }
    handles.truncate((needed as usize / size_of::<HMODULE>()).min(handles.len()));
    handles
        .into_iter()
        .filter_map(|module| {
            let mut info = MODULEINFO::default();
            // SAFETY: info is writable and its size is passed.
            let ok = unsafe {
                K32GetModuleInformation(
                    process,
                    module,
                    &raw mut info,
                    size_of::<MODULEINFO>() as u32,
                )
            };
            if !ok.as_bool() {
                return None;
            }
            let mut path = [0u16; 260];
            // SAFETY: path is writable.
            let len = unsafe { K32GetModuleFileNameExW(Some(process), Some(module), &mut path) };
            let path = String::from_utf16_lossy(&path[..len as usize]);
            let name = path.rsplit('\\').next().unwrap_or(&path).to_owned();
            let base = info.lpBaseOfDll as usize;
            Some((base, base + info.SizeOfImage as usize, name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// A thread waiting in a call into a module is found with that module on its stack, and
    /// where it is said; it goes on running afterwards.
    #[test]
    fn a_stuck_read_names_where_it_is() {
        let (ready, is_ready) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            begin();
            phase(|| Phase::Submenu("Open with".into()));
            ready.send(()).unwrap();
            // Waits in ntdll, called from this test's code.
            let _ = released.recv_timeout(Duration::from_secs(10));
            end();
        });
        is_ready.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let stuck = whole_read_stuck().expect("a read is under way");
        assert_eq!(stuck.phase, "filling \"Open with\"");
        assert!(
            !stuck
                .modules
                .iter()
                .any(|m| m.eq_ignore_ascii_case("ntdll.dll")),
            "the ones every read goes through are left out: {:?}",
            stuck.modules
        );
        let id = BUSY.lock().as_ref().unwrap().thread;
        let all = stack_modules(id).unwrap();
        let exe = std::env::current_exe().unwrap();
        let exe = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            all.iter().any(|m| m.eq_ignore_ascii_case(&exe)),
            "the test's own code is on the stack: {all:?}"
        );
        assert!(
            all.iter().any(|m| m.eq_ignore_ascii_case("ntdll.dll")),
            "and the call it waits in: {all:?}"
        );
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(
            whole_read_stuck().is_none(),
            "nothing under way once it ended"
        );
    }
}
