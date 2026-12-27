// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The marks other programs put on icons in File Explorer ("icon overlays"): a sync client's check
//! or arrows, the lock of a program that encrypts files (#743).
//!
//! A program registers a component for each of its marks, which is asked of every item shown
//! whether the item has that mark. They run inside whoever asks, and one that waits for its
//! service or a server holds up the whole window, so Arke asks them in a process of its own for
//! each program (`overlay_host.rs` in the app). Finding out which there are only reads the
//! registry ([`components`]).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use arke_core::thumbs::Thumbnail;
use arke_core::wide;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CLSIDFromString, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{
    ISIOI_ICONFILE, ISIOI_ICONINDEX, IShellIconOverlayIdentifier, SHCNE_ATTRIBUTES,
    SHCNE_UPDATEDIR, SHCNE_UPDATEITEM, SHCNRF_NewDelivery, SHCNRF_ShellLevel,
    SHChangeNotification_Lock, SHChangeNotification_Unlock, SHChangeNotifyDeregister,
    SHChangeNotifyEntry, SHChangeNotifyRegister, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
    PostThreadMessageW, QS_ALLINPUT, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_NULL, WM_QUIT, WNDCLASSW,
};
use windows::core::PCWSTR;

use crate::windows::fileops::Com;
use crate::windows::openinfolder::Pidl;
use crate::windows::{icons, read_reg_string, reg_subkeys, shell_new};

/// Where the marks are registered, a key for each, in the order Windows takes them.
const REGISTERED: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\ShellIconOverlayIdentifiers";

/// A program's part that says which of its marks an item has: one DLL, with a class for each mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    /// The DLL they are in.
    pub dll: PathBuf,
    /// The classes, as `{...}`, in the order they are registered.
    pub classes: Vec<String>,
}

impl Component {
    /// Whether it marks what Git or Subversion says, which Arke reads itself.
    pub fn marks_versions(&self) -> bool {
        file_name(&self.dll).starts_with("tortoise")
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_default(|name| name.to_string_lossy().to_ascii_lowercase())
}

/// Whether the marks of the DLL `name` are left out: Windows' own (sharing, offline files,
/// encrypted drives), and OneDrive's, whose states Arke shows itself.
fn is_left_out(name: &str) -> bool {
    [
        "shell32.dll",
        "windows.storage.dll",
        "ntshrui.dll",
        "cscui.dll",
        "ehstorshell.dll",
        "filesyncshell64.dll",
        "filesyncshell.dll",
    ]
    .contains(&name)
}

/// The components registered on this PC. Only reads the registry: none of them is loaded.
pub fn components() -> Vec<Component> {
    grouped(
        reg_subkeys(HKEY_LOCAL_MACHINE, REGISTERED)
            .into_iter()
            .filter_map(|name| {
                let class =
                    read_reg_string(HKEY_LOCAL_MACHINE, &format!(r"{REGISTERED}\{name}"), "")?;
                let class = class.trim().to_owned();
                let dll = read_reg_string(
                    HKEY_CLASSES_ROOT,
                    &format!(r"CLSID\{class}\InprocServer32"),
                    "",
                )?;
                let dll = shell_new::expand(dll.trim().trim_matches('"'));
                Some((PathBuf::from(dll), class))
            }),
    )
}

/// The classes by the DLL they are in.
fn grouped(classes: impl Iterator<Item = (PathBuf, String)>) -> Vec<Component> {
    let mut found: Vec<Component> = Vec::new();
    for (dll, class) in classes {
        if is_left_out(&file_name(&dll)) {
            continue;
        }
        let same = |known: &&mut Component| known.dll.as_os_str().eq_ignore_ascii_case(&dll);
        if let Some(known) = found.iter_mut().find(same) {
            if !known.classes.contains(&class) {
                known.classes.push(class);
            }
        } else {
            found.push(Component {
                dll,
                classes: vec![class],
            });
        }
    }
    found
}

/// A program's marks, loaded into this process. They stay on the thread that made this.
pub struct Overlays {
    /// By their own priority: the first that says yes is the mark an item has.
    marks: Vec<Loaded>,
    _com: Com,
}

struct Loaded {
    /// Its place in the list of classes given.
    at: usize,
    priority: i32,
    identifier: IShellIconOverlayIdentifier,
}

impl Overlays {
    /// Loads `classes`; those that can't be made are left out.
    pub fn load(classes: &[String]) -> Option<Self> {
        let com = Com::init().ok()?;
        let mut marks: Vec<Loaded> = classes
            .iter()
            .enumerate()
            .filter_map(|(at, class)| {
                let class = wide(class);
                // SAFETY: `class` is NUL-terminated.
                let id = unsafe { CLSIDFromString(PCWSTR(class.as_ptr())) }.ok()?;
                // SAFETY: COM is initialized on this thread, and the object stays on it.
                let made = unsafe { CoCreateInstance(&raw const id, None, CLSCTX_INPROC_SERVER) };
                let identifier: IShellIconOverlayIdentifier = made
                    .inspect_err(|err| log::info!("overlay {at} not made: {err}"))
                    .ok()?;
                // SAFETY: plain call on a valid object.
                let priority = unsafe { identifier.GetPriority() }.unwrap_or(i32::MAX);
                Some(Loaded {
                    at,
                    priority,
                    identifier,
                })
            })
            .collect();
        marks.sort_by_key(|mark| (mark.priority, mark.at));
        Some(Self { marks, _com: com })
    }

    /// The pictures of the marks, by their place in the list of classes, each about `px` pixels
    /// wide: what the program draws in the corner of an icon, without the empty rest. Those that
    /// can't be read are left out.
    pub fn pictures(&self, px: u32) -> Vec<(usize, Thumbnail)> {
        self.marks
            .iter()
            .filter_map(|mark| {
                let mut file = [0_u16; 1024];
                let mut index = 0;
                let mut flags = 0;
                // SAFETY: `file` is written up to its length; the others are valid out pointers.
                unsafe {
                    mark.identifier
                        .GetOverlayInfo(&mut file, &raw mut index, &raw mut flags)
                }
                .ok()?;
                if flags & ISIOI_ICONFILE == 0 {
                    return None;
                }
                let index = if flags & ISIOI_ICONINDEX == 0 {
                    0
                } else {
                    index
                };
                let end = file.iter().position(|&unit| unit == 0)?;
                let file = shell_new::expand(&String::from_utf16_lossy(&file[..end]));
                // The largest there is: the mark is only a corner of it.
                let whole = icons::resource_icon(Path::new(&file), index, 256)?;
                Some((mark.at, corner(&whole, px)?))
            })
            .collect()
    }

    /// Which mark the item at `path` has, by its place in the list of classes.
    pub fn of(&self, path: &Path, attributes: u32) -> Option<usize> {
        let name = wide(path.as_os_str());
        self.marks
            .iter()
            .find(|mark| {
                // `S_OK` is yes and `S_FALSE` no, which both are a success: the plain wrapper
                // can't tell them apart.
                // SAFETY: `name` is NUL-terminated and the object is valid.
                let answer = unsafe {
                    (windows::core::Interface::vtable(&mark.identifier).IsMemberOf)(
                        windows::core::Interface::as_raw(&mark.identifier),
                        PCWSTR(name.as_ptr()),
                        attributes,
                    )
                };
                answer == windows::Win32::Foundation::S_OK
            })
            .map(|mark| mark.at)
    }
}

/// The attributes the item at `path` has now, to ask about it with; those it was listed with
/// (`listed`) where they can't be read. `None` when it is online-only: some programs read a file
/// to tell its mark, which would download it (#2836). They are read from its folder, which opens
/// nothing of the item.
pub fn attributes_now(path: &Path, listed: u32) -> Option<u32> {
    let now = crate::windows::fast_copy::entry_of(&arke_core::path::verbatim(path))
        .map_or(listed, |(_, attributes)| attributes);
    (!arke_core::entry::is_online_only(now)).then_some(now)
}

/// The part of `whole` that isn't empty, in a square `px` wide.
fn corner(whole: &Thumbnail, px: u32) -> Option<Thumbnail> {
    let width = whole.width as usize;
    let mut left = usize::MAX;
    let mut top = usize::MAX;
    let mut right = 0;
    let mut bottom = 0;
    for (at, pixel) in whole.rgba.as_chunks::<4>().0.iter().enumerate() {
        // Faint edges are left to the shrinking.
        if pixel[3] >= 16 {
            let (x, y) = (at % width, at / width);
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
        }
    }
    if left > right {
        return None;
    }
    let side = (right - left).max(bottom - top) + 1;
    let mut cut = Thumbnail {
        width: u32::try_from(side).ok()?,
        height: u32::try_from(side).ok()?,
        rgba: vec![0; side * side * 4],
    };
    // Centred in the square.
    let (dx, dy) = (
        (side - (right - left + 1)) / 2,
        (side - (bottom - top + 1)) / 2,
    );
    for y in top..=bottom {
        let from = (y * width + left) * 4;
        let row = &whole.rgba[from..from + (right - left + 1) * 4];
        let to = ((y - top + dy) * side + dx) * 4;
        cut.rgba[to..to + row.len()].copy_from_slice(row);
    }
    if cut.width <= px {
        return Some(cut);
    }
    let mut small = Thumbnail {
        width: px,
        height: px,
        rgba: vec![0; (px * px * 4) as usize],
    };
    small.draw_overlay(&cut, px);
    Some(small)
}

/// Wakes a thread that waits in [`wait`].
#[derive(Clone, Copy)]
pub struct Waker(u32);

impl Waker {
    /// For this thread.
    pub fn here() -> Self {
        let mut msg = MSG::default();
        // The result only says whether a message was waiting; the call is made for its side effect.
        // SAFETY: creates this thread's message queue, so messages can be posted to it from now on.
        let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE) };
        // SAFETY: plain thread id query.
        Self(unsafe { GetCurrentThreadId() })
    }

    /// Ends that thread's wait, or its next one.
    pub fn wake(self) {
        // Fails only once that thread is gone.
        // SAFETY: posts a message without pointers.
        let _ = unsafe { PostThreadMessageW(self.0, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// Waits until this thread is woken ([`Waker`]) or `longest` is over, and handles the messages
/// that came: objects on this thread may be called through them. False when the time was over.
pub fn wait(longest: Duration) -> bool {
    let millis = u32::try_from(longest.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: waits for messages only.
    let waited =
        unsafe { MsgWaitForMultipleObjectsEx(None, millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    let mut msg = MSG::default();
    // SAFETY: standard message loop; msg is a valid output buffer.
    while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        // Ignored: the answer says whether a character message was made, not an error.
        // SAFETY: msg came from PeekMessageW.
        let _ = unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: as above.
        unsafe { DispatchMessageW(&raw const msg) };
    }
    waited != WAIT_TIMEOUT
}

/// Posted for each notice of [`follow`]'s folder.
const WM_NOTICE: u32 = WM_APP + 1;

thread_local! {
    /// What this thread calls for a notice.
    static ON_NOTICE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Follows what programs tell the shell of the items in a folder, until dropped.
pub struct Following(u32);

impl Drop for Following {
    fn drop(&mut self) {
        // Fails only once the thread is gone.
        // SAFETY: posts a message without pointers to the thread `follow` started.
        let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// Calls `on_notice` when a program tells the shell that an item in `folder` changed how it looks,
/// as those with marks do so File Explorer asks them again. Called on a thread of its own; the
/// notices that come together make as many calls. `None` when Windows can't tell of the folder.
/// Background thread: naming the folder may read it.
pub fn follow(folder: &Path, on_notice: impl Fn() + Send + 'static) -> Option<Following> {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let folder = folder.to_path_buf();
    std::thread::Builder::new()
        .name("overlay-notices".into())
        .spawn(move || {
            let Ok(_com) = Com::init() else { return };
            ON_NOTICE.with_borrow_mut(|call| *call = Some(Box::new(on_notice)));
            let Some((window, registered)) = register(&folder) else {
                return;
            };
            // SAFETY: plain thread id query.
            let _ = started_tx.send(unsafe { GetCurrentThreadId() });
            let mut msg = MSG::default();
            // SAFETY: standard message loop; msg is a valid output buffer.
            while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
                // SAFETY: msg came from GetMessageW.
                unsafe { DispatchMessageW(&raw const msg) };
            }
            // Ignored: both end with this thread anyway.
            // SAFETY: undoes the registration of `register`.
            let _ = unsafe { SHChangeNotifyDeregister(registered) };
            // SAFETY: this thread made the window.
            let _ = unsafe { DestroyWindow(window) };
        })
        .ok()?;
    // Fails when the thread ended without it.
    started_rx.recv().ok().map(Following)
}

/// Asks for the notices of `folder`, to a window of this thread.
fn register(folder: &Path) -> Option<(HWND, u32)> {
    let name = wide(folder.as_os_str());
    let mut item = Pidl(std::ptr::null_mut());
    // SAFETY: the name is NUL-terminated, and `item` a valid out pointer that frees it.
    unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut item.0, 0, None) }.ok()?;
    let class = windows::core::w!("ArkeOverlayNotices");
    // SAFETY: the module handle of this executable; not freed.
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(notice_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: registers a window class of this module (twice fails harmlessly); the window
    // procedure is defined below and the class name is a static string.
    unsafe { RegisterClassW(&raw const wc) };
    // SAFETY: creates a message-only window of the class registered above on this thread.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )
    }
    .ok()?;
    let entry = SHChangeNotifyEntry {
        pidl: item.0,
        fRecursive: false.into(),
    };
    let events = SHCNE_UPDATEITEM.0 | SHCNE_ATTRIBUTES.0 | SHCNE_UPDATEDIR.0;
    // SAFETY: our own window gets WM_NOTICE; `entry` is read during the call.
    let registered = unsafe {
        SHChangeNotifyRegister(
            window,
            SHCNRF_ShellLevel | SHCNRF_NewDelivery,
            events.cast_signed(),
            WM_NOTICE,
            1,
            &raw const entry,
        )
    };
    if registered == 0 {
        log::info!("{}: no shell notices", folder.display());
        // SAFETY: made above.
        let _ = unsafe { DestroyWindow(window) };
        return None;
    }
    Some((window, registered))
}

unsafe extern "system" fn notice_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NOTICE {
        // What it is about isn't looked at, only given back.
        // SAFETY: w and l are what the shell posted for this notice, locked once.
        let lock = unsafe {
            SHChangeNotification_Lock(
                HANDLE(wparam.0 as *mut std::ffi::c_void),
                lparam.0 as u32,
                None,
                None,
            )
        };
        if !lock.is_invalid() {
            // Unlocking only fails for a handle that isn't a lock.
            // SAFETY: releases the lock taken above, once.
            let _ = unsafe { SHChangeNotification_Unlock(lock) };
        }
        ON_NOTICE.with_borrow(|call| {
            if let Some(call) = call {
                call();
            }
        });
        return LRESULT(0);
    }
    // SAFETY: passes on the message as it came.
    unsafe { DefWindowProcW(window, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a program tells the shell of an item in the folder is heard, and nothing more once it
    /// is let go of.
    #[test]
    #[ignore = "uses the shell's change notifications, delivered by explorer.exe"]
    fn notices_of_a_folder_are_heard() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        let (heard_tx, heard_rx) = std::sync::mpsc::channel();
        let following = follow(folder.path(), move || {
            let _ = heard_tx.send(());
        });
        let following = following.expect("Windows tells of a folder on the disk");
        crate::windows::shell_notify::tell_updated(std::slice::from_ref(&file));
        heard_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the notice is heard");
        drop(following);
        // The thread ends, and what it called with it.
        while heard_rx.recv_timeout(Duration::from_secs(20)).is_ok() {}
        assert_eq!(
            heard_rx.recv_timeout(Duration::from_secs(20)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn classes_are_grouped_by_their_program() {
        let class = |dll: &str, class: &str| (PathBuf::from(dll), class.to_owned());
        let found = grouped(
            [
                class(r"C:\Drive\ext.dll", "{1}"),
                class(r"C:\Windows\System32\shell32.dll", "{2}"),
                class(r"c:\drive\EXT.dll", "{3}"),
                class(
                    r"C:\Common Files\TortoiseOverlays\TortoiseOverlays.dll",
                    "{4}",
                ),
                class(r"C:\Users\a\OneDrive\FileSyncShell64.dll", "{5}"),
                class(r"C:\Drive\ext.dll", "{1}"),
            ]
            .into_iter(),
        );
        let classes: Vec<_> = found.iter().map(|c| c.classes.join(" ")).collect();
        assert_eq!(classes, ["{1} {3}", "{4}"]);
        assert!(!found[0].marks_versions());
        assert!(found[1].marks_versions());
    }

    #[test]
    fn a_mark_is_cut_out_of_its_corner() {
        let mut whole = Thumbnail {
            width: 8,
            height: 8,
            rgba: vec![0; 8 * 8 * 4],
        };
        // Three wide and two high, in the bottom left.
        for (x, y) in [(0, 6), (1, 6), (2, 6), (0, 7), (1, 7), (2, 7)] {
            whole.rgba[(y * 8 + x) * 4..][..4].copy_from_slice(&[10, 20, 30, 255]);
        }
        let cut = corner(&whole, 16).unwrap();
        assert_eq!((cut.width, cut.height), (3, 3));
        let opaque = cut.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] == 255);
        assert_eq!(opaque.count(), 6);
        assert_eq!(corner(&whole, 2).map(|small| small.width), Some(2));
        whole.rgba.fill(0);
        assert!(corner(&whole, 16).is_none(), "an empty icon has no mark");
    }

    /// Reads what this PC has registered; none of it is loaded.
    #[test]
    fn the_registered_ones_are_read() {
        for component in components() {
            assert!(!component.classes.is_empty());
            assert!(!is_left_out(&file_name(&component.dll)));
        }
    }
}
