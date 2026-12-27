// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Win+E where Windows no longer asks the registration (#34).
//!
//! "Win+E opens Arke too" registers Arke for the `opennewwindow` verb of
//! `{52205fd8-...}` (`folder_handler.rs`). Since late 2026 Windows rolls out a "direct launch"
//! path for Win+E: `explorer.exe` hands the key straight to a window File Explorer registered in
//! `HKCU\...\Explorer\SessionInfo\<session>\DirectLaunchHandlers` (`microsoft.windows.explorer`)
//! and never looks at the verb, so the registration is in place but File Explorer opens anyway.
//!
//! Only on those PCs, and only while Arke keeps running in the background, a low-level keyboard
//! hook takes Win+E before Explorer sees it and opens an Arke window instead. Nothing flashes:
//! Explorer never gets the key. Other programs' keyboard hooks still see it, only see it, so a
//! launcher that opens on the Windows key alone knows it wasn't alone (`answer`, #1143); the
//! Start menu gets an unassigned key instead (`mask_start_menu`). The hook acts on nothing but
//! the E key while a Windows key is held; every other key goes straight on, and what is typed is
//! never recorded. A Windows key counts as held when Windows says so, or when the hook itself saw
//! it go down a moment ago with no other key since: on one PC the hook got the Windows key and File Explorer opened, yet no Win+E
//! was recognized (`win_seen`). It remembers only when a key last reached it, when a Windows key
//! was pressed, and when an E right after one went on to Windows, with Shift, Ctrl or Alt or
//! without, for one log line when File Explorer opens anyway (`Seen`), and what became of the last
//! Win+E it took, for one line with each (`Took`). When Arke
//! isn't running, or the foreground window belongs to an elevated program (Windows doesn't pass its
//! keys to the hook), Win+E does what Windows does by itself. With a game or a tool run as
//! administrator in front, the first Win+E opens File Explorer and the next, with File Explorer in
//! front, opens Arke (#1915); only a hook in a process at that level could take it. The line logged
//! as File Explorer opens says which case it was (`Opened`), from what the hook saw last: a Windows
//! key released that it never saw pressed is such a press.
//!
//! The hook runs on its own thread with a message loop (Windows calls it from there) and does
//! nothing slow: it posts the request to the UI and returns. Windows silently removes a low-level
//! hook that answers later than `LowLevelHooksTimeout` (since Windows 7, and there is no way to ask
//! whether it did), after which every Win+E goes to File Explorer again. So:
//!
//! - The thread is kept responsive while the rest of Arke waits in the background: it opts out of
//!   EcoQoS, which `resident.rs` turns on for the whole process, and runs at time-critical
//!   priority. It sleeps between key events, so this costs nothing.
//! - It installs the hook again (the new one first, then the old one is removed, so no key slips
//!   between them) when a key event reached it late, when it answered a key event late, when File
//!   Explorer opened at Home or This PC while it runs (what a missed Win+E looks like, `refresh`),
//!   and every few minutes as a backstop. Installing a hook is two cheap system calls; nothing
//!   polls. Windows always puts a new hook first in line, so this moves Arke's ahead of hooks other
//!   programs installed since; that changes nothing for them, since they see every key event
//!   either way (`answer`).
//! - Being first in line, Arke's hook passes each key event on to the hooks after it
//!   (`CallNextHookEx`) before it answers, so Windows waits for theirs inside its own: when one of
//!   them is slow (a busy program, or one running as administrator with several hooks, #1410),
//!   Arke's answer is late and Windows may remove Arke's hook for it. The hook times its whole
//!   answer and is installed again when one took too long (`SLOW_BY`).
//!
//! Where no hook runs because Windows doesn't seem to send Win+E straight to File Explorer, a File
//! Explorer opening at Home or This PC while "Win+E opens Arke too" is on logs what the check read
//! (`direct_launch_details`), so a report shows why Win+E went past the registration (#1384).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use arke_core::wide;
use parking_lot::Mutex;
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_ANY, RegGetValueW};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcessId, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SetWindowsHookExW,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};
use windows::core::{Owned, PCWSTR};

use super::reg_watch::{Event, RegistryWatch, Watched};

const VK_E: u16 = 0x45;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
/// Unassigned virtual key: pressing it while Win is down tells the Start menu a shortcut was used,
/// so releasing Win doesn't open Start.
const VK_MASK: u16 = 0xE8;

/// How long a Windows key the hook saw go down counts as held by that alone ([`win_seen`]).
const WIN_SEEN_MS: u32 = 1000;

/// A key event this long after it happened reached the hook late: Windows may have given up on
/// the hook (`LowLevelHooksTimeout` is 300 ms or more on current Windows, at most 1 s), so it is
/// installed again. Below the timeout on purpose: a near miss costs only a reinstall.
const LATE_MS: u32 = 200;
/// No key event reaches a hook this late: Windows removes a hook that keeps it waiting for a few
/// seconds at most. A time stamp further back than this is not lateness but a time stamp from
/// elsewhere (a program that sends keys with a time of 0, which reads as late by the whole time
/// since the PC started), and is not counted.
const LATE_MAX_MS: u32 = 60_000;
/// Installs at most this often for a late key or a request, so a PC so busy that every key is late
/// doesn't reinstall (and log) on every key.
const MIN_GAP_MS: u64 = 10_000;
/// The backstop: installs again this long after the last install, whatever happened. A time,
/// not an event, because Windows says nothing when it removes a hook that answered too slowly,
/// nor when another program puts its own hook ahead of Arke's (#1143, #1384); the events there
/// are (a late key, File Explorer opening at Home) already reinstall at once.
const PERIOD_MS: u64 = 5 * 60 * 1000;

/// Where Windows notes the direct launch handlers of each session, under `HKEY_CURRENT_USER`.
const SESSION_INFO: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo";
/// File Explorer's direct launch handler, a value of a session's `DirectLaunchHandlers`.
const EXPLORER_HANDLER: &str = "microsoft.windows.explorer";

/// This process's session, whose `SessionInfo` subkey [`direct_launch_active`] reads; 0 when it
/// can't be told, and the lookup just misses.
fn session() -> u32 {
    let mut session = 0u32;
    // SAFETY: no arguments; returns this process's ID.
    let pid = unsafe { GetCurrentProcessId() };
    // Ignored: on failure session stays 0.
    // SAFETY: valid out pointer.
    let _ = unsafe { ProcessIdToSessionId(pid, &raw mut session) };
    session
}

/// The `DirectLaunchHandlers` key of session `session` (a `SessionInfo` subkey name).
fn handlers_key(session: &str) -> String {
    format!(r"{SESSION_INFO}\{session}\DirectLaunchHandlers")
}

/// Whether this PC sends Win+E through File Explorer's direct launch path (see the module docs).
/// Read only; the value is rewritten by Windows each time Explorer starts.
pub fn direct_launch_active() -> bool {
    let key = wide(handlers_key(&session().to_string()));
    let value = wide(EXPLORER_HANDLER);
    // SAFETY: both strings are NUL-terminated and outlive the call; no data is read back, only
    // whether the value exists.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_ANY,
            None,
            None,
            None,
        )
    };
    code == ERROR_SUCCESS
}

/// What [`direct_launch_active`] read, for the log and a bug report (#1384): this session, the
/// names of the direct launch handlers registered in it, and any other session whose handlers
/// include File Explorer's. Names only, never their values. Read only, a few registry reads: call
/// it when something is to be logged, not on a timer.
pub fn direct_launch_details() -> String {
    let session = session().to_string();
    let handlers = super::reg_value_names(HKEY_CURRENT_USER, &handlers_key(&session));
    let elsewhere: Vec<String> = super::reg_subkeys(HKEY_CURRENT_USER, SESSION_INFO)
        .into_iter()
        .filter(|other| *other != session)
        .filter(|other| {
            has_explorer(&super::reg_value_names(
                HKEY_CURRENT_USER,
                &handlers_key(other),
            ))
        })
        .collect();
    describe_direct_launch(&session, &handlers, &elsewhere)
}

/// Whether `handlers` (value names of a `DirectLaunchHandlers` key) include File Explorer's.
fn has_explorer(handlers: &[String]) -> bool {
    handlers
        .iter()
        .any(|name| name.eq_ignore_ascii_case(EXPLORER_HANDLER))
}

/// The words of [`direct_launch_details`]: `handlers` are this session's, `elsewhere` the other
/// sessions that have File Explorer's.
pub(crate) fn describe_direct_launch(
    session: &str,
    handlers: &[String],
    elsewhere: &[String],
) -> String {
    let listed = if handlers.is_empty() {
        "none".to_owned()
    } else {
        handlers.join(", ")
    };
    let instead = if elsewhere.is_empty() {
        String::new()
    } else {
        format!(
            "; File Explorer's in session {} instead",
            elsewhere.join(", ")
        )
    };
    format!("session {session}, direct launch handlers: {listed}{instead}")
}

/// What the hook does with one key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Not ours: Windows and the foreground program get it as usual.
    Pass,
    /// Win+E: keep it from Explorer and open Arke.
    Open,
    /// The rest of a Win+E already handled (key repeat, the E release): keep it from Explorer.
    Swallow,
}

/// Follows the Windows keys as the hook sees them, for a PC where Windows doesn't say they are
/// held (#34): whether one counts as held for this event. `at` is when one went down (`now` is the
/// tick count), 0 when none is. Strict on purpose, since a release can go unseen (Win+L, a program
/// above Arke's level coming up) and an E typed later must stay a letter: it counts only for
/// [`WIN_SEEN_MS`], and any other key pressed ends it. A held Windows key repeats, which renews it.
pub(crate) fn win_seen(vk: u16, down: bool, at: &mut u32, now: u32) -> bool {
    match (vk, down) {
        (VK_LWIN | VK_RWIN, true) => *at = now.max(1),
        (VK_LWIN | VK_RWIN, false) => *at = 0,
        // `VK_MASK` is Arke's own, pressed with a Win+E it took.
        (VK_E | VK_MASK, _) | (_, false) => {}
        (_, true) => *at = 0,
    }
    let held = *at != 0 && now.max(1).wrapping_sub(*at) <= WIN_SEEN_MS;
    if vk == VK_E && down && held {
        // Another E with the Windows key still down counts as well.
        *at = now.max(1);
    }
    held
}

/// Decides one key event. `held` answers whether a key was down before this event, `win_seen`
/// whether the hook saw a Windows key go down ([`win_seen`]); `e_taken` remembers that the E press
/// went to Arke, so its repeats and release don't reach Explorer.
pub(crate) fn decide(
    vk: u16,
    down: bool,
    held: impl Fn(u16) -> bool,
    win_seen: bool,
    e_taken: &mut bool,
) -> Verdict {
    if vk != VK_E {
        return Verdict::Pass;
    }
    if !down {
        return if std::mem::take(e_taken) {
            Verdict::Swallow
        } else {
            Verdict::Pass
        };
    }
    if *e_taken {
        return Verdict::Swallow;
    }
    // Plain Win+E only: Win+Shift+E, Ctrl+Win+E and the like belong to other programs.
    let win = win_seen || held(VK_LWIN) || held(VK_RWIN);
    if win && !held(VK_SHIFT) && !held(VK_CONTROL) && !held(VK_MENU) {
        *e_taken = true;
        Verdict::Open
    } else {
        Verdict::Pass
    }
}

/// One key event as Windows hands it to the hook.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyEvent {
    pub(crate) vk: u16,
    pub(crate) down: bool,
    /// Its time stamp, in the milliseconds of `GetTickCount`; another program's key carries
    /// whatever that program gave it.
    pub(crate) time: u32,
    /// Sent by a program, not a keyboard.
    pub(crate) injected: bool,
}

/// What the hook remembers from one key event to the next. It outlives the installed hook:
/// installing it again in the middle of a press changes nothing here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Press {
    /// When a Windows key went down ([`win_seen`]).
    pub(crate) win_at: u32,
    /// The E press went to Arke ([`decide`]).
    pub(crate) e_taken: bool,
}

/// What the hook makes of one key event ([`step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) verdict: Verdict,
    /// How late the event reached the hook, when late enough to install it again ([`late_by`]).
    pub(crate) late: Option<u32>,
    /// A Win+E taken though Windows says no Windows key is held.
    pub(crate) by_seen: bool,
}

/// The whole decision on one key event the hook got at `now` (the tick count), apart from what
/// Windows does with it: `held` answers whether a key was down before this event.
pub(crate) fn step(
    press: &mut Press,
    event: KeyEvent,
    now: u32,
    held: impl Fn(u16) -> bool,
) -> Step {
    // Keys another program sends carry the time stamp it gave them, which says nothing of how
    // late they reached the hook.
    let late = late_by(event.time, now).filter(|_| !event.injected);
    let seen = win_seen(event.vk, event.down, &mut press.win_at, now);
    let verdict = decide(event.vk, event.down, &held, seen, &mut press.e_taken);
    Step {
        verdict,
        late,
        by_seen: verdict == Verdict::Open && !held(VK_LWIN) && !held(VK_RWIN),
    }
}

/// How late a key event reached the hook, when late enough to matter: `event` is the event's
/// time stamp and `now` the tick count when the hook got it, both in the milliseconds of
/// `GetTickCount`, which wrap after 49 days. A time stamp after `now` is not late, nor one more
/// than [`LATE_MAX_MS`] before it.
pub(crate) fn late_by(event: u32, now: u32) -> Option<u32> {
    let delay = now.wrapping_sub(event);
    (LATE_MS..=LATE_MAX_MS).contains(&delay).then_some(delay)
}

/// Why the hook thread installs the hook again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reinstall {
    /// A key event reached the hook late, or the hook answered one late (the hooks after it
    /// included), so Windows may have removed it.
    Late,
    /// File Explorer opened at Home or This PC while the hook ran ([`refresh`]).
    Asked,
    /// The backstop, every `PERIOD_MS`.
    Periodic,
}

/// What the hook thread does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Install the hook again now.
    Reinstall(Reinstall),
    /// Sleep (waking for key events, a request or the stop) for at most this many milliseconds.
    Wait(u32),
}

/// Why a late key event made the hook thread install the hook again, for the log: `late_ms` how
/// late one reached the hook, `slow_ms` how long the hook took to answer one, the hooks after it
/// included; 0 for neither.
pub(crate) fn late_reason(late_ms: u32, slow_ms: u32) -> String {
    let late = (late_ms != 0).then(|| format!("a key event reached it {late_ms} ms late"));
    let slow = (slow_ms != 0).then(|| {
        format!("it took {slow_ms} ms to answer a key event, the keyboard hooks after it included")
    });
    late.into_iter()
        .chain(slow)
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Decides between key events whether to install the hook again: `since_ms` since the last
/// install, `late` when a key event reached it late or was answered late since then, `asked` when
/// [`refresh`] asked.
pub(crate) fn plan(since_ms: u64, late: bool, asked: bool) -> Plan {
    let wait = |ms: u64| Plan::Wait(u32::try_from(ms).unwrap_or(u32::MAX));
    if late || asked {
        return if since_ms >= MIN_GAP_MS {
            Plan::Reinstall(if late {
                Reinstall::Late
            } else {
                Reinstall::Asked
            })
        } else {
            wait(MIN_GAP_MS - since_ms)
        };
    }
    if since_ms >= PERIOD_MS {
        Plan::Reinstall(Reinstall::Periodic)
    } else {
        wait(PERIOD_MS - since_ms)
    }
}

/// Where the hook sends Win+E presses; set while a hook runs.
static TARGET: OnceLock<Mutex<Option<flume::Sender<()>>>> = OnceLock::new();
static E_TAKEN: AtomicBool = AtomicBool::new(false);
/// When the hook saw a Windows key go down; 0 when none is ([`win_seen`]).
static WIN_AT: AtomicU32 = AtomicU32::new(0);
/// A Win+E was taken that only [`win_seen`] knew of: the hook thread logs it after the hook has
/// answered.
static BY_SEEN: AtomicBool = AtomicBool::new(false);
/// The longest delay of a late key event since the hook was last installed; 0 when none was late.
/// Only the time is kept, never which key.
static LATE_BY: AtomicU32 = AtomicU32::new(0);
/// The longest time the hook took to answer a key event since it was last installed, when past
/// [`LATE_MS`]; 0 when none was. Windows waits for the hooks after Arke's inside Arke's answer
/// (`answer`), so a slow one there can get Arke's hook removed. Only the time is kept.
static SLOW_BY: AtomicU32 = AtomicU32::new(0);
/// Whether "Win+E opens Arke too" is on with Arke in the background, hook or not ([`set_wanted`]):
/// with no hook running, [`refresh`] then logs why none runs.
static WANTED: AtomicBool = AtomicBool::new(false);
/// Set by [`refresh`] while a hook runs; its thread installs the hook again when it next wakes.
static REFRESH_ASKED: AtomicBool = AtomicBool::new(false);
/// Wakes the running hook's thread for [`refresh`]; set while a hook runs.
static WAKE: OnceLock<Mutex<Option<Arc<Event>>>> = OnceLock::new();

fn target() -> &'static Mutex<Option<flume::Sender<()>>> {
    TARGET.get_or_init(Mutex::default)
}

fn wake() -> &'static Mutex<Option<Arc<Event>>> {
    WAKE.get_or_init(Mutex::default)
}

/// How recent a key event must be to explain a File Explorer opening at Home or This PC
/// ([`Seen::why_opened`]): File Explorer shows its window well within this after Win+E.
const RECENT_MS: u32 = 3000;

/// When the hook last saw what could be a Win+E, for the one log line [`refresh`] writes: tick
/// counts of `GetTickCount`, 0 for never. Kept in memory only, each overwritten by the next.
struct Seen {
    /// Any key event: when, never which key.
    key: AtomicU32,
    /// A Windows key pressed.
    win: AtomicU32,
    /// A Windows key released.
    win_up: AtomicU32,
    /// A Windows key went down and hasn't been seen released since.
    win_down: AtomicBool,
    /// That release came with no press seen before it: Windows gave the press to a program above
    /// Arke's level, or a keyboard hook before Arke's kept it (#1915).
    win_up_unseen: AtomicBool,
    /// An E with a Windows key held, or within [`WIN_SEEN_MS`] of one being pressed, left to
    /// Windows.
    passed: AtomicU32,
    /// The keys held with that one: 1 Shift, 2 Ctrl, 4 Alt.
    passed_with: AtomicU32,
}

static SEEN: Seen = Seen {
    key: AtomicU32::new(0),
    win: AtomicU32::new(0),
    win_up: AtomicU32::new(0),
    win_down: AtomicBool::new(false),
    win_up_unseen: AtomicBool::new(false),
    passed: AtomicU32::new(0),
    passed_with: AtomicU32::new(0),
};

/// Why File Explorer opened at Home or This PC while the hook ran, as far as what the hook saw in
/// the last [`RECENT_MS`] tells ([`Seen::why_opened`]), for the log (#1915, #1663).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The hook saw a Windows key released but never saw it pressed: the press, and the E with
    /// it, went past the hook. `above`: the program in use before runs above Arke's level.
    PressUnseen { above: bool },
    /// This many milliseconds after a Win+E the hook took and kept from Windows.
    AfterTaken(u32),
    /// After a Win+E with Shift, Ctrl or Alt held, which the hook leaves to Windows.
    LeftToWindows,
    /// The hook saw a Windows key pressed but no E with it.
    NoE,
    /// No Windows key reached the hook.
    NoKey { above: bool },
}

impl Opened {
    /// The words for the log.
    fn describe(self) -> String {
        match self {
            Self::PressUnseen { above: true } => "the hook saw a Windows key released but not \
                 pressed: that Win+E was typed into a program running above Arke's level, whose \
                 keys Windows doesn't pass to Arke's hook"
                .to_owned(),
            Self::PressUnseen { above: false } => "the hook saw a Windows key released but not \
                 pressed: a keyboard hook before Arke's kept the press, or Windows went past the \
                 hooks"
                .to_owned(),
            Self::AfterTaken(ms) => format!(
                "{ms} ms after a Win+E the hook took and kept from Windows: Windows or another \
                 program acted on that Win+E as well"
            ),
            Self::LeftToWindows => {
                "after a Win+E the hook left to Windows (Shift, Ctrl or Alt held)".to_owned()
            }
            Self::NoE => "the hook saw a Windows key pressed but no E after it: a keyboard hook \
                 before Arke's kept the E, or Windows went past the hooks"
                .to_owned(),
            Self::NoKey { above: true } => "no Windows key reached the hook: a program running \
                 above Arke's level was in front, and Windows doesn't pass its keys to Arke's hook"
                .to_owned(),
            Self::NoKey { above: false } => "no Windows key reached the hook: File Explorer was \
                 opened another way (the taskbar, Start), or a keyboard hook before Arke's kept \
                 the keys"
                .to_owned(),
        }
    }
}

impl Seen {
    fn clear(&self) {
        for at in [
            &self.key,
            &self.win,
            &self.win_up,
            &self.passed,
            &self.passed_with,
        ] {
            at.store(0, Ordering::Relaxed);
        }
        self.win_down.store(false, Ordering::Relaxed);
        self.win_up_unseen.store(false, Ordering::Relaxed);
    }

    /// Notes one key event the hook got at `now`.
    fn note(&self, vk: u16, down: bool, verdict: Verdict, held: impl Fn(u16) -> bool, now: u32) {
        let now = now.max(1);
        self.key.store(now, Ordering::Relaxed);
        if vk == VK_LWIN || vk == VK_RWIN {
            if down {
                self.win.store(now, Ordering::Relaxed);
                self.win_down.store(true, Ordering::Relaxed);
            } else {
                let pressed = self.win_down.swap(false, Ordering::Relaxed);
                self.win_up_unseen.store(!pressed, Ordering::Relaxed);
                self.win_up.store(now, Ordering::Relaxed);
            }
            return;
        }
        if !down {
            return;
        }
        let win = self.win.load(Ordering::Relaxed);
        let after_win = win != 0 && now.wrapping_sub(win) <= WIN_SEEN_MS;
        if vk == VK_E && verdict == Verdict::Pass && (after_win || held(VK_LWIN) || held(VK_RWIN)) {
            let with = [(VK_SHIFT, 1), (VK_CONTROL, 2), (VK_MENU, 4)]
                .into_iter()
                .filter(|&(key, _)| held(key))
                .fold(0, |all, (_, bit)| all | bit);
            self.passed_with.store(with, Ordering::Relaxed);
            self.passed.store(now, Ordering::Relaxed);
        }
    }

    /// Why File Explorer opened at Home or This PC at `now` ([`Opened`]): `took` is when the hook
    /// last took a Win+E (0 for never), `above` whether the program in use before runs above
    /// Arke's level. What happened last comes first: a press the hook never saw, typed after one it
    /// took, explains the window rather than the one it took.
    fn why_opened(&self, now: u32, took: u32, above: bool) -> Opened {
        let recent = |at: u32| at != 0 && now.wrapping_sub(at) <= RECENT_MS;
        let win_up = self.win_up.load(Ordering::Relaxed);
        if recent(win_up) && self.win_up_unseen.load(Ordering::Relaxed) {
            return Opened::PressUnseen { above };
        }
        if recent(took) {
            return Opened::AfterTaken(now.wrapping_sub(took));
        }
        if recent(self.passed.load(Ordering::Relaxed)) {
            return Opened::LeftToWindows;
        }
        if recent(self.win.load(Ordering::Relaxed)) {
            return Opened::NoE;
        }
        Opened::NoKey { above }
    }

    /// What was seen, for the log: `last key 80 ms ago, Windows key 200 ms ago, released 90 ms
    /// ago, no Win+E left to Windows`.
    fn describe(&self, now: u32) -> String {
        let ago = |at: &AtomicU32| match at.load(Ordering::Relaxed) {
            0 => "never".to_owned(),
            at => format!("{} ms ago", now.wrapping_sub(at)),
        };
        let released = match self.win_up.load(Ordering::Relaxed) {
            0 => String::new(),
            _ if self.win_up_unseen.load(Ordering::Relaxed) => {
                format!(", released {} with no press seen", ago(&self.win_up))
            }
            _ => format!(", released {}", ago(&self.win_up)),
        };
        let passed = if self.passed.load(Ordering::Relaxed) == 0 {
            "no Win+E left to Windows".to_owned()
        } else {
            let with = self.passed_with.load(Ordering::Relaxed);
            let keys: Vec<&str> = [(1, "Shift"), (2, "Ctrl"), (4, "Alt")]
                .into_iter()
                .filter(|(bit, _)| with & bit != 0)
                .map(|(_, name)| name)
                .collect();
            let held = if keys.is_empty() {
                "no other key"
            } else {
                &keys.join("+")
            };
            format!("Win+E left to Windows {} ({held} held)", ago(&self.passed))
        };
        format!(
            "last key {}, Windows key {}{released}, {passed}",
            ago(&self.key),
            ago(&self.win)
        )
    }
}

/// What became of the last Win+E the hook took, for the log. File Explorer or the Start menu coming
/// up though Arke took the key (#1663, #1599) means that Windows stopped waiting for the hook, that
/// a program whose hook comes after Arke's acted on the key, or that Windows doesn't go by the
/// hooks there; this tells them apart. Kept in memory only, overwritten by the next one.
struct Took {
    /// When, by `GetTickCount`; 0 for never.
    at: AtomicU32,
    /// How long the hook took to answer it, the hooks after it included, in milliseconds.
    ms: AtomicU32,
    /// The bits below.
    how: AtomicU32,
    /// Not logged yet: the hook thread does it after the hook has answered.
    new: AtomicBool,
}

static TOOK: Took = Took {
    at: AtomicU32::new(0),
    ms: AtomicU32::new(0),
    how: AtomicU32::new(0),
    new: AtomicBool::new(false),
};

impl Took {
    /// A hook after Arke's kept the E for itself, so it most likely acts on Win+E.
    const E_KEPT: u32 = 1;
    /// The E came from a program, not a keyboard.
    const E_SENT: u32 = 2;
    /// A program sent the E once more before it was released.
    const E_SENT_AGAIN: u32 = 4;
    /// Windows accepted the key of [`mask_start_menu`].
    const MASK_SENT: u32 = 8;
    /// That key reached the hook, so no hook before Arke's kept it.
    const MASK_SEEN: u32 = 16;
    /// A hook after Arke's kept it, so the Start menu doesn't know of it.
    const MASK_KEPT: u32 = 32;

    /// What one key event adds to `how`: `kept` when a hook after Arke's kept it.
    fn bits(event: KeyEvent, verdict: Verdict, kept: bool) -> u32 {
        let when = |on: bool, bit: u32| if on { bit } else { 0 };
        if event.vk == VK_MASK && event.injected {
            return Self::MASK_SEEN | when(kept, Self::MASK_KEPT);
        }
        match verdict {
            Verdict::Open => when(kept, Self::E_KEPT) | when(event.injected, Self::E_SENT),
            Verdict::Swallow => when(event.down && event.injected, Self::E_SENT_AGAIN),
            Verdict::Pass => 0,
        }
    }

    /// The words for `how` and `ms`: `took Win+E in 0 ms, the keyboard hooks after it let the E go
    /// on, the key that keeps the Start menu closed went through`.
    fn describe(how: u32, ms: u32) -> String {
        let has = |bit: u32| how & bit != 0;
        let sent = if has(Self::E_SENT) {
            " sent by a program"
        } else {
            ""
        };
        let later = if has(Self::E_KEPT) {
            "a keyboard hook after it kept the E"
        } else {
            "the keyboard hooks after it let the E go on"
        };
        let again = if has(Self::E_SENT_AGAIN) {
            ", a program sent the E again"
        } else {
            ""
        };
        let mask = if !has(Self::MASK_SENT) {
            "could not be sent"
        } else if !has(Self::MASK_SEEN) {
            "did not reach it"
        } else if has(Self::MASK_KEPT) {
            "was kept by a keyboard hook after it"
        } else {
            "went through"
        };
        format!(
            "took Win+E{sent} in {ms} ms, {later}{again}, the key that keeps the Start menu closed \
             {mask}"
        )
    }

    /// For [`refresh`]: the last one and how long before `now` it was.
    fn last(&self, now: u32) -> String {
        match self.at.load(Ordering::Relaxed) {
            0 => "no Win+E taken".to_owned(),
            at => format!(
                "{} ms ago it {}",
                now.wrapping_sub(at),
                Self::describe(
                    self.how.load(Ordering::Relaxed),
                    self.ms.load(Ordering::Relaxed)
                )
            ),
        }
    }
}

/// How long Windows waits for a keyboard hook before it goes on without its answer, as set in the
/// registry, for the log; most PCs have it not set.
fn hooks_timeout() -> String {
    const DESKTOP: &str = r"Control Panel\Desktop";
    const VALUE: &str = "LowLevelHooksTimeout";
    super::read_reg_dword(HKEY_CURRENT_USER, DESKTOP, VALUE)
        .map(|ms| ms.to_string())
        .or_else(|| super::read_reg_string(HKEY_CURRENT_USER, DESKTOP, VALUE))
        .map_or_else(
            || format!("{VALUE} not set"),
            |value| format!("{VALUE} {value}"),
        )
}

/// The program in use before File Explorer opened, for [`refresh`] (`takeover.rs`).
pub struct UsedBefore {
    /// It runs above Arke's level (or at one Arke can't read): Windows passes none of the keys
    /// typed into it to Arke's hook.
    pub above: bool,
    /// The words for the log, its file name only when `above`.
    pub text: String,
}

/// Asks the running hook, if there is one, to install itself again. Called when File Explorer
/// opened at Home or This PC while the hook runs: either the user opened it on purpose (the
/// taskbar icon, Start), or Win+E went past a hook Windows removed. Reinstalling is harmless in the
/// first case and repairs the second, so the next Win+E opens Arke. Cheap; from any thread.
///
/// Also logs why the window opened as far as the hook can tell ([`Opened`]), what it had seen by
/// then, what became of the last Win+E it took (`Took`), and `before`: the program in use before
/// and whether it runs above Arke's level, so a report says why Win+E was missed (#34, #1410), went
/// to File Explorer as well (#1663), or never reached the hook (#1915: typed into a game running
/// as administrator, whose keys Windows doesn't pass to a hook of a program below its level). With
/// no hook running while "Win+E opens Arke too" is on ([`set_wanted`]), logs instead what the
/// direct launch check reads now (#1384): if that was a Win+E, Windows went past the registration
/// without the sign the check looks for.
pub fn refresh(before: impl FnOnce() -> UsedBefore) {
    // A share of the event, so it stays open even if the hook stops meanwhile.
    let event = wake().lock().clone();
    if event.is_none() && WANTED.load(Ordering::Relaxed) {
        log::info!(
            "Win+E: File Explorer opened at Home or This PC and no Win+E hook runs; direct launch \
             {} ({})",
            if direct_launch_active() {
                "on now, the hook starts when the change is noticed"
            } else {
                "off, Win+E is left to the registration"
            },
            direct_launch_details()
        );
    }
    if let Some(event) = event {
        // SAFETY: plain Win32 call; reads the tick count.
        let now = unsafe { GetTickCount() };
        let before = before();
        let why = SEEN.why_opened(now, TOOK.at.load(Ordering::Relaxed), before.above);
        log::info!(
            "Win+E hook: File Explorer opened at Home or This PC: {}; {}; {}; {}; {}",
            why.describe(),
            SEEN.describe(now),
            TOOK.last(now),
            hooks_timeout(),
            before.text
        );
        REFRESH_ASKED.store(true, Ordering::SeqCst);
        // SAFETY: the event stays open while `event` holds a share of it.
        if let Err(err) = unsafe { SetEvent(*event.0) } {
            // The thread still reinstalls when it next wakes for a key or its backstop.
            log::debug!("Win+E hook: could not wake its thread to reinstall: {err}");
        }
    }
}

/// Tells [`refresh`] whether "Win+E opens Arke too" is on with Arke in the background, whether or
/// not a hook runs for it. Cheap; from any thread.
pub fn set_wanted(wanted: bool) {
    WANTED.store(wanted, Ordering::Relaxed);
}

/// Where the direct launch state can change, deepest first: the handlers key (its values, no
/// subkeys), else the session's key, else `SessionInfo`, both with their subkeys so the key
/// appearing below is heard. Each is tried in turn when the watch is armed, since a key that
/// doesn't exist can't be watched.
fn watch_candidates(session: &str) -> [Watched; 3] {
    [
        (handlers_key(session), false),
        (format!(r"{SESSION_INFO}\{session}"), true),
        (SESSION_INFO.to_owned(), true),
    ]
}

/// Follows the state [`direct_launch_active`] reads without a timer: the registry tells when
/// Windows changes it, and so does Explorer restarting (the taskbar is created again, which is
/// when Windows rewrites it). Each of those sends a request on the channel given to
/// [`Self::start`]; the one who gets it reads the state. Dropping this ends the thread.
pub struct DirectLaunchWatch {
    _registry: RegistryWatch,
}

impl DirectLaunchWatch {
    /// Starts watching; each change arrives on `tx`. The state isn't read here, so the first read
    /// is up to the caller.
    pub fn start(tx: flume::Sender<()>) -> Option<Self> {
        let thread_tx = tx.clone();
        let registry = RegistryWatch::start(
            "direct-launch-watch",
            watch_candidates(&session().to_string()).into(),
            move || {
                // Ignored: a request is already waiting when the queue is full.
                let _ = thread_tx.try_send(());
            },
        )?;
        super::tray::follow_taskbar_restarts(Some(tx));
        Some(Self {
            _registry: registry,
        })
    }
}

impl Drop for DirectLaunchWatch {
    fn drop(&mut self) {
        super::tray::follow_taskbar_restarts(None);
    }
}

/// The running hook; dropping it removes the hook and ends its thread.
pub struct Hook {
    stopped: Arc<AtomicBool>,
    /// Set on drop. The hook thread sleeps on it and on its message queue together, so stopping
    /// doesn't depend on a message posted to a queue that may be full. Shared with the thread,
    /// so it stays open until both are done with it.
    stop: Arc<Event>,
}

impl Hook {
    /// Installs the hook on a new thread; each Win+E arrives on `tx`.
    pub fn start(tx: flume::Sender<()>) -> Option<Self> {
        let stop = Event::new(true)?;
        let refresh = Event::new(false)?;
        *target().lock() = Some(tx);
        *wake().lock() = Some(Arc::clone(&refresh));
        let stopped = Arc::new(AtomicBool::new(false));
        let (event, flag) = (Arc::clone(&stop), Arc::clone(&stopped));
        let spawned = std::thread::Builder::new()
            .name("win-e-hook".into())
            .spawn(move || run(&event, &refresh, &flag));
        if spawned.is_err() {
            *target().lock() = None;
            *wake().lock() = None;
            return None;
        }
        Some(Self { stopped, stop })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        // Stored first: the thread looks at it each time it wakes, whatever woke it.
        self.stopped.store(true, Ordering::SeqCst);
        *target().lock() = None;
        *wake().lock() = None;
        // SAFETY: the event lives as long as `self.stop`, which this holds.
        if let Err(err) = unsafe { SetEvent(*self.stop.0) } {
            // The thread still stops at the next key press or message it wakes for.
            log::debug!("Win+E hook: could not wake its thread to stop: {err}");
        }
    }
}

/// Keeps the hook thread answering at once while the rest of Arke waits in the background: out of
/// EcoQoS, which the process may be in (`process::set_background_priority`), and at time-critical
/// priority. Both are hints; the hook runs either way.
fn keep_responsive() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    super::opt_out_of_ecoqos("Win+E hook");
    // SAFETY: GetCurrentThread returns a pseudo handle that needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: thread is this thread's pseudo handle; only this thread changes.
    if let Err(err) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL) } {
        log::debug!("Win+E hook: could not raise its priority: {err}");
    }
}

/// Installs the keyboard hook for this thread; removed when the result is dropped on this thread.
fn install() -> windows::core::Result<Owned<HHOOK>> {
    // SAFETY: the module handle of our own exe; the procedure lives in it for the whole run.
    let module = unsafe { GetModuleHandleW(None) }.ok();
    // SAFETY: `on_key` matches HOOKPROC and stays valid; the hook is removed on this thread.
    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module.map(Into::into), 0) }?;
    // SAFETY: the hook was just installed and only the caller holds it; `run` removes it on this
    // thread, where it was installed.
    Ok(unsafe { Owned::new(hook) })
}

fn run(stop: &Event, refresh: &Event, stopped: &AtomicBool) {
    keep_responsive();
    LATE_BY.store(0, Ordering::SeqCst);
    SLOW_BY.store(0, Ordering::SeqCst);
    REFRESH_ASKED.store(false, Ordering::SeqCst);
    SEEN.clear();
    TOOK.at.store(0, Ordering::Relaxed);
    WIN_AT.store(0, Ordering::SeqCst);
    let mut hook = match install() {
        Ok(hook) => hook,
        Err(err) => {
            log::warn!("Win+E hook: cannot install: {err}");
            return;
        }
    };
    let mut installed = Instant::now();
    log::info!("Win+E hook: on (Windows sends Win+E straight to File Explorer here)");
    let handles = [*stop.0, *refresh.0];
    let mut msg = MSG::default();
    // Whether a failed wait was logged already.
    let mut wait_failed = false;
    // `Hook::drop` sets `stopped` before the event, so a drop at any point is seen here: before
    // the first wait, or when the set event ends one.
    while !stopped.load(Ordering::SeqCst) {
        // Windows calls `on_key` from inside PeekMessageW. Nothing on this thread has a window,
        // so the messages themselves need no dispatching.
        // SAFETY: msg is a valid out pointer; reads this thread's own queue.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {}
        if BY_SEEN.swap(false, Ordering::Relaxed) {
            log::info!("Win+E hook: that Win+E came with Windows saying the Windows key was up");
        }
        if TOOK.new.swap(false, Ordering::Relaxed) {
            let how = TOOK.how.load(Ordering::Relaxed);
            let ms = TOOK.ms.load(Ordering::Relaxed);
            log::info!("Win+E hook: {}", Took::describe(how, ms));
        }
        let since = u64::try_from(installed.elapsed().as_millis()).unwrap_or(u64::MAX);
        let late = LATE_BY.load(Ordering::SeqCst);
        let slow = SLOW_BY.load(Ordering::SeqCst);
        let asked = REFRESH_ASKED.load(Ordering::SeqCst);
        let wait_ms = match plan(since, late != 0 || slow != 0, asked) {
            Plan::Wait(ms) => ms,
            Plan::Reinstall(why) => {
                reinstall(&mut hook, why, late, slow);
                LATE_BY.store(0, Ordering::SeqCst);
                SLOW_BY.store(0, Ordering::SeqCst);
                REFRESH_ASKED.store(false, Ordering::SeqCst);
                installed = Instant::now();
                continue;
            }
        };
        // Sleeps until a key event, a message, the stop or a refresh request arrives, or until
        // the plan's time is up.
        // SAFETY: both events are valid handles while this thread runs (it holds a share).
        let waited = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if waited == WAIT_FAILED {
            // A failed wait returns at once: look every 30 ms instead of spinning.
            if !wait_failed {
                wait_failed = true;
                log::warn!(
                    "Win+E hook: waiting failed, polling instead: {}",
                    windows::core::Error::from_thread()
                );
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    // Removes the hook.
    drop(hook);
    E_TAKEN.store(false, Ordering::SeqCst);
    log::info!("Win+E hook: off");
}

/// Installs a new hook, then removes the old one: while both are in place the new one is asked
/// first, so no key goes past both. Keeps the old one when installing fails.
fn reinstall(hook: &mut Owned<HHOOK>, why: Reinstall, late_ms: u32, slow_ms: u32) {
    match install() {
        Ok(new) => drop(std::mem::replace(hook, new)),
        Err(err) => {
            log::warn!("Win+E hook: could not reinstall: {err}");
            return;
        }
    }
    match why {
        Reinstall::Late => {
            log::info!("Win+E hook: reinstalled, {}", late_reason(late_ms, slow_ms));
        }
        Reinstall::Asked => {
            log::info!("Win+E hook: reinstalled, File Explorer opened at Home or This PC");
        }
        // Every few minutes: not worth a line in the log each time.
        Reinstall::Periodic => log::debug!("Win+E hook: reinstalled (periodic)"),
    }
}

fn key_held(vk: u16) -> bool {
    // SAFETY: plain Win32 call.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// The low-level keyboard procedure: keep it short, Windows drops hooks that answer slowly.
unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // SAFETY: plain Win32 call; reads the tick count.
        let now = unsafe { GetTickCount() };
        let event = KeyEvent {
            vk: u16::try_from(info.vkCode).unwrap_or(0),
            down: wparam.0 == WM_KEYDOWN as usize || wparam.0 == WM_SYSKEYDOWN as usize,
            time: info.time,
            injected: info.flags.0 & LLKHF_INJECTED.0 != 0,
        };
        let mut press = Press {
            win_at: WIN_AT.load(Ordering::SeqCst),
            e_taken: E_TAKEN.load(Ordering::SeqCst),
        };
        let Step {
            verdict,
            late,
            by_seen,
        } = step(&mut press, event, now, key_held);
        WIN_AT.store(press.win_at, Ordering::SeqCst);
        E_TAKEN.store(press.e_taken, Ordering::SeqCst);
        // Only how late, never which key: the thread reinstalls the hook after this returns.
        if let Some(delay) = late {
            LATE_BY.fetch_max(delay, Ordering::SeqCst);
        }
        SEEN.note(event.vk, event.down, verdict, key_held, now);
        if verdict == Verdict::Open {
            if by_seen {
                BY_SEEN.store(true, Ordering::Relaxed);
            }
            TOOK.how.store(0, Ordering::Relaxed);
            TOOK.at.store(now.max(1), Ordering::Relaxed);
            // Windows calls this procedure for that key before SendInput returns.
            if mask_start_menu() {
                TOOK.how.fetch_or(Took::MASK_SENT, Ordering::Relaxed);
            }
            if let Some(tx) = target().lock().as_ref() {
                let _ = tx.try_send(());
            }
        }
        let mut later = LRESULT(0);
        let answered = answer(verdict, || {
            // SAFETY: passes the event on unchanged.
            later = unsafe { CallNextHookEx(None, code, wparam, lparam) };
            later
        });
        // How long Windows waited for this answer, mostly for the hooks after Arke's: only the
        // time, the thread reinstalls the hook after this returns.
        // SAFETY: plain Win32 call; reads the tick count.
        let done = unsafe { GetTickCount() };
        if let Some(took) = late_by(now, done) {
            SLOW_BY.fetch_max(took, Ordering::SeqCst);
        }
        let how = Took::bits(event, verdict, later != LRESULT(0));
        TOOK.how.fetch_or(how, Ordering::Relaxed);
        if verdict == Verdict::Open {
            TOOK.ms.store(done.wrapping_sub(now), Ordering::Relaxed);
            TOOK.new.store(true, Ordering::Relaxed);
        }
        return answered;
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// What the hook answers Windows for a key event it decided on. `later_hooks` passes the event to
/// the hooks after Arke's in the chain (`CallNextHookEx`), and every event goes there, the keys
/// Arke takes too. Windows asks the hook installed last first, and the hook is installed again
/// every few minutes, so other programs' hooks usually come after Arke's. One that tells the
/// Windows key pressed alone from a shortcut, like a launcher opening on the Windows key, must see
/// the E of Win+E, or releasing Windows looks like a lone press to it (#1143); many such hooks
/// ignore injected keys, so [`mask_start_menu`] doesn't tell them. They only watch a key Arke
/// took: whatever they answer, it stops here, so neither Explorer nor the program in front gets it.
pub(crate) fn answer(verdict: Verdict, later_hooks: impl FnOnce() -> LRESULT) -> LRESULT {
    let later = later_hooks();
    match verdict {
        Verdict::Pass => later,
        Verdict::Open | Verdict::Swallow => LRESULT(1),
    }
}

/// Presses and releases an unassigned key so releasing Win after Win+E doesn't open Start: Windows
/// never gets the E, so without it the Start menu would see the Windows key go down and up alone.
/// Whether Windows accepted the key.
fn mask_start_menu() -> bool {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(VK_MASK),
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS::default()), key(KEYEVENTF_KEYUP)];
    #[expect(
        clippy::cast_possible_wrap,
        reason = "size_of::<INPUT>() is a few dozen bytes"
    )]
    let size = std::mem::size_of::<INPUT>() as i32;
    // When the input is blocked, releasing Win may open Start, and that is all.
    // SAFETY: two fully initialised keyboard inputs.
    let sent = unsafe { SendInput(&inputs, size) };
    sent == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The watch goes to the narrowest key there is, and to one that sees the handlers key
    /// appear while it doesn't exist yet.
    #[test]
    fn the_watch_starts_at_the_handlers_and_widens_to_where_they_would_appear() {
        let keys = watch_candidates("2");
        assert_eq!(
            keys[0],
            (handlers_key("2"), false),
            "the values of the handlers key itself"
        );
        assert!(keys[1].1 && keys[1].0.ends_with(r"SessionInfo\2"));
        assert!(keys[2].1 && keys[2].0.ends_with("SessionInfo"));
        // Each one contains the one before it, so a key made later is below one watched.
        assert!(keys[0].0.starts_with(&keys[1].0) && keys[1].0.starts_with(&keys[2].0));
    }

    fn press(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS::default()
                    },
                    ..Default::default()
                },
            },
        }
    }

    /// The real hook on this desktop: presses Win+E once and checks the hook took it. It sends a
    /// real key press, so it only runs on request:
    /// `cargo test -p arke-app live_hook_takes_win_e -- --ignored`.
    #[test]
    #[ignore = "presses Win+E on the real desktop"]
    fn live_hook_takes_win_e() {
        let (tx, rx) = flume::bounded(4);
        let hook = Hook::start(tx).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let keys = [
            press(VK_LWIN, false),
            press(VK_E, false),
            press(VK_E, true),
            press(VK_LWIN, true),
        ];
        #[expect(
            clippy::cast_possible_wrap,
            reason = "size_of::<INPUT>() is a few dozen bytes"
        )]
        let size = std::mem::size_of::<INPUT>() as i32;
        // SAFETY: four fully initialised keyboard inputs.
        let sent = unsafe { SendInput(&keys, size) };
        assert_eq!(sent, 4);
        let got = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(hook);
        assert!(got.is_ok(), "the hook should have taken Win+E");
        assert!(rx.try_recv().is_err(), "once, not per repeat or release");
        assert!(!E_TAKEN.load(Ordering::SeqCst), "the E release was seen");
    }

    fn run_keys(events: &[(u16, bool)], held: &[u16]) -> Vec<Verdict> {
        let mut taken = false;
        events
            .iter()
            .map(|&(vk, down)| decide(vk, down, |k| held.contains(&k), false, &mut taken))
            .collect()
    }

    /// The key events as the hook gets them (when, key, pressed) on a PC where Windows never says
    /// a Windows key is held; `held` are other keys it does.
    fn run_seen(events: &[(u32, u16, bool)], held: &[u16]) -> Vec<Verdict> {
        let (mut at, mut taken) = (0, false);
        events
            .iter()
            .map(|&(now, vk, down)| {
                let seen = win_seen(vk, down, &mut at, now);
                decide(vk, down, |k| held.contains(&k), seen, &mut taken)
            })
            .collect()
    }

    /// #34: the hook gets the Windows key, then E, while Windows says no Windows key is down.
    #[test]
    fn takes_win_e_by_the_windows_key_it_saw() {
        use Verdict::{Open, Pass, Swallow};
        let press = [
            (5_000, VK_LWIN, true),
            (5_100, VK_E, true),
            (5_101, VK_MASK, true),
            (5_101, VK_MASK, false),
            (5_180, VK_E, false),
            // E again, the Windows key still down.
            (5_900, VK_E, true),
            (5_950, VK_E, false),
            (6_000, VK_LWIN, false),
            // Typing.
            (6_050, VK_E, true),
            (6_100, VK_E, false),
        ];
        assert_eq!(
            run_seen(&press, &[]),
            [
                Pass, Open, Pass, Pass, Swallow, Open, Swallow, Pass, Pass, Pass
            ]
        );
        // Held a while first: the key repeats.
        let repeated = [
            (5_000, VK_RWIN, true),
            (5_900, VK_RWIN, true),
            (6_800, VK_E, true),
        ];
        assert_eq!(run_seen(&repeated, &[]), [Pass, Pass, Open]);
        assert_eq!(
            run_seen(&press[..2], &[VK_SHIFT]),
            [Pass, Pass],
            "Win+Shift+E belongs to someone else"
        );
    }

    /// A Windows key whose release went unseen doesn't turn a typed E into Win+E.
    #[test]
    fn a_lost_release_leaves_typing_alone() {
        // Win+L: the release goes to the lock screen. Back at the desktop, E is a letter, at once
        // too.
        let lock = [
            (5_000, VK_LWIN, true),
            (5_050, 0x4C, true),
            (5_300, VK_E, true),
        ];
        assert_eq!(run_seen(&lock, &[]), [Verdict::Pass; 3]);
        // The Windows key alone, then nothing for over a second.
        let late = [(5_000, VK_LWIN, true), (6_001, VK_E, true)];
        assert_eq!(run_seen(&late, &[]), [Verdict::Pass; 2]);
        // The tick count wraps in between.
        let wrapped = [(u32::MAX - 50, VK_LWIN, true), (60, VK_E, true)];
        assert_eq!(run_seen(&wrapped, &[]), [Verdict::Pass, Verdict::Open]);
    }

    #[test]
    fn takes_win_e_and_its_repeats_and_release() {
        use Verdict::{Open, Swallow};
        let got = run_keys(&[(VK_E, true), (VK_E, true), (VK_E, false)], &[VK_LWIN]);
        assert_eq!(got, [Open, Swallow, Swallow]);
        let got = run_keys(&[(VK_E, true), (VK_E, false)], &[VK_RWIN]);
        assert_eq!(got, [Open, Swallow], "the right Windows key too");
    }

    #[test]
    fn leaves_every_other_key_alone() {
        use Verdict::Pass;
        assert_eq!(
            run_keys(&[(VK_E, true), (VK_E, false)], &[]),
            [Pass, Pass],
            "plain E"
        );
        assert_eq!(
            run_keys(&[(0x52, true), (0x52, false)], &[VK_LWIN]),
            [Pass, Pass],
            "Win+R"
        );
        for modifier in [VK_SHIFT, VK_CONTROL, VK_MENU] {
            assert_eq!(
                run_keys(&[(VK_E, true), (VK_E, false)], &[VK_LWIN, modifier]),
                [Pass, Pass],
                "Win+E with {modifier:#x} belongs to someone else"
            );
        }
        assert_eq!(
            run_keys(&[(VK_LWIN, true), (VK_LWIN, false)], &[]),
            [Pass, Pass]
        );
    }

    #[test]
    fn a_release_after_win_is_let_go_still_finishes_the_press() {
        // Win released before E: the E release must still not reach Explorer alone.
        let mut taken = false;
        assert_eq!(
            decide(VK_E, true, |k| k == VK_LWIN, false, &mut taken),
            Verdict::Open
        );
        assert_eq!(
            decide(VK_E, false, |_| false, false, &mut taken),
            Verdict::Swallow
        );
        assert_eq!(
            decide(VK_E, true, |_| false, false, &mut taken),
            Verdict::Pass,
            "next E is typing"
        );
    }

    /// The hook over whole presses: key events in, what it made of each out. Which keys Windows
    /// says are held follows from what Windows was given, so an E Arke took isn't among them.
    #[derive(Default)]
    struct Keyboard {
        press: Press,
        held: Vec<u16>,
    }

    impl Keyboard {
        /// `vk` pressed or released `late` ms before the hook gets it at `now`.
        fn key(&mut self, vk: u16, down: bool, now: u32, late: u32) -> Step {
            self.event(
                KeyEvent {
                    vk,
                    down,
                    time: now.wrapping_sub(late),
                    injected: false,
                },
                now,
            )
        }

        fn event(&mut self, event: KeyEvent, now: u32) -> Step {
            let got = step(&mut self.press, event, now, |vk| self.held.contains(&vk));
            if got.verdict == Verdict::Pass {
                self.held.retain(|&vk| vk != event.vk);
                if event.down {
                    self.held.push(event.vk);
                }
            }
            got
        }
    }

    /// Either Windows key, held long enough that the E repeats, let go before or after the E, with
    /// time stamps that are right, all 0, or from long ago: Arke opens once, Windows gets no part
    /// of the E, and nothing counts as late. An E typed afterwards is a letter.
    #[test]
    fn a_whole_win_e_opens_once_whatever_the_time_stamps_say() {
        use Verdict::{Open, Pass, Swallow};
        /// The time stamp of an event at this time.
        type Stamp = fn(u32) -> u32;
        const START: u32 = 900_000;
        let stamps: [(&str, Stamp); 3] = [
            ("right", |now| now),
            ("0", |_| 0),
            ("ten minutes old", |now| now - 600_000),
        ];
        for (stamp, time) in stamps {
            for win in [VK_LWIN, VK_RWIN] {
                for win_first in [false, true] {
                    let mut keys = vec![(win, true), (VK_E, true), (VK_E, true), (VK_E, true)];
                    let mut expected = vec![Pass, Open, Swallow, Swallow];
                    if win_first {
                        keys.extend([(win, false), (VK_E, false)]);
                        expected.extend([Pass, Swallow]);
                    } else {
                        keys.extend([(VK_E, false), (win, false)]);
                        expected.extend([Swallow, Pass]);
                    }
                    // Typed right after.
                    keys.extend([(VK_E, true), (VK_E, false)]);
                    expected.extend([Pass, Pass]);

                    let mut keyboard = Keyboard::default();
                    let case = format!("time stamps {stamp}, key {win:#x}, win first {win_first}");
                    let mut now = START;
                    let mut got = Vec::new();
                    for (vk, down) in keys {
                        now += 100;
                        let event = KeyEvent {
                            vk,
                            down,
                            time: time(now),
                            injected: false,
                        };
                        let step = keyboard.event(event, now);
                        assert_eq!(step.late, None, "{case}");
                        assert!(!step.by_seen, "{case}: Windows knew of the Windows key");
                        got.push(step.verdict);
                    }
                    assert_eq!(got, expected, "{case}");
                    assert_eq!(keyboard.press, Press::default(), "{case}: nothing is left");
                }
            }
        }
    }

    /// A Win+E that reached the hook late, or that it answered late, is still taken as a whole; it
    /// only has the hook installed again. Another program's key is never late.
    #[test]
    fn a_slow_win_e_is_taken_and_installs_the_hook_again() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(VK_LWIN, true, 50_000, 0).late, None);
        let late = keyboard.key(VK_E, true, 50_400, 350);
        assert_eq!((late.verdict, late.late), (Verdict::Open, Some(350)));
        // The hooks after Arke's took 400 ms over the E; the rest of the press comes after that.
        let answered = late_by(50_400, 50_800);
        assert_eq!(answered, Some(400));
        assert_eq!(
            plan(60_000, answered.is_some(), false),
            Plan::Reinstall(Reinstall::Late)
        );
        let release = keyboard.key(VK_E, false, 50_801, 0);
        assert_eq!((release.verdict, release.late), (Verdict::Swallow, None));

        let sent = KeyEvent {
            vk: VK_E,
            down: true,
            time: 50_000,
            injected: true,
        };
        let got = keyboard.event(sent, 51_000);
        assert_eq!((got.verdict, got.late), (Verdict::Open, None));
    }

    /// Installed again between the E going down and coming up, the hook goes on where it was. A
    /// key event that goes through the new hook and the old one, both in place for a moment, opens
    /// Arke once, and Windows gets neither the E nor its release.
    #[test]
    fn a_reinstall_in_the_middle_of_a_press_opens_once() {
        use Verdict::{Open, Pass, Swallow};
        let mut keyboard = Keyboard::default();
        keyboard.key(VK_LWIN, true, 50_000, 0);
        let new = keyboard.key(VK_E, true, 50_100, 0).verdict;
        let old = keyboard.key(VK_E, true, 50_100, 0).verdict;
        assert_eq!((new, old), (Open, Swallow), "one press, two hooks");
        // Only the new one from here on.
        assert_eq!(keyboard.key(VK_E, true, 50_600, 0).verdict, Swallow);
        let new = keyboard.key(VK_E, false, 50_700, 0).verdict;
        // Straight to `step`: Windows never gets what the new hook keeps.
        let release = KeyEvent {
            vk: VK_E,
            down: false,
            time: 50_700,
            injected: false,
        };
        let old = step(&mut keyboard.press, release, 50_700, |_| false).verdict;
        assert_eq!((new, old), (Swallow, Pass));
        assert_eq!(
            answer(new, || answer(old, || LRESULT(0))),
            LRESULT(1),
            "the new hook answers Windows"
        );
        // The Windows key still down: the next E opens Arke again.
        assert_eq!(keyboard.key(VK_E, true, 50_900, 0).verdict, Open);
    }

    #[test]
    fn every_key_event_reaches_the_later_hooks() {
        use Verdict::{Open, Pass, Swallow};
        // The later hooks let each key on; Windows gets the taken ones blocked all the same.
        for (verdict, windows_gets) in [
            (Pass, LRESULT(0)),
            (Open, LRESULT(1)),
            (Swallow, LRESULT(1)),
        ] {
            let mut asked = 0;
            let got = answer(verdict, || {
                asked += 1;
                LRESULT(0)
            });
            assert_eq!(asked, 1, "{verdict:?} goes to the later hooks once");
            assert_eq!(got, windows_gets, "{verdict:?}");
        }
        assert_eq!(
            answer(Pass, || LRESULT(1)),
            LRESULT(1),
            "a later hook may block a key Arke leaves alone"
        );
    }

    /// A hook after Arke's that opens something on the Windows key pressed alone, as a launcher
    /// does: the Windows key went down and up with no other key pressed in between. Injected keys
    /// don't count, as with many such hooks, so Arke's `VK_MASK` doesn't tell it.
    #[derive(Default)]
    struct LoneWin {
        down: bool,
        other: bool,
        opened: u32,
    }

    impl LoneWin {
        fn key(&mut self, vk: u16, down: bool, injected: bool) -> LRESULT {
            if injected {
                return LRESULT(0);
            }
            let win = vk == VK_LWIN || vk == VK_RWIN;
            if win && down {
                // A held Windows key repeats: still the same press.
                if !self.down {
                    (self.down, self.other) = (true, false);
                }
            } else if win {
                if self.down && !self.other {
                    self.opened += 1;
                }
                self.down = false;
            } else if down {
                self.other = true;
            }
            LRESULT(0)
        }
    }

    /// Key events (when, key, pressed, injected) through Arke's hook first, then the launcher's:
    /// what Windows gets for each, and how often the launcher opened.
    fn arke_then_launcher(events: &[(u32, u16, bool, bool)]) -> (Vec<LRESULT>, u32) {
        let (mut at, mut taken, mut launcher) = (0, false, LoneWin::default());
        let answers: Vec<LRESULT> = events
            .iter()
            .map(|&(now, vk, down, injected)| {
                let seen = win_seen(vk, down, &mut at, now);
                let verdict = decide(vk, down, |_| false, seen, &mut taken);
                answer(verdict, || launcher.key(vk, down, injected))
            })
            .collect();
        (answers, launcher.opened)
    }

    /// #1143: Arke's hook, installed again every few minutes, comes before a launcher that opens
    /// on the Windows key alone. The launcher still sees the E, so Win+E isn't the Windows key
    /// alone to it.
    #[test]
    fn a_launcher_after_arke_sees_win_e_is_no_lone_windows_key() {
        let (on, blocked) = (LRESULT(0), LRESULT(1));
        let win_e = [
            (5_000, VK_LWIN, true, false),
            (5_100, VK_E, true, false),
            // Arke's mask key, injected while it takes the E.
            (5_101, VK_MASK, true, true),
            (5_101, VK_MASK, false, true),
            (5_180, VK_E, false, false),
            (5_300, VK_LWIN, false, false),
        ];
        let (answers, opened) = arke_then_launcher(&win_e);
        assert_eq!(
            answers,
            [on, blocked, on, on, blocked, on],
            "Windows gets no E"
        );
        assert_eq!(opened, 0, "releasing Win after Win+E opens nothing");
        let alone = [
            (5_000, VK_LWIN, true, false),
            (5_900, VK_LWIN, true, false),
            (6_000, VK_LWIN, false, false),
        ];
        assert_eq!(
            arke_then_launcher(&alone),
            (vec![on, on, on], 1),
            "the Windows key alone still opens the launcher"
        );
    }

    fn seen() -> Seen {
        Seen {
            key: AtomicU32::new(0),
            win: AtomicU32::new(0),
            win_up: AtomicU32::new(0),
            win_down: AtomicBool::new(false),
            win_up_unseen: AtomicBool::new(false),
            passed: AtomicU32::new(0),
            passed_with: AtomicU32::new(0),
        }
    }

    /// A whole Win+E the hook took, from the Windows key going down at `at`.
    fn note_taken_win_e(seen: &Seen, at: u32) {
        let held = |k| k == VK_LWIN;
        seen.note(VK_LWIN, true, Verdict::Pass, |_| false, at);
        seen.note(VK_E, true, Verdict::Open, held, at + 190);
        seen.note(VK_E, false, Verdict::Swallow, held, at + 260);
        seen.note(VK_LWIN, false, Verdict::Pass, |_| false, at + 340);
    }

    /// #1915: File Explorer opened some seconds after a Win+E the hook took, the Arke window of that
    /// one long closed. The press that opened it was typed into a game running as administrator:
    /// the hook got none of it, or only the Windows key's release once File Explorer came up.
    #[test]
    fn a_win_e_typed_into_a_program_above_arke_is_told_apart() {
        // The first reporter's log: the release reached the hook, 47 ms before the window.
        let seen = seen();
        note_taken_win_e(&seen, 40_676);
        seen.note(VK_LWIN, false, Verdict::Pass, |_| false, 48_078);
        let now = 48_125;
        let why = seen.why_opened(now, 40_866, true);
        assert_eq!(why, Opened::PressUnseen { above: true });
        assert!(why.describe().contains("above Arke's level"));
        assert_eq!(
            seen.describe(now),
            "last key 47 ms ago, Windows key 7449 ms ago, released 47 ms ago with no press seen, \
             no Win+E left to Windows"
        );
        // The second's: nothing of it reached the hook.
        let seen = self::seen();
        note_taken_win_e(&seen, 30_510);
        let why = seen.why_opened(37_160, 30_700, true);
        assert_eq!(why, Opened::NoKey { above: true });
        assert!(why.describe().contains("in front"));
        assert!(
            seen.describe(37_160).contains("released 6310 ms ago, "),
            "the taken press's release was seen"
        );
    }

    /// #1663: File Explorer right after a Win+E the hook took is told apart from one it never saw;
    /// a press the hook never saw after one it took explains the window instead.
    #[test]
    fn why_file_explorer_opened_goes_by_the_latest_press() {
        let seen = seen();
        note_taken_win_e(&seen, 10_000);
        assert_eq!(
            seen.why_opened(10_320, 10_190, false),
            Opened::AfterTaken(130)
        );
        // Then a press typed into a program above Arke's level, its release seen.
        seen.note(VK_LWIN, false, Verdict::Pass, |_| false, 11_000);
        assert_eq!(
            seen.why_opened(11_100, 10_190, true),
            Opened::PressUnseen { above: true }
        );
        // The Windows key alone, with no E, and nothing at all.
        let seen = self::seen();
        seen.note(VK_LWIN, true, Verdict::Pass, |_| false, 20_000);
        assert_eq!(seen.why_opened(20_500, 0, false), Opened::NoE);
        assert_eq!(
            seen.why_opened(30_000, 0, false),
            Opened::NoKey { above: false },
            "too long ago to explain it"
        );
        // Win+Shift+E, which the hook leaves to Windows.
        let seen = self::seen();
        seen.note(VK_LWIN, true, Verdict::Pass, |_| false, 40_000);
        let held = |k| k == VK_LWIN || k == VK_SHIFT;
        seen.note(VK_E, true, Verdict::Pass, held, 40_100);
        assert_eq!(seen.why_opened(40_300, 0, false), Opened::LeftToWindows);
    }

    /// #34: the log line says why a Win+E was missed, without saying what was typed.
    #[test]
    fn what_the_hook_saw_names_times_and_held_keys_only() {
        let seen = seen();
        assert_eq!(
            seen.describe(5_000),
            "last key never, Windows key never, no Win+E left to Windows"
        );
        // Typing, an E among it, leaves only the time.
        seen.note(VK_E, true, Verdict::Pass, |_| false, 5_000);
        assert_eq!(
            seen.describe(5_040),
            "last key 40 ms ago, Windows key never, no Win+E left to Windows"
        );
        let held = |k| [VK_LWIN, VK_SHIFT, VK_MENU].contains(&k);
        seen.note(VK_LWIN, true, Verdict::Pass, |_| false, 6_000);
        seen.note(VK_E, true, Verdict::Pass, held, 6_100);
        seen.note(VK_E, false, Verdict::Pass, held, 6_150);
        assert_eq!(
            seen.describe(6_200),
            "last key 50 ms ago, Windows key 200 ms ago, \
             Win+E left to Windows 100 ms ago (Shift+Alt held)"
        );
        // Right after a Windows key, with Windows saying none is down; not later on.
        seen.note(VK_LWIN, true, Verdict::Pass, |_| false, 8_000);
        seen.note(VK_E, true, Verdict::Pass, |_| false, 8_100);
        seen.note(VK_E, true, Verdict::Pass, |_| false, 9_500);
        assert!(
            seen.describe(9_600)
                .ends_with("Win+E left to Windows 1500 ms ago (no other key held)")
        );
        seen.clear();
        // One Arke took is not one it left.
        seen.note(VK_E, true, Verdict::Open, |k| k == VK_LWIN, 7_000);
        assert!(seen.describe(7_000).ends_with("no Win+E left to Windows"));
    }

    /// #1663, #1599: File Explorer or the Start menu came up though Arke took the key. The log
    /// tells a program that acts on the key as well, or keeps the one that masks the Start menu,
    /// from a Windows that doesn't go by the hooks.
    #[test]
    fn the_log_says_what_became_of_a_win_e_it_took() {
        let event = |vk, down, injected| KeyEvent {
            vk,
            down,
            time: 5_000,
            injected,
        };
        let (e, mask) = (event(VK_E, true, false), event(VK_MASK, true, true));
        // Nobody else does anything with it.
        let plain = Took::MASK_SENT
            | Took::bits(mask, Verdict::Pass, false)
            | Took::bits(e, Verdict::Open, false)
            | Took::bits(e, Verdict::Swallow, false);
        assert_eq!(
            Took::describe(plain, 0),
            "took Win+E in 0 ms, the keyboard hooks after it let the E go on, the key that keeps \
             the Start menu closed went through"
        );
        // Another program's hook keeps both and sends the E again.
        let sent = event(VK_E, true, true);
        let meddled = Took::MASK_SENT
            | Took::bits(mask, Verdict::Pass, true)
            | Took::bits(sent, Verdict::Open, true)
            | Took::bits(sent, Verdict::Swallow, true);
        assert_eq!(
            Took::describe(meddled, 120),
            "took Win+E sent by a program in 120 ms, a keyboard hook after it kept the E, a \
             program sent the E again, the key that keeps the Start menu closed was kept by a \
             keyboard hook after it"
        );
        assert!(Took::describe(Took::MASK_SENT, 0).ends_with("closed did not reach it"));
        assert!(Took::describe(0, 0).ends_with("closed could not be sent"));
        // Keys that have nothing to do with a Win+E leave no trace, whoever keeps them.
        assert_eq!(Took::bits(e, Verdict::Pass, true), 0);
        assert_eq!(Took::bits(event(0x52, true, true), Verdict::Pass, true), 0);
    }

    #[test]
    fn a_key_event_counts_as_late_from_the_threshold_on() {
        assert_eq!(late_by(1_000, 1_000), None, "on time");
        assert_eq!(late_by(1_000, 1_000 + LATE_MS - 1), None, "just in time");
        assert_eq!(late_by(1_000, 1_000 + LATE_MS), Some(LATE_MS));
        assert_eq!(late_by(1_000, 3_500), Some(2_500), "past the timeout");
    }

    #[test]
    fn lateness_survives_the_tick_count_wrapping() {
        // The event just before the 49-day wrap, the hook called just after it.
        assert_eq!(late_by(u32::MAX - 99, 400), Some(500));
        assert_eq!(late_by(u32::MAX - 9, 5), None);
    }

    #[test]
    fn a_time_stamp_after_now_is_not_late() {
        assert_eq!(late_by(1_005, 1_000), None);
        assert_eq!(late_by(LATE_MS, 0), None);
    }

    /// A program that sends keys with a time of 0 made every key look as late as the PC had been
    /// on (2.9 days in a reporter's log), so the hook was reinstalled over and over.
    #[test]
    fn a_time_stamp_from_long_ago_is_not_lateness() {
        assert_eq!(late_by(0, 250_608_359), None);
        assert_eq!(late_by(1_000, 1_000 + LATE_MAX_MS), Some(LATE_MAX_MS));
        assert_eq!(late_by(1_000, 1_000 + LATE_MAX_MS + 1), None);
    }

    #[test]
    fn waits_for_the_backstop_when_nothing_happened() {
        assert_eq!(plan(0, false, false), Plan::Wait(300_000));
        assert_eq!(plan(60_000, false, false), Plan::Wait(240_000));
        assert_eq!(
            plan(PERIOD_MS, false, false),
            Plan::Reinstall(Reinstall::Periodic)
        );
        assert_eq!(
            plan(PERIOD_MS * 3, false, false),
            Plan::Reinstall(Reinstall::Periodic),
            "after a long sleep"
        );
    }

    #[test]
    fn reinstalls_at_once_after_a_late_key_or_a_request() {
        assert_eq!(plan(60_000, true, false), Plan::Reinstall(Reinstall::Late));
        assert_eq!(plan(60_000, false, true), Plan::Reinstall(Reinstall::Asked));
        assert_eq!(
            plan(60_000, true, true),
            Plan::Reinstall(Reinstall::Late),
            "the late key is the stronger reason"
        );
    }

    /// #1410: a slow keyboard hook after Arke's makes Arke's answer late, which Windows may punish
    /// by removing Arke's hook; the reinstall says which kind of lateness it was.
    #[test]
    fn a_reinstall_says_whether_a_key_came_late_or_was_answered_late() {
        assert_eq!(late_reason(250, 0), "a key event reached it 250 ms late");
        assert_eq!(
            late_reason(0, 400),
            "it took 400 ms to answer a key event, the keyboard hooks after it included"
        );
        assert_eq!(
            late_reason(250, 400),
            "a key event reached it 250 ms late and it took 400 ms to answer a key event, the \
             keyboard hooks after it included"
        );
        // Timed with the same bounds as a late key: a tick count from elsewhere isn't slowness.
        assert_eq!(late_by(1_000, 1_000 + LATE_MS), Some(LATE_MS));
        assert_eq!(late_by(1_000, 1_100), None, "answered in time");
    }

    /// #1384: the log names what the direct launch check read, so a report tells a check that
    /// looked in the wrong place from a Windows that went past the registration without the sign.
    #[test]
    fn the_direct_launch_check_says_what_it_read() {
        let names = |list: &[&str]| list.iter().map(|&name| name.to_owned()).collect::<Vec<_>>();
        assert_eq!(
            describe_direct_launch("1", &names(&["http", "msedge"]), &[]),
            "session 1, direct launch handlers: http, msedge"
        );
        assert_eq!(
            describe_direct_launch("2", &[], &names(&["1"])),
            "session 2, direct launch handlers: none; File Explorer's in session 1 instead"
        );
        assert!(has_explorer(&names(&[
            "http",
            "Microsoft.Windows.Explorer"
        ])));
        assert!(!has_explorer(&names(&["http", "microsoft-edge"])));
    }

    #[test]
    fn a_reinstall_right_after_one_waits_for_the_gap() {
        // A PC so busy that every key is late reinstalls once per gap, not per key.
        assert_eq!(plan(0, true, false), Plan::Wait(10_000));
        assert_eq!(plan(4_000, false, true), Plan::Wait(6_000));
        assert_eq!(
            plan(MIN_GAP_MS, true, false),
            Plan::Reinstall(Reinstall::Late)
        );
    }
}
