// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files on the clipboard with delayed rendering.
//!
//! Copy and cut used to build a shell data object, which parses every path
//! (`SHParseDisplayName`), and flush it so all formats were rendered at once. With thousands of
//! files that takes seconds. Now `CF_HDROP` and `Preferred DropEffect` are put on the clipboard
//! at once (cheap: one buffer of paths), and `Shell IDList Array` is promised and rendered only
//! when a program asks for it (`WM_RENDERFORMAT`), so a paste into Explorer, Arke or an editor,
//! which read `CF_HDROP`, never pays for it.
//!
//! The clipboard owner is a hidden window on a thread of its own that keeps pumping messages for
//! the life of the process, because Windows sends the render requests to it. Before Arke exits,
//! [`render_all_now`] renders what was not asked for yet, so the formats outlive the process.
//! For paths on a network share, where parsing can take seconds, the ID list is made ahead of time,
//! right after the files are on the clipboard, so another program's paste doesn't wait for it. Never
//! before: until then a paste would get what was copied earlier.
//!
//! Other programs wait on this thread (#1888): one that takes the clipboard (a copy anywhere, a
//! Remote Desktop connection passing on what was copied in the session) can't go on until the old
//! owner was told (`WM_DESTROYCLIPBOARD`, sent and waited for), and one that pastes waits for its
//! render. So the thread stays out of EcoQoS, which the process is in while it waits in the
//! background; it answers such messages between the paths while it makes an ID list
//! ([`answer_sent_messages`]); and it never holds the clipboard open while it makes one. Once
//! Arke's last window closes, what was promised is made and put there ([`render_all_soon`]), so
//! the clipboard no longer depends on a process in the background.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    EmptyClipboard, GetClipboardOwner, GetClipboardSequenceNumber, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PM_NOREMOVE,
    PM_QS_SENDMESSAGE, PeekMessageW, PostMessageW, RegisterClassW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
    WM_RENDERFORMAT, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use super::clipboard::{OpenedClipboard, drop_effect_format, hdrop_bytes};
use super::{Com, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, Global};
use crate::error::PlatformError;
use crate::types::ClipboardFiles;

/// A format this module puts on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    /// `CF_HDROP`: the paths.
    Hdrop,
    /// `Preferred DropEffect`: copy or move.
    DropEffect,
    /// `Shell IDList Array`: shell IDs, which take parsing every path.
    IdList,
    /// `FileNameW`: the path, only when there is exactly one (as Explorer offers it).
    FileNameW,
}

/// The formats only promised when files are put on the clipboard: asked for later through
/// `WM_RENDERFORMAT`.
const LAZY_FORMATS: [Format; 1] = [Format::IdList];

/// Builds the bytes of a Shell IDList Array for these paths, asking before each one whether to go
/// on; `None` if it was told to stop or a path can't be parsed.
type IdListBuilder = Rc<dyn Fn(&[PathBuf], &dyn Fn() -> bool) -> Option<Vec<u8>>>;

/// What goes on the clipboard for one copy or cut, and when each part is made.
pub(super) struct Payload {
    paths: Vec<PathBuf>,
    cut: bool,
    /// Make the ID list ahead of time instead of when asked for.
    ids_ahead: bool,
    build_ids: IdListBuilder,
    ids: Ids,
    /// The ID list is on the clipboard, not only promised.
    ids_given: bool,
}

/// Whether the ID list was made yet.
enum Ids {
    NotMade,
    /// Made, or `None` if it could not be.
    Made(Option<Vec<u8>>),
}

impl Payload {
    pub(super) fn new(
        paths: Vec<PathBuf>,
        cut: bool,
        ids_ahead: bool,
        build_ids: IdListBuilder,
    ) -> Self {
        Self {
            paths,
            cut,
            ids_ahead,
            build_ids,
            ids: Ids::NotMade,
            ids_given: false,
        }
    }

    /// The formats to put on the clipboard now, with their bytes.
    pub(super) fn immediate(&self) -> Vec<(Format, Vec<u8>)> {
        let mut formats = vec![
            (Format::Hdrop, hdrop_bytes(&self.paths)),
            (Format::DropEffect, drop_effect_bytes(self.cut)),
        ];
        if let [only] = self.paths.as_slice() {
            formats.push((Format::FileNameW, file_name_bytes(only)));
        }
        formats
    }

    /// The lazy formats nobody has asked for yet (what must still be rendered before exit).
    pub(super) fn pending(&self) -> Vec<Format> {
        LAZY_FORMATS
            .iter()
            .copied()
            .filter(|f| *f != Format::IdList || !self.ids_given)
            .collect()
    }

    /// `format` is on the clipboard now.
    pub(super) fn given(&mut self, format: Format) {
        self.ids_given |= format == Format::IdList;
    }

    /// What makes the ID list ahead of time: the builder and the paths; `None` when it isn't to be
    /// (only a server's files' are, unless `all`), or was made.
    fn ids_to_make(&self, all: bool) -> Option<(IdListBuilder, Vec<PathBuf>)> {
        ((self.ids_ahead || all) && matches!(self.ids, Ids::NotMade))
            .then(|| (Rc::clone(&self.build_ids), self.paths.clone()))
    }

    /// The bytes of a lazy format, made on the first call and kept.
    pub(super) fn render(&mut self, format: Format) -> Option<Vec<u8>> {
        match format {
            Format::Hdrop => Some(hdrop_bytes(&self.paths)),
            Format::DropEffect => Some(drop_effect_bytes(self.cut)),
            Format::FileNameW => self.paths.first().map(|p| file_name_bytes(p)),
            Format::IdList => {
                if matches!(self.ids, Ids::NotMade) {
                    self.ids = Ids::Made((self.build_ids)(&self.paths, &|| true));
                }
                match &self.ids {
                    Ids::Made(ids) => ids.clone(),
                    Ids::NotMade => None,
                }
            }
        }
    }
}

/// `Preferred DropEffect`: Explorer uses copy and link for a copy, and move for a cut.
pub(super) fn drop_effect_bytes(cut: bool) -> Vec<u8> {
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    effect.to_le_bytes().to_vec()
}

/// `FileNameW`: one NUL-terminated wide path.
pub(super) fn file_name_bytes(path: &std::path::Path) -> Vec<u8> {
    arke_core::wide(path.as_os_str())
        .iter()
        .flat_map(|u| u.to_le_bytes())
        .collect()
}

/// A Shell IDList Array (CIDA): the item count, then the offsets of the folder's ID list and each
/// item's from the start, then the lists themselves. IDs are given with their terminators.
pub(super) fn cida_bytes(folder: &[u8], items: &[Vec<u8>]) -> Vec<u8> {
    let header = 4 + 4 * (items.len() + 1);
    let mut bytes =
        Vec::with_capacity(header + folder.len() + items.iter().map(Vec::len).sum::<usize>());
    bytes.extend_from_slice(&(items.len() as u32).to_le_bytes());
    let mut offset = header;
    for list in std::iter::once(folder).chain(items.iter().map(Vec::as_slice)) {
        bytes.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += list.len();
    }
    bytes.extend_from_slice(folder);
    for item in items {
        bytes.extend_from_slice(item);
    }
    bytes
}

/// The Win32 clipboard format number of a format.
fn format_id(format: Format) -> u32 {
    match format {
        Format::Hdrop => u32::from(CF_HDROP.0),
        Format::DropEffect => drop_effect_format(),
        // SAFETY: the argument is a static wide string.
        Format::FileNameW => unsafe { RegisterClipboardFormatW(w!("FileNameW")) },
        // SAFETY: the argument is a static wide string.
        Format::IdList => unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) },
    }
}

/// Shell IDs for the paths as a CIDA, the way Explorer's folder hands out its items: the folder
/// plus one-level child IDs when all items share a folder, else the desktop plus full IDs. The
/// same shape as [`super::drag::drag_data_object`] gives a drag. `None` as soon as `go_on` says no,
/// or if a path can't be parsed.
fn ids_for_paths(paths: &[PathBuf], go_on: &dyn Fn() -> bool) -> Option<Vec<u8>> {
    if let Some(folder) = super::drag::common_parent(paths) {
        match ids_in_folder(folder, paths, go_on) {
            Some(bytes) => return Some(bytes),
            None if !go_on() => return None,
            // A name the folder can't parse: each whole path, as before.
            None => {}
        }
    }
    ids_by_whole_paths(paths, go_on)
}

/// [`ids_for_paths`] for items that share `folder`: the folder parsed once, then each item by its
/// name in it. Parsing each whole path asks about every folder on the way again, for every item
/// (20,000 files in one folder took 35 s so on a PC with real-time antivirus). The same IDs: the
/// folder's, and each item's one-level ID in it. `None` if told to stop or a name can't be parsed.
fn ids_in_folder(
    folder: &std::path::Path,
    paths: &[PathBuf],
    go_on: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ILGetSize, IShellFolder, SHGetDesktopFolder, SHParseDisplayName,
    };
    use windows::core::HSTRING;
    /// An ID list the shell allocated, freed on drop.
    struct Id(*mut ITEMIDLIST);
    impl Drop for Id {
        fn drop(&mut self) {
            // SAFETY: allocated with CoTaskMemAlloc by the shell (SHParseDisplayName,
            // ParseDisplayName); freed once.
            unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
        }
    }
    impl Id {
        fn bytes(&self) -> Vec<u8> {
            // SAFETY: a valid, zero-terminated list, alive while its bytes are copied.
            let size = unsafe { ILGetSize(Some(self.0.cast_const())) } as usize;
            // SAFETY: ILGetSize gave the list's length with the terminator.
            unsafe { std::slice::from_raw_parts(self.0.cast::<u8>(), size) }.to_vec()
        }
    }
    let mut id = std::ptr::null_mut();
    // SAFETY: the name is NUL-terminated; id is an out variable, owned right after on success.
    unsafe {
        SHParseDisplayName(
            &HSTRING::from(folder.as_os_str()),
            None,
            &raw mut id,
            0,
            None,
        )
    }
    .ok()?;
    let folder_id = Id(id);
    // SAFETY: no arguments; COM is up on the owner thread.
    let desktop = unsafe { SHGetDesktopFolder() }.ok()?;
    // SAFETY: the desktop folder binds any absolute ID list; folder_id lives through the call.
    let shell_folder: IShellFolder =
        unsafe { desktop.BindToObject(folder_id.0.cast_const(), None) }.ok()?;
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        if !go_on() {
            return None;
        }
        let mut child = std::ptr::null_mut();
        // SAFETY: the name is NUL-terminated; child is a valid out pointer, owned right after.
        unsafe {
            shell_folder.ParseDisplayName(
                HWND::default(),
                None,
                &HSTRING::from(path.file_name()?),
                None,
                &raw mut child,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        items.push(Id(child).bytes());
    }
    Some(cida_bytes(&folder_id.bytes(), &items))
}

/// [`ids_for_paths`] by parsing each whole path.
fn ids_by_whole_paths(paths: &[PathBuf], go_on: &dyn Fn() -> bool) -> Option<Vec<u8>> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ILFindLastID, ILGetSize, IPersistFolder2, SHBindToParent, SHParseDisplayName,
    };
    struct Pidls(Vec<*mut ITEMIDLIST>);
    impl Drop for Pidls {
        fn drop(&mut self) {
            for pidl in &self.0 {
                // SAFETY: allocated with CoTaskMemAlloc (SHParseDisplayName, GetCurFolder);
                // freed once each.
                unsafe { CoTaskMemFree(Some(pidl.cast_const().cast())) };
            }
        }
    }
    let bytes_of = |pidl: *const ITEMIDLIST| {
        // SAFETY: pidl is a valid, zero-terminated list that stays alive (Pidls).
        let size = unsafe { ILGetSize(Some(pidl)) } as usize;
        // SAFETY: ILGetSize gave the list's length with the terminator, and the list stays
        // alive while the bytes are copied.
        unsafe { std::slice::from_raw_parts(pidl.cast::<u8>(), size) }.to_vec()
    };
    if paths.is_empty() {
        return None;
    }
    let mut pidls = Pidls(Vec::with_capacity(paths.len() + 1));
    for path in paths {
        if !go_on() {
            return None;
        }
        let name = arke_core::wide(path.as_os_str());
        let mut pidl = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is an out variable, owned by Pidls on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }.ok()?;
        pidls.0.push(pidl);
    }
    let folder = super::drag::common_parent(paths).and_then(|_| {
        // SAFETY: the first item's PIDL is valid (Pidls owns it).
        let parent = unsafe { SHBindToParent::<IPersistFolder2>(pidls.0[0].cast_const(), None) };
        let pidl = parent
            // SAFETY: plain call on a valid folder; the folder's copy of its own ID is
            // CoTaskMemAlloc'ed and freed with the others (Pidls).
            .and_then(|folder| unsafe { folder.GetCurFolder() })
            .ok()?;
        pidls.0.push(pidl);
        Some(pidl)
    });
    Some(if let Some(folder) = folder {
        let items: Vec<Vec<u8>> = pidls.0[..paths.len()]
                .iter()
                // SAFETY: the item's PIDL is valid; its last ID points into it.
                .map(|p| bytes_of(unsafe { ILFindLastID(p.cast_const()) }))
                .collect();
        cida_bytes(&bytes_of(folder.cast_const()), &items)
    } else {
        // The desktop (just a terminator) as the folder, so full IDs are its children.
        let items: Vec<Vec<u8>> = pidls.0.iter().map(|p| bytes_of(p.cast_const())).collect();
        cida_bytes(&[0, 0], &items)
    })
}

// ───────────────────────── The clipboard owner ─────────────────────────

/// Work for the owner thread.
enum Request {
    /// Put these files on the clipboard.
    Set {
        paths: Vec<PathBuf>,
        cut: bool,
        reply: flume::Sender<Result<u32, PlatformError>>,
    },
    /// Render every promised format that was not asked for yet.
    RenderAll { reply: flume::Sender<()> },
    /// Run this here: remote items' data object lives on this thread (`remote_clip`).
    Run(Box<dyn FnOnce() + Send>),
}

/// The owner thread, as the other threads see it.
struct Owner {
    /// The owner window (an address, to cross threads).
    hwnd: usize,
    requests: flume::Sender<Request>,
}

impl Owner {
    const fn window(&self) -> HWND {
        HWND(std::ptr::with_exposed_provenance_mut(self.hwnd))
    }

    fn send(&self, request: Request) -> Result<(), PlatformError> {
        if let Err(err) = self.requests.send(request) {
            log::info!("clipboard owner thread is gone: {err}");
            return Err(PlatformError::ClipboardBusy);
        }
        // SAFETY: posts a message to a window of the owner thread; failure means it is gone.
        unsafe { PostMessageW(Some(self.window()), WM_APP, WPARAM(0), LPARAM(0)) }.map_err(|err| {
            log::info!("clipboard owner window is gone: {err}");
            PlatformError::ClipboardBusy
        })
    }
}

static OWNER: OnceLock<Option<Owner>> = OnceLock::new();

/// The files the owner window put on the clipboard, until another program replaces them.
static GIVEN: Mutex<Option<ClipboardFiles>> = Mutex::new(None);

/// The files Arke put on the clipboard, while its owner window still owns it: what Arke's own paste
/// takes without opening the clipboard. A program that asks for a promised format holds the
/// clipboard open until it is rendered (the ID list of 20,000 files took 35 s on a PC with
/// real-time antivirus), and a paste that tried to open it meanwhile failed as busy. `None` once
/// another program put something there: emptying the clipboard made it the owner.
pub(super) fn own_files() -> Option<ClipboardFiles> {
    let owner = OWNER.get()?.as_ref()?;
    // SAFETY: only asks which window owns the clipboard; it isn't opened.
    if unsafe { GetClipboardOwner() }.ok()? != owner.window() {
        return None;
    }
    GIVEN.lock().clone()
}

fn owner() -> Option<&'static Owner> {
    OWNER
        .get_or_init(|| {
            let (ready_tx, ready_rx) = flume::bounded(1);
            std::thread::Builder::new()
                .name("clipboard-owner".into())
                .spawn(move || owner_main(&ready_tx))
                .ok()?;
            ready_rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
        })
        .as_ref()
}

thread_local! {
    /// What this thread's clipboard window owns, while it owns the clipboard.
    static STATE: RefCell<Option<Rc<RefCell<Payload>>>> = const { RefCell::new(None) };
    /// The owner thread's work queue.
    static QUEUE: RefCell<Option<flume::Receiver<Request>>> = const { RefCell::new(None) };
    /// The owner thread is working through its queue.
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

fn current() -> Option<Rc<RefCell<Payload>>> {
    STATE.with(|s| s.borrow().clone())
}

/// The owner thread: COM, the window, and messages until the process ends.
fn owner_main(ready: &flume::Sender<Option<Owner>>) {
    // Other programs wait for its answers, also while Arke waits in the background (#1888). It
    // sleeps until they ask, so this costs nothing meanwhile.
    crate::windows::opt_out_of_ecoqos("clipboard owner");
    let Ok(_com) = Com::init() else {
        let _ = ready.send(None);
        return;
    };
    let Some(hwnd) = create_window() else {
        let _ = ready.send(None);
        return;
    };
    let (requests, queue) = flume::unbounded();
    QUEUE.with(|q| *q.borrow_mut() = Some(queue));
    let _ = ready.send(Some(Owner {
        hwnd: hwnd.0.expose_provenance(),
        requests,
    }));
    let mut msg = MSG::default();
    // SAFETY: the standard message loop of the thread that owns the window; msg is a valid out
    // pointer. GetMessageW is positive until WM_QUIT (never posted) and -1 on error, which also
    // ends it.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
        // The result only says whether a character message was posted; nothing to do either way.
        // SAFETY: msg came from GetMessageW.
        let _ = unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: msg came from GetMessageW.
        unsafe { DispatchMessageW(&raw const msg) };
    }
}

fn create_window() -> Option<HWND> {
    // SAFETY: the module handle of this executable; not freed.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("ArkeClipboardOwner"),
        ..Default::default()
    };
    // 0 if it exists already, which is fine: the window is created either way.
    // SAFETY: registers a window class with a window procedure of this module; the class name is
    // a static string.
    unsafe { RegisterClassW(&raw const class) };
    // SAFETY: creates a message-only window of the class registered above on this thread; the
    // strings are static.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("ArkeClipboardOwner"),
            w!("arke-clipboard"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            on_render_format(wparam.0 as u32);
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            render_pending(hwnd);
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            STATE.with(|s| *s.borrow_mut() = None);
            *GIVEN.lock() = None;
            LRESULT(0)
        }
        WM_APP => {
            drain(hwnd);
            LRESULT(0)
        }
        // SAFETY: the default handling of a message this window doesn't take.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn drain(hwnd: HWND) {
    let Some(queue) = QUEUE.with(|q| q.borrow().clone()) else {
        return;
    };
    // Parsing paths can dispatch messages, this one too. A request that comes in meanwhile waits for
    // its turn in the loop below: were it done here, the copy before it would go on the clipboard
    // after it.
    if DRAINING.replace(true) {
        return;
    }
    loop {
        match queue.try_recv() {
            Ok(Request::Set { paths, cut, reply }) => {
                let _ = reply.send(set_on_owner(hwnd, paths, cut));
            }
            Ok(Request::RenderAll { reply }) => {
                render_pending(hwnd);
                let _ = reply.send(());
            }
            Ok(Request::Run(job)) => job(),
            Err(_) if make_ids_ahead(false, &|| queue.is_empty()) => {}
            Err(_) => break,
        }
    }
    DRAINING.set(false);
}

/// Answers the messages other threads and programs sent this thread and wait for, without taking
/// any message that was posted. Called between the paths while an ID list is made, which takes
/// seconds for many files or a server's: meanwhile a program that takes the clipboard waits for
/// `WM_DESTROYCLIPBOARD`, and one that pastes for `WM_RENDERFORMAT` (#1888).
fn answer_sent_messages() {
    let mut msg = MSG::default();
    // Its result says whether a posted message is waiting, which is left for the message loop.
    // SAFETY: msg is a valid out buffer; with PM_NOREMOVE nothing is taken from the queue, and
    // PM_QS_SENDMESSAGE handles only the messages sent to this thread's windows.
    let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
}

/// Whether `payload` is still what the clipboard holds and its ID list isn't made yet: a message
/// answered while it was being made may have replaced it (another program took the clipboard) or
/// made the list itself (a paste asked for it).
fn still_to_make(payload: &Rc<RefCell<Payload>>) -> bool {
    current().is_some_and(|now| Rc::ptr_eq(&now, payload))
        && payload
            .try_borrow()
            .is_ok_and(|p| matches!(p.ids, Ids::NotMade))
}

/// Makes the ID list of the files on the clipboard if it is to be made ahead of time (or `all`:
/// whatever the files), while `go_on` says so. Sent messages are answered between the paths. `false`
/// when there was nothing to make.
fn make_ids_ahead(all: bool, go_on: &dyn Fn() -> bool) -> bool {
    let Some(payload) = current() else {
        return false;
    };
    let Some((build, paths)) = payload.borrow().ids_to_make(all) else {
        return false;
    };
    let wanted = || {
        answer_sent_messages();
        go_on() && still_to_make(&payload)
    };
    // The payload isn't borrowed meanwhile: a program may ask for the list from in here.
    let ids = build(&paths, &wanted);
    if still_to_make(&payload) && (ids.is_some() || go_on()) {
        payload.borrow_mut().ids = Ids::Made(ids);
    }
    true
}

/// Whether a `SetClipboardData` promise (a null handle) worked: it returns NULL by design, so
/// only a NULL together with a nonzero last error is a failure.
const fn promise_failed(returned_null: bool, last_error: u32) -> Option<u32> {
    if returned_null && last_error != 0 {
        Some(last_error)
    } else {
        None
    }
}

unsafe extern "system" {
    /// The raw call: the `windows` wrapper turns the NULL a promise returns into an error.
    #[link_name = "SetClipboardData"]
    fn set_clipboard_data_raw(format: u32, mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

/// Promises `format` (delayed rendering): the data is asked for with `WM_RENDERFORMAT`.
fn promise(format: u32) -> Result<(), PlatformError> {
    use windows::Win32::Foundation::{GetLastError, SetLastError, WIN32_ERROR};
    // SAFETY: plain call; the last error is cleared first so a NULL return can be told from a
    // failure.
    unsafe { SetLastError(WIN32_ERROR(0)) };
    // SAFETY: the clipboard is open for this window; a null handle is the promise.
    let returned = unsafe { set_clipboard_data_raw(format, std::ptr::null_mut()) };
    // SAFETY: plain call, on the same thread right after the call it reports on.
    let last_error = unsafe { GetLastError() }.0;
    let failed = promise_failed(returned.is_null(), last_error);
    match failed {
        None => Ok(()),
        Some(code) => {
            Err(windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(code)).into())
        }
    }
}

/// Hands `bytes` to the clipboard (open, or inside `WM_RENDERFORMAT`) as `format`.
fn put(format: Format, bytes: &[u8]) -> Result<(), PlatformError> {
    let mut mem = Global::new(bytes)?;
    // SAFETY: the clipboard is open (or being rendered into); after SetClipboardData succeeds
    // the system owns the memory, hence release.
    unsafe { SetClipboardData(format_id(format), mem.handle()) }?;
    mem.release();
    Ok(())
}

fn set_on_owner(hwnd: HWND, paths: Vec<PathBuf>, cut: bool) -> Result<u32, PlatformError> {
    if paths.is_empty() {
        return Err(PlatformError::ClipboardEmpty);
    }
    let ahead = paths.iter().any(|p| crate::windows::is_network_path(p));
    // Known again only once they are on the clipboard.
    *GIVEN.lock() = None;
    let given = ClipboardFiles {
        paths: paths.clone(),
        cut,
    };
    let payload = Payload::new(paths, cut, ahead, Rc::new(ids_for_paths));
    let immediate = payload.immediate();
    let shared = Rc::new(RefCell::new(payload));
    let result = (|| -> Result<(), PlatformError> {
        let _clipboard = OpenedClipboard::open(Some(hwnd))?;
        // SAFETY: the clipboard is open for this window. Emptying it tells the previous
        // owner (maybe this window: WM_DESTROYCLIPBOARD), so the state is set after it.
        unsafe { EmptyClipboard() }?;
        STATE.with(|s| *s.borrow_mut() = Some(Rc::clone(&shared)));
        for (format, bytes) in &immediate {
            put(*format, bytes)?;
        }
        for format in LAZY_FORMATS {
            promise(format_id(format))?;
        }
        Ok(())
    })();
    if result.is_err() {
        STATE.with(|s| *s.borrow_mut() = None);
    }
    result?;
    *GIVEN.lock() = Some(given);
    // SAFETY: only reads the sequence number.
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// A program asked for a promised format; the clipboard is already open for it.
fn on_render_format(cf: u32) {
    let Some(payload) = current() else {
        return;
    };
    // Parsing can pump messages; a request that arrives meanwhile gets nothing.
    let Ok(mut payload) = payload.try_borrow_mut() else {
        return;
    };
    for format in LAZY_FORMATS {
        if format_id(format) == cf
            && let Some(bytes) = payload.render(format)
        {
            match put(format, &bytes) {
                Ok(()) => payload.given(format),
                // The program that asked gets nothing; there is no one to report to inside its
                // paste.
                Err(err) => {
                    log::warn!("clipboard: rendering {format:?} on request failed: {err}");
                }
            }
        }
    }
}

/// Renders the promised formats nobody asked for and puts them on the clipboard, while this window
/// still owns it (`WM_RENDERALLFORMATS`, before exit, or once Arke waits in the background).
///
/// They are made first, with the clipboard closed: the ID list of thousands of files takes
/// seconds, and every other program that opens the clipboard meanwhile would fail or wait (#1888).
/// It is opened only to put what was made.
fn render_pending(hwnd: HWND) {
    make_ids_ahead(true, &|| true);
    let Some(payload) = current() else {
        return;
    };
    let Ok(mut payload) = payload.try_borrow_mut() else {
        return;
    };
    // Made above, so this is quick.
    let rendered: Vec<(Format, Vec<u8>)> = payload
        .pending()
        .into_iter()
        .filter_map(|format| payload.render(format).map(|bytes| (format, bytes)))
        .collect();
    if rendered.is_empty() {
        return;
    }
    let Ok(_clipboard) = OpenedClipboard::open(Some(hwnd)) else {
        return;
    };
    // SAFETY: only asks who owns the open clipboard.
    if unsafe { GetClipboardOwner() }.ok() != Some(hwnd) {
        return;
    }
    for (format, bytes) in rendered {
        // Rendering before the owner goes away has no caller to report to; the format is just
        // missing from the clipboard afterwards.
        match put(format, &bytes) {
            Ok(()) => payload.given(format),
            Err(err) => {
                log::warn!("clipboard: rendering {format:?} ahead of time failed: {err}");
            }
        }
    }
}

/// Puts the files on the clipboard: paths and drop effect now, shell IDs when asked for.
/// Background thread.
pub(super) fn set(files: &ClipboardFiles) -> Result<u32, PlatformError> {
    let owner = owner().ok_or(PlatformError::ClipboardBusy)?;
    let (reply, answer) = flume::bounded(1);
    owner.send(Request::Set {
        paths: files.paths.clone(),
        cut: files.cut,
        reply,
    })?;
    answer.recv().map_err(|err| {
        log::info!("clipboard owner did not answer: {err}");
        PlatformError::ClipboardBusy
    })?
}

/// Runs `job` on the owner thread, which pumps messages for the life of the process, and waits
/// for its answer, `wait` at most. `start`: start the thread if it isn't running yet (else this
/// fails). Background thread.
pub fn on_owner<T: Send + 'static>(
    start: bool,
    wait: Duration,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, PlatformError> {
    let owner = if start {
        owner()
    } else {
        OWNER.get().and_then(Option::as_ref)
    }
    .ok_or(PlatformError::ClipboardBusy)?;
    let (reply, answer) = flume::bounded(1);
    owner.send(Request::Run(Box::new(move || {
        let _ = reply.send(job());
    })))?;
    answer.recv_timeout(wait).map_err(|err| {
        log::info!("clipboard owner did not answer: {err}");
        PlatformError::ClipboardBusy
    })
}

/// Before Arke exits: renders what no program asked for yet, so every format outlives the process.
/// Waits at most a few seconds; does nothing if Arke never put files on the clipboard.
pub(super) fn render_all_now() {
    let Some(Some(owner)) = OWNER.get() else {
        return;
    };
    let (reply, answer) = flume::bounded(1);
    if owner.send(Request::RenderAll { reply }).is_ok() {
        let _ = answer.recv_timeout(Duration::from_secs(5));
    }
}

/// Once Arke's last window closed: renders what no program asked for yet, on the owner thread,
/// without waiting for it. Then a program reading the clipboard while Arke waits in the background
/// gets every format from the clipboard itself (#1888). Does nothing if Arke never put files on
/// the clipboard; any thread.
pub(super) fn render_all_soon() {
    let Some(Some(owner)) = OWNER.get() else {
        return;
    };
    // Nobody waits for the answer.
    let (reply, _) = flume::bounded(1);
    let _ = owner.send(Request::RenderAll { reply });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Vec<PathBuf> {
        vec![
            PathBuf::from(r"C:\a\x.txt"),
            PathBuf::from(r"C:\a\y 報告.txt"),
        ]
    }

    /// A payload whose ID list builder counts its calls, and stops when told to.
    fn counted(ahead: bool, ok: bool) -> (Payload, Rc<Cell<usize>>) {
        let calls = Rc::new(Cell::new(0));
        let seen = Rc::clone(&calls);
        let build: IdListBuilder = Rc::new(move |_, go_on| {
            seen.set(seen.get() + 1);
            (ok && go_on()).then(|| vec![1, 2, 3])
        });
        (Payload::new(paths(), false, ahead, build), calls)
    }

    /// A server's files too: parsing those takes longest, and a paste meanwhile would get what was
    /// on the clipboard before.
    #[test]
    fn paths_and_effect_go_on_at_once_and_ids_are_promised() {
        for ahead in [false, true] {
            let (payload, calls) = counted(ahead, true);
            let immediate = payload.immediate();
            let formats: Vec<Format> = immediate.iter().map(|(f, _)| *f).collect();
            assert_eq!(formats, [Format::Hdrop, Format::DropEffect]);
            assert_eq!(payload.pending(), [Format::IdList]);
            assert_eq!(immediate[0].1, hdrop_bytes(&paths()));
            assert_eq!(calls.get(), 0, "nothing was parsed to put the files on");
        }
    }

    #[test]
    fn the_ids_are_made_when_first_asked_for_and_only_once() {
        let (mut payload, calls) = counted(false, true);
        assert_eq!(payload.pending(), [Format::IdList]);
        assert_eq!(payload.render(Format::IdList), Some(vec![1, 2, 3]));
        assert_eq!(calls.get(), 1);
        assert_eq!(payload.render(Format::IdList), Some(vec![1, 2, 3]));
        assert_eq!(calls.get(), 1, "a second paste reuses them");
        payload.given(Format::IdList);
        assert!(
            payload.pending().is_empty(),
            "nothing is left to render at exit"
        );
    }

    #[test]
    fn what_was_never_asked_for_is_still_pending_at_exit() {
        let (payload, calls) = counted(false, true);
        let _ = payload.immediate();
        assert_eq!(payload.pending(), [Format::IdList]);
        assert_eq!(calls.get(), 0);
    }

    /// A request that comes in while one is worked on (parsing paths dispatches messages) is done
    /// after it. Done in the middle, a copy of 32 files from a slow server went on the clipboard
    /// before the copy of one file it came after, which then replaced it.
    #[test]
    fn requests_are_done_in_order_even_if_one_dispatches_the_next() {
        let (requests, queue) = flume::unbounded();
        QUEUE.with(|q| *q.borrow_mut() = Some(queue));
        let (note, done) = flume::unbounded();
        let (next, later) = (requests.clone(), note.clone());
        let first = move || {
            let job = move || later.send("second").unwrap();
            next.send(Request::Run(Box::new(job))).unwrap();
            // What the window procedure does as the message for it is dispatched.
            drain(HWND::default());
            note.send("first").unwrap();
        };
        requests.send(Request::Run(Box::new(first))).unwrap();
        drain(HWND::default());
        assert_eq!(done.drain().collect::<Vec<_>>(), ["first", "second"]);
        assert!(!DRAINING.get(), "the next message is worked on again");
    }

    /// A server's files get their IDs made ahead of time once they are on the clipboard; another
    /// request stops that, and it is done again after it.
    #[test]
    fn ids_ahead_of_time_give_way_to_a_request() {
        let own = |payload: Payload| {
            let payload = Rc::new(RefCell::new(payload));
            STATE.with(|s| *s.borrow_mut() = Some(Rc::clone(&payload)));
            payload
        };
        let (payload, calls) = counted(true, true);
        let payload = own(payload);
        assert!(make_ids_ahead(false, &|| false), "look at the queue again");
        assert!(matches!(payload.borrow().ids, Ids::NotMade));
        assert!(make_ids_ahead(false, &|| true));
        assert_eq!(
            payload.borrow().pending(),
            [Format::IdList],
            "made, but not on the clipboard"
        );
        assert!(!make_ids_ahead(false, &|| true), "nothing is left to make");
        assert_eq!(
            payload.borrow_mut().render(Format::IdList),
            Some(vec![1, 2, 3])
        );
        assert_eq!(calls.get(), 2, "the one asked for was ready");

        let (payload, calls) = counted(false, true);
        let payload = own(payload);
        assert!(
            !make_ids_ahead(false, &|| true),
            "local files wait to be asked for"
        );
        assert_eq!(calls.get(), 0);
        // #1888: once Arke waits in the background, they are made too.
        assert!(make_ids_ahead(true, &|| true));
        assert_eq!(calls.get(), 1);
        assert!(matches!(payload.borrow().ids, Ids::Made(Some(_))));
    }

    /// #1888: while the ID list is made, a program that takes the clipboard (it sends the owner
    /// `WM_DESTROYCLIPBOARD` and waits) is answered at once, and the list for the files it
    /// replaced is given up.
    #[test]
    fn making_ids_answers_a_program_that_takes_the_clipboard() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, SMTO_NORMAL, SendMessageTimeoutW,
        };

        let hwnd = create_window().unwrap();
        let started = Arc::new(AtomicBool::new(false));
        // Parses "forever", asking whether to go on as the real builder does before each path.
        let first_asked = Arc::clone(&started);
        let build: IdListBuilder = Rc::new(move |_, go_on| {
            first_asked.store(true, Ordering::Release);
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until {
                if !go_on() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(vec![1])
        });
        let payload = Rc::new(RefCell::new(Payload::new(paths(), false, true, build)));
        STATE.with(|s| *s.borrow_mut() = Some(Rc::clone(&payload)));

        let window = hwnd.0.expose_provenance();
        let taker = std::thread::spawn(move || {
            while !started.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let sent = Instant::now();
            // With a time limit, so a thread that doesn't answer fails the test instead of
            // hanging it (the test thread joins this one).
            // SAFETY: the window lives until this thread is joined below; no result is asked.
            let answered = unsafe {
                SendMessageTimeoutW(
                    HWND(std::ptr::with_exposed_provenance_mut(window)),
                    WM_DESTROYCLIPBOARD,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    3000,
                    None,
                )
            };
            (answered.0 != 0, sent.elapsed())
        });
        let began = Instant::now();
        assert!(make_ids_ahead(false, &|| true));
        let (answered, waited) = taker.join().unwrap();
        assert!(answered, "the message was answered");
        assert!(
            waited < Duration::from_secs(2),
            "answered at once: {waited:?}"
        );
        assert!(began.elapsed() < Duration::from_secs(8), "given up");
        assert!(
            current().is_none(),
            "the files are no longer on the clipboard"
        );
        assert!(matches!(payload.borrow().ids, Ids::NotMade));
        // SAFETY: the window was created on this thread above.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn ids_that_cannot_be_made_leave_the_other_formats_alone() {
        let (mut payload, calls) = counted(true, false);
        let formats: Vec<Format> = payload.immediate().iter().map(|(f, _)| *f).collect();
        assert_eq!(formats, [Format::Hdrop, Format::DropEffect]);
        assert_eq!(payload.render(Format::IdList), None);
        assert_eq!(calls.get(), 1, "a failure isn't retried on every paste");
    }

    #[test]
    fn a_single_path_also_offers_its_file_name_at_once() {
        let build: IdListBuilder = Rc::new(|_, _| None);
        let one = PathBuf::from("x.txt");
        let payload = Payload::new(vec![one.clone()], false, false, build);
        let immediate = payload.immediate();
        let formats: Vec<Format> = immediate.iter().map(|(f, _)| *f).collect();
        assert_eq!(
            formats,
            [Format::Hdrop, Format::DropEffect, Format::FileNameW]
        );
        assert_eq!(immediate[2].1, file_name_bytes(&one));
        assert_eq!(&immediate[2].1[immediate[2].1.len() - 2..], [0, 0]);
    }

    #[test]
    fn a_null_from_a_promise_is_success_unless_an_error_is_set() {
        assert_eq!(promise_failed(true, 0), None);
        assert_eq!(promise_failed(false, 0), None);
        assert_eq!(promise_failed(false, 5), None, "a handle came back");
        assert_eq!(promise_failed(true, 5), Some(5));
    }

    #[test]
    fn the_drop_effect_follows_cut() {
        assert_eq!(drop_effect_bytes(true), DROPEFFECT_MOVE.to_le_bytes());
        assert_eq!(
            drop_effect_bytes(false),
            (DROPEFFECT_COPY | DROPEFFECT_LINK).to_le_bytes()
        );
        let payload = Payload::new(paths(), true, false, Rc::new(|_, _| None));
        assert_eq!(payload.immediate()[1].1, drop_effect_bytes(true));
    }

    #[test]
    fn a_cida_lists_offsets_then_the_folder_then_the_items() {
        let folder = vec![4, 0, 7, 7, 0, 0];
        let items = vec![vec![3, 0, 1, 0, 0], vec![3, 0, 2, 0, 0]];
        let bytes = cida_bytes(&folder, &items);
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(word(0), 2, "count");
        let header = 4 + 4 * 3;
        assert_eq!(word(4), header, "folder");
        assert_eq!(word(8), header + folder.len(), "first item");
        assert_eq!(
            word(12),
            header + folder.len() + items[0].len(),
            "second item"
        );
        assert_eq!(&bytes[word(4)..word(8)], folder);
        assert_eq!(&bytes[word(12)..], items[1]);
    }

    /// The real builder against the shell: a folder and one-level IDs, like a drag's.
    #[test]
    fn the_real_ids_hold_the_folder_and_each_item() {
        let dir =
            crate::windows::long_temp_dir().join(format!("arke-lazy-ids-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let _com = Com::init().unwrap();
        let bytes = ids_for_paths(&[a, b], &|| true).unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(word(0), 2);
        assert!(word(4) < word(8) && word(8) < word(12));
        assert!((word(12) as usize) < bytes.len());
        assert_eq!(ids_for_paths(&[], &|| true), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The paths the items of a CIDA stand for: the folder's ID joined with each item's.
    fn paths_in(cida: &[u8]) -> Vec<PathBuf> {
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{GPFIDL_DEFAULT, ILCombine, ILFree, SHGetPathFromIDListEx};
        let word = |at: usize| u32::from_le_bytes(cida[at..at + 4].try_into().unwrap()) as usize;
        // ITEMIDLIST is byte-aligned: a list can start anywhere in the bytes.
        let id = |ix: usize| cida[word(4 + 4 * ix)..].as_ptr().cast::<ITEMIDLIST>();
        (1..=word(0))
            .map(|ix| {
                // SAFETY: both are whole, zero-terminated lists inside `cida`; the result is a new
                // list, freed below.
                let full = unsafe { ILCombine(Some(id(0)), Some(id(ix))) };
                let mut buf = vec![0u16; 32_768];
                // SAFETY: full is a valid absolute list; buf is writable for its whole length.
                let got = unsafe { SHGetPathFromIDListEx(full, &mut buf, GPFIDL_DEFAULT) };
                // SAFETY: allocated by ILCombine above, freed once.
                unsafe { ILFree(Some(full.cast_const())) };
                assert!(got.as_bool(), "item {ix} has a path");
                let len = buf.iter().position(|&c| c == 0).unwrap();
                PathBuf::from(String::from_utf16_lossy(&buf[..len]))
            })
            .collect()
    }

    /// Items of one folder get their IDs by name in it: the folder and the items they stand for
    /// are those of each whole path parsed (the bytes may differ: the shell may reach the folder
    /// another way, through the user's folder say).
    #[test]
    fn ids_by_name_in_the_folder_are_those_of_the_whole_paths() {
        let tmp = crate::windows::long_tempdir("arke-lazy-ids-");
        let names = ["a.txt", "b 報告.txt", "sub"];
        let paths: Vec<PathBuf> = names.iter().map(|n| tmp.path().join(n)).collect();
        std::fs::write(&paths[0], "a").unwrap();
        std::fs::write(&paths[1], "b").unwrap();
        std::fs::create_dir(&paths[2]).unwrap();
        let _com = Com::init().unwrap();
        let by_name = ids_in_folder(tmp.path(), &paths, &|| true).unwrap();
        let whole = ids_by_whole_paths(&paths, &|| true).unwrap();
        assert_eq!(paths_in(&by_name), paths);
        assert_eq!(paths_in(&whole), paths);
        assert_eq!(
            ids_in_folder(tmp.path(), &paths, &|| false),
            None,
            "stops when told to"
        );
        let missing = vec![tmp.path().join("not there.txt")];
        assert_eq!(ids_in_folder(tmp.path(), &missing, &|| true), None);
    }

    /// Arke's own paste reads the files it put on the clipboard without opening it: a program
    /// asking for the promised ID list holds the clipboard open until it is rendered, and with
    /// 20,000 files a paste meanwhile failed as busy (12-18). Once something else is put there,
    /// the clipboard is read again.
    #[test]
    #[ignore = "uses the system clipboard: run by hand"]
    fn own_files_are_read_while_another_program_holds_the_clipboard() {
        let files = ClipboardFiles {
            paths: paths(),
            cut: true,
        };
        let seq = set(&files).unwrap();
        let (opened_tx, opened) = flume::bounded(1);
        let (done, done_rx) = flume::bounded::<()>(1);
        let holder = std::thread::spawn(move || {
            let held = OpenedClipboard::open(None).unwrap();
            opened_tx.send(()).unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(10));
            drop(held);
        });
        opened.recv().unwrap();
        let started = std::time::Instant::now();
        let (read, read_seq) = super::super::clipboard_files().unwrap().unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "it didn't wait for the clipboard"
        );
        assert_eq!((read, read_seq), (files, seq));
        done.send(()).unwrap();
        holder.join().unwrap();
        super::super::set_clipboard_text("other").unwrap();
        assert_eq!(own_files(), None);
    }
}
