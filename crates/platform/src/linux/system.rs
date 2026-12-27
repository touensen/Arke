// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The small services Arke asks of the system: how kindly its threads and process treat the CPU
//! and disk, its memory use, the power and network state that decide whether background work
//! runs, a crash hook, the desktop's input and accent settings, and legacy text encodings.

use std::ffi::{CStr, OsString};
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedValue, Value};

use crate::types::ResourceCounts;

// ─── Priorities

/// `ioprio_set`'s "who" for one thread (a task id); 0 is the calling one.
const IOPRIO_WHO_PROCESS: libc::c_long = 1;
/// The class sits above this many bits of an I/O priority; the level is in the bits below.
const IOPRIO_CLASS_SHIFT: u32 = 13;
/// I/O priority classes: best effort (with levels 0 highest to 7 lowest), and idle (the disk
/// serves it only when nothing else wants it).
const IOPRIO_CLASS_BE: u32 = 2;
const IOPRIO_CLASS_IDLE: u32 = 3;

/// An I/O priority value: `class` and `level`.
const fn ioprio_value(class: u32, level: u32) -> u32 {
    (class << IOPRIO_CLASS_SHIFT) | level
}

/// Served only while the disk is idle.
const IO_IDLE: u32 = ioprio_value(IOPRIO_CLASS_IDLE, 0);
/// Best effort at its lowest level: still served, after everything else of its class.
const IO_LOW: u32 = ioprio_value(IOPRIO_CLASS_BE, 7);
/// No class: what the kernel does for a thread nobody has set (it follows the nice value).
const IO_DEFAULT: u32 = 0;

/// How much nicer than the rest a thread of background work is.
const WORKER_NICE: i32 = 10;
/// The nicest a thread can be.
const LOWEST_NICE: i32 = 19;
/// How much nicer the whole process is made when it has no window.
const PROCESS_NICE_STEP: i32 = 10;

/// The calling thread's id, as the kernel knows it (the priority calls take that, not a
/// pthread).
fn current_tid() -> u32 {
    // SAFETY: gettid takes no arguments and only reads the caller's id.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    u32::try_from(tid).unwrap_or(0)
}

/// Sets thread `tid`'s I/O priority to `value`. glibc has no wrapper, so the system call is made
/// directly.
fn set_io_priority(tid: u32, value: u32) -> io::Result<()> {
    let who = libc::c_long::from(tid);
    let value = libc::c_long::from(value);
    // SAFETY: ioprio_set takes three integers and no pointers; a wrong one only makes it fail.
    let result = unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, who, value) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Thread `tid`'s I/O priority; `None` when it is gone.
fn io_priority(tid: u32) -> Option<u32> {
    let who = libc::c_long::from(tid);
    // SAFETY: ioprio_get takes two integers and no pointers.
    let result = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, who) };
    u32::try_from(result).ok()
}

/// Sets thread `tid`'s nice value (Linux keeps one per thread, so this changes only that one).
fn set_nice(tid: u32, nice: i32) -> io::Result<()> {
    // SAFETY: setpriority takes three integers and no pointers.
    let result = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The nice value in a `/proc/<pid>/task/<tid>/stat` line (its 19th field). The name in it is in
/// parentheses and may hold spaces and parentheses itself, so the fields are counted from the
/// last one.
fn nice_from_stat(stat: &str) -> Option<i32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the name: state is field 3, nice field 19.
    rest.split_whitespace().nth(16)?.parse().ok()
}

/// Thread `tid`'s nice value.
fn nice_of(tid: u32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).ok()?;
    nice_from_stat(&stat)
}

/// The ids of this process's threads.
fn thread_ids() -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect()
}

/// Whether a thread made nicer can be made normal again: only with the right to lower a nice
/// value, which is `RLIMIT_NICE` (0 by default on most distributions: none) or root.
fn can_restore(limit: u64, base: i32) -> bool {
    // The limit counts as 20 minus the nice value it allows down to.
    limit >= u64::try_from(20 - base).unwrap_or(0)
}

/// Whether this process may lower its threads' nice values again.
fn may_restore_nice(base: i32) -> bool {
    // SAFETY: geteuid takes no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid out parameter for the call.
    let read = unsafe { libc::getrlimit(libc::RLIMIT_NICE, &raw mut limit) };
    read == 0 && can_restore(limit.rlim_cur, base)
}

/// Lowers this thread's I/O and CPU priority so index builds and size scans don't compete for
/// the disk (a spinning one most of all) or the cores with the UI. The thread stays like it.
/// Windows' version does the same: background I/O, lowest CPU priority.
pub fn lower_io_priority() {
    let tid = current_tid();
    if let Err(err) = set_io_priority(tid, IO_IDLE) {
        log::debug!("could not lower I/O priority: {err}");
    }
    if let Err(err) = set_nice(tid, WORKER_NICE) {
        log::debug!("could not lower CPU priority: {err}");
    }
}

/// This thread at background priority: the idle I/O class and the nicest CPU value (Windows'
/// `THREAD_MODE_BACKGROUND_BEGIN`: I/O, memory and CPU priority). The thread stays like it.
pub fn set_thread_background_priority() -> io::Result<()> {
    let tid = current_tid();
    set_io_priority(tid, IO_IDLE)?;
    set_nice(tid, LOWEST_NICE)
}

/// What [`set_process_background`] did, for undoing it: the nice value the threads had and the
/// one it gave them; `None` while the process is not in the background.
static BACKGROUND: Mutex<Option<(i32, i32)>> = Mutex::new(None);

/// Lowers the whole process's priority while it has no window, or gives it back. Linux keeps
/// priorities per thread, so each thread the process has is set (a thread started in between
/// inherits its parent's). Windows' version lowers the memory priority and turns on EcoQoS (the
/// efficiency cores), which have no counterpart here; this one makes the threads nicer
/// (+10) and their I/O best-effort at its lowest level.
///
/// Going back needs the right to lower a nice value, which an ordinary user often doesn't have
/// (`RLIMIT_NICE`): then the CPU priority is left alone in both directions, and only the I/O
/// class (which anyone may set either way) changes.
pub fn set_process_background(background: bool) {
    let mut state = BACKGROUND.lock();
    if background == state.is_some() {
        return;
    }
    if background {
        let base = nice_of(std::process::id()).unwrap_or(0);
        let target = (base + PROCESS_NICE_STEP).min(LOWEST_NICE);
        let nicer = may_restore_nice(base) && target != base;
        for tid in thread_ids() {
            // Not over a thread that has been set further down.
            if io_priority(tid).is_some_and(|v| v >> IOPRIO_CLASS_SHIFT != IOPRIO_CLASS_IDLE) {
                let _ = set_io_priority(tid, IO_LOW);
            }
            if nicer && nice_of(tid) == Some(base) {
                let _ = set_nice(tid, target);
            }
        }
        *state = Some((base, if nicer { target } else { base }));
    } else if let Some((base, target)) = state.take() {
        for tid in thread_ids() {
            // Only what was set here: a thread another part of Arke lowered stays lowered.
            if io_priority(tid) == Some(IO_LOW) {
                let _ = set_io_priority(tid, IO_DEFAULT);
            }
            if target != base && nice_of(tid) == Some(target) {
                let _ = set_nice(tid, base);
            }
        }
    }
}

// ─── Memory

/// What `/proc/self/status` says about memory, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Status {
    /// `VmHWM`: the most physical memory the process has had.
    peak_rss: u64,
    /// `VmRSS`: the physical memory it has now.
    rss: u64,
    /// `RssAnon` and `VmSwap`: the memory only it uses, in RAM or swapped out.
    private: u64,
}

/// The memory lines of a `/proc/<pid>/status` text; `None` without `VmRSS` (a kernel thread).
fn parse_status(text: &str) -> Option<Status> {
    const KEYS: [&str; 4] = ["VmRSS", "VmHWM", "RssAnon", "VmSwap"];
    let mut found = [None; 4];
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if let Some(at) = KEYS.iter().position(|k| *k == key) {
            let kib: u64 = value.split_whitespace().next()?.parse().ok()?;
            found[at] = Some(kib.saturating_mul(1024));
        }
    }
    let rss = found[0]?;
    Some(Status {
        peak_rss: found[1].unwrap_or(rss).max(rss),
        rss,
        // Kernels before 4.5 don't tell the anonymous part: all of it is counted.
        private: found[2].unwrap_or(rss) + found[3].unwrap_or(0),
    })
}

/// This process's memory in bytes, as Windows' counterpart answers: its peak resident set,
/// resident set, peak private memory and private memory (what only it uses: anonymous memory,
/// swapped out or not). Linux doesn't keep a peak of the private memory: it is the highest
/// value seen at the calls so far.
pub fn memory_use() -> Option<(u64, u64, u64, u64)> {
    static PEAK_PRIVATE: AtomicU64 = AtomicU64::new(0);
    let status = parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)?;
    let peak = PEAK_PRIVATE
        .fetch_max(status.private, Ordering::Relaxed)
        .max(status.private);
    Some((status.peak_rss, status.rss, peak, status.private))
}

/// The `Threads:` line of a `/proc/<pid>/status` text.
fn parse_threads(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|line| line.strip_prefix("Threads:"))?
        .trim()
        .parse()
        .ok()
}

/// How many file descriptors and threads this process holds. There are no GDI or USER objects.
pub fn resource_counts() -> ResourceCounts {
    ResourceCounts {
        handles: std::fs::read_dir("/proc/self/fd")
            .ok()
            .and_then(|fds| u32::try_from(fds.count()).ok()),
        gdi: None,
        user: None,
        threads: std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|text| parse_threads(&text)),
    }
}

/// The two numbers of `/proc/meminfo` that tell whether memory is short, in KiB: `MemTotal` and
/// `MemAvailable`.
fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let kib = || value.split_whitespace().next()?.parse::<u64>().ok();
        match key {
            "MemTotal" => total = kib(),
            "MemAvailable" => available = kib(),
            _ => {}
        }
    }
    Some((total?, available?))
}

/// Whether so little memory is left (below 4 % of it, or 256 MiB) that heavy background work
/// should wait, as Windows' low-memory notification says.
fn memory_low(total_kib: u64, available_kib: u64) -> bool {
    total_kib > 0 && (available_kib < total_kib / 25 || available_kib < 256 * 1024)
}

// ─── Power and network

/// Whether the battery counts as low: the level at which Windows turns battery saver on by
/// itself.
const LOW_BATTERY_PERCENT: f64 = 20.0;

/// Whether the system asks programs to save energy: the power-saver profile is chosen, or the
/// computer runs on a battery at or below [`LOW_BATTERY_PERCENT`]. Windows' counterpart is its
/// battery saver, which comes on in these two cases too.
fn saving_energy_for(profile: Option<&str>, on_battery: bool, percentage: Option<f64>) -> bool {
    profile == Some("power-saver")
        || (on_battery && percentage.is_some_and(|p| p <= LOW_BATTERY_PERCENT))
}

/// A value of a bus property, `None` when the service or the property isn't there.
fn bus_property(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> Option<OwnedValue> {
    let reply = bus
        .call_method(
            Some(service),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface, name),
        )
        .ok()?;
    let value = reply.body().deserialize::<OwnedValue>().ok()?;
    Some(value)
}

/// `value` without the variants it may be wrapped in.
fn plain<'a, 'b>(mut value: &'a Value<'b>) -> &'a Value<'b> {
    while let Value::Value(inner) = value {
        value = &**inner;
    }
    value
}

fn as_bool(value: &Value<'_>) -> Option<bool> {
    match plain(value) {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn as_f64(value: &Value<'_>) -> Option<f64> {
    match plain(value) {
        Value::F64(f) => Some(*f),
        _ => None,
    }
}

fn as_i32(value: &Value<'_>) -> Option<i32> {
    match plain(value) {
        Value::I32(i) => Some(*i),
        Value::U32(u) => i32::try_from(*u).ok(),
        _ => None,
    }
}

fn as_text(value: &Value<'_>) -> Option<String> {
    match plain(value) {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Asks the system bus whether the system wants energy saved. Not for the UI thread.
fn read_saving_energy() -> bool {
    let Ok(bus) = Connection::system() else {
        return false;
    };
    // power-profiles-daemon, under its own name and (version 0.20 on) UPower's.
    let profile = bus_property(
        &bus,
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
        "ActiveProfile",
    )
    .or_else(|| {
        bus_property(
            &bus,
            "org.freedesktop.UPower.PowerProfiles",
            "/org/freedesktop/UPower/PowerProfiles",
            "org.freedesktop.UPower.PowerProfiles",
            "ActiveProfile",
        )
    })
    .and_then(|v| as_text(&v));
    let on_battery = bus_property(
        &bus,
        "org.freedesktop.UPower",
        "/org/freedesktop/UPower",
        "org.freedesktop.UPower",
        "OnBattery",
    )
    .and_then(|v| as_bool(&v))
    .unwrap_or(false);
    let percentage = on_battery
        .then(|| {
            bus_property(
                &bus,
                "org.freedesktop.UPower",
                "/org/freedesktop/UPower/devices/DisplayDevice",
                "org.freedesktop.UPower.Device",
                "Percentage",
            )
        })
        .flatten()
        .and_then(|v| as_f64(&v));
    saving_energy_for(profile.as_deref(), on_battery, percentage)
}

/// Whether the system wants energy saved, asked at most every half minute.
fn saving_energy() -> bool {
    /// When it was asked, and the answer.
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock();
    if let Some((at, answer)) = *last
        && at.elapsed() < Duration::from_secs(30)
    {
        return answer;
    }
    let answer = read_saving_energy();
    *last = Some((Instant::now(), answer));
    answer
}

/// Whether heavy background work (rebuilding the search index) is OK now: memory isn't short and
/// the system isn't saving energy. As on Windows, which checks its low-memory notification and
/// battery saver; here `/proc/meminfo` and the power profile and battery over the system bus.
/// Called from a background thread (it may ask the bus).
pub fn background_work_ok() -> bool {
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| parse_meminfo(&text));
    if memory.is_some_and(|(total, available)| memory_low(total, available)) {
        return false;
    }
    !saving_energy()
}

/// Whether a NetworkManager `Metered` value is "yes" (1) or "guess yes" (3).
const fn metered_value(value: u32) -> bool {
    matches!(value, 1 | 3)
}

/// Whether NetworkManager says the connection costs by the byte. False without NetworkManager.
/// Asks the system bus: not for the UI thread.
pub fn connection_metered() -> bool {
    let Ok(bus) = Connection::system() else {
        return false;
    };
    bus_property(
        &bus,
        "org.freedesktop.NetworkManager",
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
        "Metered",
    )
    .and_then(|v| as_i32(&v))
    .and_then(|v| u32::try_from(v).ok())
    .is_some_and(metered_value)
}

/// Whether the system is shutting down or restarting, as logind's `PrepareForShutdown` signal
/// said (it is sent before the sessions are ended). The first call starts a thread that follows
/// the signal; until it is subscribed, the answer is no.
pub fn shutting_down() -> bool {
    static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
    static WATCHING: OnceLock<()> = OnceLock::new();
    WATCHING.get_or_init(|| {
        let started = std::thread::Builder::new()
            .name("logind-watch".into())
            .spawn(|| follow_shutdown(&SHUTTING_DOWN));
        if let Err(err) = started {
            log::warn!("cannot follow logind's shutdown signal: {err}");
        }
    });
    SHUTTING_DOWN.load(Ordering::Relaxed)
}

/// Sets `flag` by logind's `PrepareForShutdown` signals, for as long as the bus answers.
fn follow_shutdown(flag: &AtomicBool) {
    let Ok(bus) = Connection::system() else {
        return;
    };
    let proxy = zbus::blocking::Proxy::new(
        &bus,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    );
    let Ok(signals) = proxy.and_then(|p| p.receive_signal("PrepareForShutdown")) else {
        log::info!("no logind to tell of a shutdown");
        return;
    };
    for message in signals {
        if let Ok(active) = message.body().deserialize::<bool>() {
            flag.store(active, Ordering::Relaxed);
        }
    }
}

// ─── Crashes

/// What the crash hook calls.
static CRASH_HANDLER: OnceLock<fn(u32, usize, &str)> = OnceLock::new();
/// The write end of the pipe a crashing thread tells the watcher thread through, and the read end
/// of the one the watcher answers on.
static TRIGGER_WRITE: AtomicI32 = AtomicI32::new(-1);
static ACK_READ: AtomicI32 = AtomicI32::new(-1);
/// Set by the first thread that crashes.
static CRASHING: AtomicBool = AtomicBool::new(false);
/// The signals that are crashes, and the handlers and flags they had before ours (to hand the
/// signal on to them: Rust's own handler reports a stack overflow).
const CRASH_SIGNALS: [libc::c_int; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
];
static OLD_HANDLER: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
static OLD_FLAGS: [AtomicI32; 5] = [const { AtomicI32::new(0) }; 5];
/// How long a crashing thread waits for the watcher to write the report, in milliseconds. A
/// watcher that can't (it needs a lock the crashed thread held) must not keep the process alive.
const CRASH_WAIT_MS: libc::c_int = 3000;

/// Calls `handler` when a crash is about to end the process, with the signal's number (11 for a
/// segmentation fault; Windows gives its exception code), the address of the instruction that
/// faulted (where known, else the address it touched) and the file it is in with its offset there
/// (`path+0xOFFSET`), as Windows' version does. The process then ends as it would have.
///
/// A signal handler may only do what is async-signal-safe, which the app's handler (it logs and
/// flushes through channels) is not. So the handler here does only that: it writes the numbers to
/// a pipe and waits (at most three seconds) for an answer, and a thread of its own, started here,
/// reads them, finds the module and calls `handler`. The thread name in the report is that
/// thread's, not the crashed one's. Afterwards the signal goes on to the handler there was before
/// (Rust's, for a stack overflow, else the system's), which ends the process.
pub fn on_crash(handler: fn(u32, usize, &str)) {
    if CRASH_HANDLER.set(handler).is_err() {
        return;
    }
    let mut trigger = [-1; 2];
    let mut ack = [-1; 2];
    for ends in [&mut trigger, &mut ack] {
        // SAFETY: `ends` is two ints, as pipe2 writes.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            log::warn!("no crash hook: {}", io::Error::last_os_error());
            return;
        }
    }
    let (trigger_read, ack_write) = (trigger[0], ack[1]);
    let started = std::thread::Builder::new()
        .name("crash-watch".into())
        .spawn(move || watch_crashes(trigger_read, ack_write, handler));
    if let Err(err) = started {
        log::warn!("no crash hook: {err}");
        return;
    }
    TRIGGER_WRITE.store(trigger[1], Ordering::Release);
    ACK_READ.store(ack[0], Ordering::Release);
    for (at, signal) in CRASH_SIGNALS.iter().enumerate() {
        install_crash_signal(at, *signal);
    }
}

/// Takes `signal`, remembering what handled it before.
fn install_crash_signal(at: usize, signal: libc::c_int) {
    let handler: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) = on_signal;
    // SAFETY: sigaction is plain data that all zeros is a valid value of.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler as usize;
    // On the alternative stack Rust gives each thread, as a stack overflow leaves no other.
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    // SAFETY: the mask is a valid out parameter.
    unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
    // SAFETY: as above.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: both structures are valid, and the handler has the signature SA_SIGINFO means.
    if unsafe { libc::sigaction(signal, &raw const action, &raw mut old) } != 0 {
        log::warn!(
            "cannot take signal {signal}: {}",
            io::Error::last_os_error()
        );
        return;
    }
    OLD_HANDLER[at].store(old.sa_sigaction, Ordering::Release);
    OLD_FLAGS[at].store(old.sa_flags, Ordering::Release);
}

/// The handler of the crash signals. Only async-signal-safe calls: atomics, `write`, `poll` and
/// `sigaction`; nothing allocates or locks.
extern "C" fn on_signal(
    signal: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    // SAFETY: __errno_location takes nothing and returns the calling thread's errno slot.
    let errno_at = unsafe { libc::__errno_location() };
    // SAFETY: the slot is the calling thread's own and valid for its lifetime.
    let errno = unsafe { *errno_at };
    if CRASHING.swap(true, Ordering::AcqRel) {
        // Another thread is being reported: let it finish before the process ends.
        wait_for_ack();
    } else {
        let words = [
            usize::try_from(signal).unwrap_or(0),
            fault_address(info),
            program_counter(context),
        ];
        tell_watcher(&words);
        wait_for_ack();
    }
    restore_signal(signal);
    // SAFETY: the same slot as above, written back before the interrupted code resumes.
    unsafe { *errno_at = errno };
}

/// The address the faulting instruction touched.
fn fault_address(info: *mut libc::siginfo_t) -> usize {
    // SAFETY: the kernel passes a valid siginfo_t; null becomes None.
    let Some(info) = (unsafe { info.as_ref() }) else {
        return 0;
    };
    // SAFETY: reads a field of the siginfo_t, meaningful for the fault signals, harmless else.
    let address = unsafe { info.si_addr() };
    address.addr()
}

/// The address of the instruction that was running, 0 where this isn't known for the CPU.
#[cfg(target_arch = "x86_64")]
fn program_counter(context: *mut libc::c_void) -> usize {
    // SAFETY: the kernel passes a valid ucontext_t; null becomes None.
    let Some(context) = (unsafe { context.cast::<libc::ucontext_t>().as_ref() }) else {
        return 0;
    };
    let at = usize::try_from(libc::REG_RIP).unwrap_or(0);
    let rip = context.uc_mcontext.gregs.get(at).copied().unwrap_or(0);
    usize::try_from(rip).unwrap_or(0)
}

/// The address of the instruction that was running, 0 where this isn't known for the CPU.
#[cfg(target_arch = "aarch64")]
fn program_counter(context: *mut libc::c_void) -> usize {
    // SAFETY: the kernel passes a valid ucontext_t; null becomes None.
    let Some(context) = (unsafe { context.cast::<libc::ucontext_t>().as_ref() }) else {
        return 0;
    };
    usize::try_from(context.uc_mcontext.pc).unwrap_or(0)
}

/// The address of the instruction that was running, 0 where this isn't known for the CPU.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn program_counter(_context: *mut libc::c_void) -> usize {
    0
}

/// Writes `words` to the watcher; one write of this size is never split.
fn tell_watcher(words: &[usize; 3]) {
    let fd = TRIGGER_WRITE.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    // SAFETY: write reads `size_of_val(words)` bytes from `words`, which outlives the call.
    unsafe { libc::write(fd, words.as_ptr().cast(), size_of_val(words)) };
}

/// Waits until the watcher has answered, but no longer than [`CRASH_WAIT_MS`].
fn wait_for_ack() {
    let fd = ACK_READ.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd; poll only reads and writes it.
    unsafe { libc::poll(&raw mut poll, 1, CRASH_WAIT_MS) };
}

/// Gives `signal` back to what handled it before ours.
fn restore_signal(signal: libc::c_int) {
    let Some(at) = CRASH_SIGNALS.iter().position(|s| *s == signal) else {
        return;
    };
    // SAFETY: sigaction is plain data that all zeros is a valid value of.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = OLD_HANDLER[at].load(Ordering::Acquire);
    action.sa_flags = OLD_FLAGS[at].load(Ordering::Acquire);
    // SAFETY: the mask is a valid out parameter.
    unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
    // SAFETY: the structure is valid, and holds a handler or action that was installed before.
    unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) };
}

/// The thread that reports crashes: reads what the signal handler wrote, calls `handler`, and
/// answers so the crashed thread goes on.
fn watch_crashes(trigger_read: libc::c_int, ack_write: libc::c_int, handler: fn(u32, usize, &str)) {
    loop {
        let mut words = [0usize; 3];
        // SAFETY: read writes at most `size_of_val(&words)` bytes into `words`.
        let read =
            unsafe { libc::read(trigger_read, words.as_mut_ptr().cast(), size_of_val(&words)) };
        if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if usize::try_from(read) != Ok(size_of_val(&words)) {
            return;
        }
        let [signal, fault, pc] = words;
        let address = if pc == 0 { fault } else { pc };
        handler(
            u32::try_from(signal).unwrap_or(0),
            address,
            &module_at(address),
        );
        let byte = 1u8;
        // SAFETY: writes one byte from a live local.
        unsafe { libc::write(ack_write, (&raw const byte).cast(), 1) };
    }
}

/// The file (executable or library) holding `address` and the offset of `address` in it, as
/// `path+0xOFFSET`; `?` when it is in none.
fn module_at(address: usize) -> String {
    // SAFETY: Dl_info is plain data that all zeros is a valid value of.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: dladdr only looks the address up (it isn't read from); `info` is a valid out
    // parameter.
    let found = unsafe { libc::dladdr(address as *const libc::c_void, &raw mut info) };
    if found == 0 || info.dli_fname.is_null() {
        return "?".into();
    }
    // SAFETY: dli_fname is a NUL-terminated string that lives as long as the object is loaded.
    let name = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
    format!("{name}+0x{:X}", address.wrapping_sub(info.dli_fbase.addr()))
}

// ─── The desktop's input and accent settings

/// The double-click time when the desktop doesn't say: what GNOME and KDE both ship.
const DEFAULT_DOUBLE_CLICK_MS: u32 = 400;
/// How long the pointer rests before it counts as hovering. No desktop on Linux has a setting
/// for it (Windows' is Mouse settings), so it is fixed.
const MOUSE_HOVER_MS: u64 = 500;
/// How long a read of the settings is kept.
const SETTINGS_TTL_SECS: u64 = 30;

/// The double-click time as last read, in milliseconds; 0 until read.
static DOUBLE_CLICK_MS: AtomicU32 = AtomicU32::new(0);
/// The accent as last read, as 0xRRGGBB; -1 for none.
static ACCENT: AtomicI64 = AtomicI64::new(-1);
/// When the settings were read last, in seconds since the first call plus one; 0 for never.
static READ_AT: AtomicU64 = AtomicU64::new(0);
/// A read is under way.
static READING: AtomicBool = AtomicBool::new(false);

/// Reads the settings again on a thread of its own when they are older than
/// [`SETTINGS_TTL_SECS`] (or never read): the portal and `gsettings` may be slow, and the
/// answers are asked for on the UI thread.
fn refresh_settings_if_stale() {
    static START: OnceLock<Instant> = OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_secs() + 1;
    let last = READ_AT.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < SETTINGS_TTL_SECS {
        return;
    }
    if READING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("input-settings".into())
        .spawn(move || {
            if let Some(ms) = read_double_click() {
                DOUBLE_CLICK_MS.store(ms, Ordering::Relaxed);
            }
            let accent = read_accent().map_or(-1, i64::from);
            ACCENT.store(accent, Ordering::Relaxed);
            READ_AT.store(now, Ordering::Relaxed);
            READING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        READING.store(false, Ordering::Release);
    }
}

/// The desktop's double-click time (GNOME, Cinnamon and MATE's setting, KDE's
/// `DoubleClickInterval`); 400 ms until it has been read, and when it says nothing. Cheap: the
/// first call starts a read on a thread of its own, and later ones answer what it found.
pub fn double_click_time() -> Duration {
    refresh_settings_if_stale();
    let ms = DOUBLE_CLICK_MS.load(Ordering::Relaxed);
    Duration::from_millis(u64::from(if ms == 0 {
        DEFAULT_DOUBLE_CLICK_MS
    } else {
        ms
    }))
}

/// How long the pointer must rest on an item to select it in single-click mode: 500 ms.
pub fn mouse_hover_time() -> Duration {
    Duration::from_millis(MOUSE_HOVER_MS)
}

/// The desktop's accent color as 0xRRGGBB, from the portal's `accent-color`; `None` when it has
/// none (before it has been read, too: see [`double_click_time`]).
pub fn system_accent() -> Option<u32> {
    refresh_settings_if_stale();
    u32::try_from(ACCENT.load(Ordering::Relaxed)).ok()
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";

/// One setting of the XDG desktop portal, `None` when there is no portal or it doesn't have it.
fn portal_value(bus: &Connection, namespace: &str, key: &str) -> Option<OwnedValue> {
    let call = |method: &str| {
        bus.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SETTINGS),
            method,
            &(namespace, key),
        )
    };
    // `ReadOne` (portal version 2) answers the value; the older `Read` wraps it once more.
    match call("ReadOne") {
        Ok(reply) => reply.body().deserialize::<OwnedValue>().ok(),
        Err(_) => call("Read").ok()?.body().deserialize::<OwnedValue>().ok(),
    }
}

/// The portal's accent color: a structure of three doubles from 0 to 1, or values outside that
/// when the user has chosen none.
fn read_accent() -> Option<u32> {
    let bus = Connection::session().ok()?;
    let value = portal_value(&bus, "org.freedesktop.appearance", "accent-color")?;
    let Value::Structure(rgb) = plain(&value) else {
        return None;
    };
    let channel = |at: usize| rgb.fields().get(at).and_then(as_f64);
    rgb_of_unit(channel(0)?, channel(1)?, channel(2)?)
}

/// Channels from 0 to 1 as 0xRRGGBB; `None` when one is outside that.
fn rgb_of_unit(red: f64, green: f64, blue: f64) -> Option<u32> {
    let byte = |c: f64| {
        (0.0..=1.0).contains(&c).then(|| {
            // Within 0..=255 by the range checked.
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "0 to 255"
            )]
            let b = (c * 255.0).round() as u8;
            b
        })
    };
    Some(u32::from_be_bytes([
        0,
        byte(red)?,
        byte(green)?,
        byte(blue)?,
    ]))
}

/// The double-click time in milliseconds: from KDE's settings on KDE, else from GNOME's (and
/// Cinnamon's, MATE's) through the portal or `gsettings`, else KDE's after all.
fn read_double_click() -> Option<u32> {
    let kde = super::xdg::current_desktops().iter().any(|d| d == "kde");
    if kde && let Some(ms) = kde_double_click() {
        return Some(ms);
    }
    let from_bus = Connection::session().ok().and_then(|bus| {
        portal_value(&bus, "org.gnome.desktop.peripherals.mouse", "double-click")
            .and_then(|v| as_i32(&v))
            .and_then(|v| u32::try_from(v).ok())
            .filter(|ms| sensible_double_click(*ms))
    });
    from_bus
        .or_else(|| {
            [
                ("org.gnome.desktop.peripherals.mouse", "double-click"),
                (
                    "org.cinnamon.settings-daemon.peripherals.mouse",
                    "double-click",
                ),
                ("org.mate.peripherals-mouse", "double-click"),
            ]
            .into_iter()
            .find_map(|(schema, key)| gsettings_number(schema, key))
            .filter(|ms| sensible_double_click(*ms))
        })
        .or_else(|| if kde { None } else { kde_double_click() })
}

/// Whether `ms` is a double-click time somebody would set.
fn sensible_double_click(ms: u32) -> bool {
    (100..=5000).contains(&ms)
}

/// `[section]` `key=` of an INI text (KDE's config files); the last one wins, as KDE reads it.
fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut in_section = false;
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = name == section;
        } else if in_section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            found = Some(v.trim());
        }
    }
    found
}

/// KDE's `DoubleClickInterval`, from `kdeglobals`.
fn kde_double_click() -> Option<u32> {
    super::xdg::config_dirs().iter().find_map(|dir| {
        let text = std::fs::read_to_string(dir.join("kdeglobals")).ok()?;
        ini_value(&text, "KDE", "DoubleClickInterval")?
            .parse()
            .ok()
            .filter(|ms| sensible_double_click(*ms))
    })
}

/// The number `gsettings get` prints for a key (`400`, or `uint32 400`); `None` when there is
/// no `gsettings`, or no such key.
fn gsettings_number(schema: &str, key: &str) -> Option<u32> {
    use std::process::{Command, Stdio};
    let output = Command::new("gsettings")
        .args(["get", schema, key])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .last()?
        .parse()
        .ok()
}

// ─── Text in other encodings and command lines

/// The character set a locale names (`zh_TW.Big5` gives `Big5`): from `LC_ALL`, else `LC_CTYPE`,
/// else `LANG`, the first of them that is set.
fn locale_charset(vars: [Option<String>; 3]) -> Option<String> {
    let locale = vars.into_iter().flatten().find(|v| !v.is_empty())?;
    let (_, rest) = locale.split_once('.')?;
    let charset = rest.split('@').next().unwrap_or_default();
    (!charset.is_empty()).then(|| charset.to_owned())
}

/// The encoding for a character set name from a locale (`Big5`, `eucJP`, `ISO-8859-1`); `None`
/// for UTF-8 and for names this doesn't know.
fn encoding_of(charset: &str) -> Option<&'static encoding_rs::Encoding> {
    let label = charset.to_ascii_lowercase();
    // `eucJP` and `eucKR` are written without the dash locales use.
    let dashed = label
        .strip_prefix("euc")
        .filter(|rest| !rest.starts_with('-'))
        .map(|rest| format!("euc-{rest}"));
    let found = encoding_rs::Encoding::for_label(label.as_bytes())
        .or_else(|| dashed.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes())))?;
    (found != encoding_rs::UTF_8).then_some(found)
}

/// The encoding the user's locale uses, when it isn't UTF-8.
pub fn locale_encoding() -> Option<&'static encoding_rs::Encoding> {
    static ENCODING: OnceLock<Option<&'static encoding_rs::Encoding>> = OnceLock::new();
    *ENCODING.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        locale_charset([var("LC_ALL"), var("LC_CTYPE"), var("LANG")])
            .and_then(|charset| encoding_of(&charset))
    })
}

/// `bytes` as text: UTF-8 when they are, else in the character set of the user's locale when it
/// isn't UTF-8 (Big5, EUC-JP, GBK...; the locale is read from the environment, since the process
/// never calls `setlocale` and `nl_langinfo` would answer for the "C" locale), else UTF-8 with
/// what isn't replaced. Windows decodes with the ANSI code page, which is the same idea.
pub fn decode_ansi(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    match locale_encoding() {
        Some(encoding) => encoding.decode_without_bom_handling(bytes).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// A command line split into words as a POSIX shell does (quotes and backslashes undone); `None`
/// when a quote doesn't close.
pub fn split_command(line: &str) -> Option<Vec<OsString>> {
    super::file_actions::shell_words(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_priorities_put_the_class_above_the_level() {
        assert_eq!(IO_IDLE, 3 << 13);
        assert_eq!(IO_LOW, (2 << 13) | 7);
        assert_eq!(IO_DEFAULT, 0);
    }

    #[test]
    fn nice_is_the_nineteenth_field_after_a_name_with_parentheses() {
        let stat =
            "123 (my (odd) name) S 1 123 123 0 -1 4194560 100 0 0 0 1 2 0 0 20 10 4 0 555 1 2 3";
        assert_eq!(nice_from_stat(stat), Some(10));
        assert_eq!(nice_from_stat("garbage"), None);
        assert_eq!(nice_from_stat("1 (x) S 1"), None);
    }

    #[test]
    fn a_nice_value_comes_back_only_with_the_right_to_lower_it() {
        assert!(!can_restore(0, 0), "the usual limit of 0 allows none");
        assert!(can_restore(20, 0));
        assert!(can_restore(30, 5));
        assert!(!can_restore(10, 0));
    }

    #[test]
    fn memory_lines_are_read_in_bytes() {
        let text = "Name:\tarke\nVmPeak:\t 999 kB\nVmHWM:\t  2000 kB\nVmRSS:\t  1500 kB\n\
                    RssAnon:\t  1000 kB\nRssFile:\t 400 kB\nVmSwap:\t   100 kB\n";
        assert_eq!(
            parse_status(text),
            Some(Status {
                peak_rss: 2000 * 1024,
                rss: 1500 * 1024,
                private: 1100 * 1024,
            })
        );
        // Without the anonymous part: all of the resident set counts.
        assert_eq!(
            parse_status("VmRSS: 10 kB\n").map(|s| (s.peak_rss, s.private)),
            Some((10 * 1024, 10 * 1024))
        );
        assert_eq!(parse_status("Name: kthreadd\n"), None);
    }

    #[test]
    fn the_thread_count_is_the_threads_line() {
        assert_eq!(
            parse_threads("Name:\tarke\nThreads:\t42\nVmRSS: 10 kB\n"),
            Some(42)
        );
        assert_eq!(parse_threads("Name:\tarke\n"), None);
    }

    #[test]
    fn memory_is_short_below_four_percent_or_256_mib() {
        let gib = 1024 * 1024;
        assert!(!memory_low(16 * gib, 8 * gib));
        assert!(memory_low(16 * gib, gib / 2));
        assert!(memory_low(2 * gib, 200 * 1024), "under 256 MiB");
        assert!(!memory_low(2 * gib, 300 * 1024));
        assert!(!memory_low(0, 0), "no total: nothing known");
    }

    #[test]
    fn meminfo_gives_total_and_available() {
        let text = "MemTotal:       16000 kB\nMemFree:  100 kB\nMemAvailable:    9000 kB\n";
        assert_eq!(parse_meminfo(text), Some((16000, 9000)));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn energy_is_saved_in_power_saver_or_on_a_low_battery() {
        assert!(saving_energy_for(Some("power-saver"), false, None));
        assert!(!saving_energy_for(Some("balanced"), false, None));
        assert!(saving_energy_for(Some("balanced"), true, Some(15.0)));
        assert!(!saving_energy_for(None, true, Some(80.0)));
        assert!(!saving_energy_for(None, false, Some(5.0)), "plugged in");
        assert!(!saving_energy_for(None, true, None), "level unknown");
    }

    #[test]
    fn networkmanager_metered_yes_and_guess_yes_count() {
        for (value, metered) in [(0, false), (1, true), (2, false), (3, true), (4, false)] {
            assert_eq!(metered_value(value), metered, "{value}");
        }
    }

    #[test]
    fn accents_are_bytes_of_unit_channels() {
        assert_eq!(rgb_of_unit(1.0, 0.0, 0.5), Some(0x00FF_0080));
        assert_eq!(rgb_of_unit(0.208, 0.518, 0.894), Some(0x0035_84E4));
        assert_eq!(rgb_of_unit(-1.0, -1.0, -1.0), None, "none chosen");
        assert_eq!(rgb_of_unit(0.0, 2.0, 0.0), None);
    }

    #[test]
    fn kde_settings_are_read_by_section_and_key() {
        let text = "[General]\nDoubleClickInterval=999\n\n[KDE]\nSingleClick=false\n\
                    DoubleClickInterval = 350\n";
        assert_eq!(ini_value(text, "KDE", "DoubleClickInterval"), Some("350"));
        assert_eq!(ini_value(text, "KDE", "Missing"), None);
        assert_eq!(ini_value(text, "Nope", "SingleClick"), None);
    }

    #[test]
    fn double_click_times_are_sensible_or_ignored() {
        assert!(sensible_double_click(400));
        assert!(!sensible_double_click(0));
        assert!(!sensible_double_click(60_000));
    }

    #[test]
    fn locales_name_their_character_set() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            locale_charset([None, None, some("zh_TW.Big5")]),
            some("Big5")
        );
        assert_eq!(
            locale_charset([some("de_DE.ISO-8859-1@euro"), None, some("en_US.UTF-8")]),
            some("ISO-8859-1")
        );
        assert_eq!(
            locale_charset([some(""), some("ja_JP.eucJP"), None]),
            some("eucJP")
        );
        assert_eq!(locale_charset([None, None, some("C")]), None);
        assert_eq!(locale_charset([None, None, None]), None);
    }

    #[test]
    fn character_sets_find_their_encoding() {
        assert_eq!(encoding_of("Big5"), Some(encoding_rs::BIG5));
        assert_eq!(encoding_of("eucJP"), Some(encoding_rs::EUC_JP));
        assert_eq!(encoding_of("EUC-KR"), Some(encoding_rs::EUC_KR));
        assert_eq!(encoding_of("GBK"), Some(encoding_rs::GBK));
        assert_eq!(encoding_of("UTF-8"), None);
        assert_eq!(encoding_of("utf8"), None);
        assert_eq!(encoding_of("nonsense"), None);
    }

    #[test]
    fn text_that_is_utf8_stays_as_it_is() {
        assert_eq!(decode_ansi("文件.txt".as_bytes()), "文件.txt");
        assert_eq!(decode_ansi(b""), "");
    }

    #[test]
    fn a_big5_name_decodes_with_its_encoding() {
        let (bytes, _, _) = encoding_rs::BIG5.encode("文件");
        let text = encoding_rs::BIG5.decode_without_bom_handling(&bytes).0;
        assert_eq!(text, "文件");
    }

    #[test]
    fn command_lines_split_like_a_shell() {
        let words = split_command(r#"code "my dir/a b" 'c d' e\ f"#).unwrap();
        let words: Vec<_> = words.iter().map(|w| w.to_str().unwrap()).collect();
        assert_eq!(words, ["code", "my dir/a b", "c d", "e f"]);
        assert!(split_command("echo 'open").is_none());
    }
}
