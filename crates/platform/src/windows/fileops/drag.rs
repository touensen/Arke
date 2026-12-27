// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Dragging files out to other programs: the data object, Windows' drag loop, and the drop
//! source that hands the drag back to Arke when the cursor returns to its window.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::wide;
use windows::Win32::Foundation::{HGLOBAL, HWND, POINT};
use windows::Win32::System::Ole::CF_HDROP;
use windows::core::PCWSTR;

use super::clipboard::{Global, hdrop_bytes};
use crate::error::PlatformError;
use crate::windows::long_path;

/// Drags files out to other apps (browser uploads, mail attachments, Explorer, desktop).
///
/// The data object carries CF_HDROP, plus Shell IDList Array for files on local drives (see
/// [`drag_data_object`]). The drop target picks copy, move or link.
///
/// Call on the UI thread (GPUI has called OleInitialize) while the left button is down, with
/// GPUI told the modal drag loop runs (`gpui_windows::begin_modal_drag`).
/// Runs Windows' modal drag loop until drop or cancel; the window keeps repainting.
/// Returns what the target did, or `None` if nothing was dropped. `image` is the
/// precomputed drag image. `after_lost_press`: see the app's `Shell::drag_out`.
pub fn drag_out(
    paths: &[PathBuf],
    offers: crate::types::DragOffers,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Ole::{
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    };

    if paths.is_empty() {
        return Ok(None);
    }
    let effect = |offered: bool, effect: DROPEFFECT| if offered { effect } else { DROPEFFECT_NONE };
    let effects = DROPEFFECT(
        effect(offers.copy, DROPEFFECT_COPY).0
            | effect(offers.moves, DROPEFFECT_MOVE).0
            | effect(offers.links, DROPEFFECT_LINK).0,
    );
    let data = DragData::new(paths)?;
    drag_object_out(&data.object, image, after_lost_press, effects)
}

/// What a drag of local files offers the program they are dropped on, for as long as it runs.
struct DragData {
    object: windows::Win32::System::Com::IDataObject,
    _background: BackgroundDrop,
}

impl DragData {
    fn new(paths: &[PathBuf]) -> Result<Self, PlatformError> {
        let background = BackgroundDrop::allow();
        let object = drag_data_object(paths)?;
        add_hdrop(&object, paths)?;
        Ok(Self {
            object,
            _background: background,
        })
    }
}

/// Lets the program files are dropped on copy them in the background while this lives (#1583).
///
/// The shell's data object offers that (`IDataObjectAsyncCapability`) only on a thread with a
/// thread reference, and without one ignores `SetAsyncMode` and still reports success. File
/// Explorer then copies within its `Drop`, and it and Arke, waiting in the drag loop, both stand
/// still until the last byte. Set for the drag only, so no other shell call on this thread starts
/// to work differently.
struct BackgroundDrop {
    before: Option<windows::core::IUnknown>,
}

impl BackgroundDrop {
    fn allow() -> Self {
        use std::cell::OnceCell;
        use windows::Win32::UI::Shell::{SHCreateThreadRef, SHGetThreadRef, SHSetThreadRef};
        use windows::core::IUnknown;

        thread_local! {
            /// This thread's reference, with the count it keeps. Made once and kept: a copy may
            /// hold on to it after the drag is over.
            static REFERENCE: OnceCell<Option<IUnknown>> = const { OnceCell::new() };
        }
        // SAFETY: a plain query about this thread; fails when it has no reference.
        let before = unsafe { SHGetThreadRef() }.ok();
        REFERENCE.with(|reference| {
            let reference = reference.get_or_init(|| {
                let count: &'static mut i32 = Box::leak(Box::new(0));
                let mut made = None;
                // SAFETY: the count is never freed, so it outlives the reference; made is a valid
                // out pointer.
                unsafe { SHCreateThreadRef(count, &raw mut made) }.ok()?;
                made
            });
            // Without it the drag still works, as it did: the drop just isn't in the background.
            // SAFETY: a valid reference of this thread, which the thread-local keeps alive.
            if let Err(err) = unsafe { SHSetThreadRef(reference.as_ref()) } {
                log::info!("drag out: the drop can't go on in the background: {err}");
            }
        });
        Self { before }
    }
}

impl Drop for BackgroundDrop {
    fn drop(&mut self) {
        // SAFETY: puts back what this thread had before the drag, a valid reference or none.
        let _ = unsafe { windows::Win32::UI::Shell::SHSetThreadRef(self.before.as_ref()) };
    }
}

/// Reads the shell's own IDs of Recycle Bin `items`, so they can be dragged out to other programs
/// as the shell's items (see [`drag_out_recycled`]): a program that takes them moves them out of
/// the bin by the shell's own way, which is what File Explorer's bin does. Walks the bin's
/// listing, so it runs in the background (COM is set up here), when the drag starts. Fails when
/// an item isn't found (it was restored or deleted meanwhile).
pub fn recycle_ids(
    items: &[crate::types::RecycledItem],
) -> Result<crate::types::RecycleIds, PlatformError> {
    use std::collections::HashMap;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{
        FOLDERID_RecycleBinFolder, IEnumIDList, ILGetSize, IShellFolder, SHCONTF_FOLDERS,
        SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHGDN_FORPARSING, SHGetDesktopFolder,
        SHGetKnownFolderIDList, StrRetToStrW,
    };
    use windows::core::PWSTR;

    /// The bytes of an ID list, terminator included.
    ///
    /// # Safety
    /// `pidl` is a valid, zero-terminated ID list.
    unsafe fn bytes(pidl: *const ITEMIDLIST) -> Vec<u8> {
        // SAFETY: guaranteed by the caller.
        let size = unsafe { ILGetSize(Some(pidl)) } as usize;
        // SAFETY: ILGetSize says how many bytes the list takes.
        unsafe { std::slice::from_raw_parts(pidl.cast::<u8>(), size) }.to_vec()
    }

    let _com = super::Com::init()?;
    // `$R` items are found by their names in the bin: unique enough among one user's bins.
    let wanted: HashMap<String, usize> = items
        .iter()
        .enumerate()
        .filter_map(|(ix, item)| {
            let name = Path::new(&item.now).file_name()?.to_str()?.to_lowercase();
            Some((name, ix))
        })
        .collect();
    let mut children: Vec<Vec<u8>> = vec![Vec::new(); items.len()];
    // SAFETY: plain call; the ID list it returns is freed below.
    let folder_id = unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) }?;
    let walked = (|| -> Result<(), PlatformError> {
        // SAFETY: plain COM calls on this thread, where COM is initialized; folder_id is valid.
        let desktop = unsafe { SHGetDesktopFolder() }?;
        // SAFETY: as above.
        let folder: IShellFolder = unsafe { desktop.BindToObject(folder_id, None) }?;
        let mut list: Option<IEnumIDList> = None;
        let flags =
            (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0).cast_unsigned();
        // SAFETY: list is a valid out pointer.
        if unsafe { folder.EnumObjects(HWND::default(), flags, &raw mut list) }.is_err() {
            return Ok(());
        }
        let Some(list) = list else {
            return Ok(());
        };
        let mut found = 0usize;
        while found < children.len() {
            let mut child = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut got = 0u32;
            // SAFETY: one slot to fill and a count, both ours; the child ID is freed below.
            if unsafe { list.Next(&mut child, Some(&raw mut got)) }.is_err() || got == 0 {
                break;
            }
            let mut name = STRRET::default();
            let mut text = PWSTR::null();
            // SAFETY: child[0] is a valid child ID of folder; the out pointers are ours.
            let named = unsafe { folder.GetDisplayNameOf(child[0], SHGDN_FORPARSING, &raw mut name) }
                .is_ok()
                // SAFETY: as above; StrRetToStrW frees the STRRET's own string.
                && unsafe { StrRetToStrW(&raw mut name, Some(child[0].cast_const()), &raw mut text) }
                    .is_ok();
            let parsed = named
                // SAFETY: a NUL-terminated string the call allocated.
                .then(|| unsafe { text.to_string() }.ok())
                .flatten();
            if named {
                // SAFETY: allocated with CoTaskMemAlloc for this caller; not used after this.
                unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
            }
            let hit = parsed
                .and_then(|full| {
                    let file_name = full.rsplit('\\').next()?.to_lowercase();
                    wanted.get(&file_name).copied()
                })
                .filter(|&ix| children[ix].is_empty());
            if let Some(ix) = hit {
                // SAFETY: child[0] is a valid, zero-terminated ID the shell gave us.
                children[ix] = unsafe { bytes(child[0]) };
                found += 1;
            }
            // SAFETY: allocated by the shell with the COM allocator; freed once, here.
            unsafe { CoTaskMemFree(Some(child[0].cast_const().cast())) };
        }
        Ok(())
    })();
    // SAFETY: folder_id is valid; the bytes below are a copy.
    let folder = unsafe { bytes(folder_id) };
    // SAFETY: allocated by the shell with the COM allocator; freed once, here.
    unsafe { CoTaskMemFree(Some(folder_id.cast_const().cast())) };
    walked?;
    if let Some(ix) = children.iter().position(Vec::is_empty) {
        return Err(PlatformError::Missing {
            name: items[ix].name.clone(),
        });
    }
    Ok(crate::types::RecycleIds { folder, children })
}

/// Drags Recycle Bin items out to other programs as the shell's own items (File Explorer's way):
/// the bin's data object for `ids` ([`recycle_ids`]), offering a move only, since the bin has no
/// copy. A program that takes them restores them where they were let go. UI thread (see
/// [`drag_out`]).
pub fn drag_out_recycled(
    ids: &crate::types::RecycleIds,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{IShellFolder, SHGetDesktopFolder};

    if ids.folder.is_empty() || ids.children.is_empty() {
        return Ok(None);
    }
    let folder_id = ids.folder.as_ptr().cast::<ITEMIDLIST>();
    let children: Vec<*const ITEMIDLIST> = ids
        .children
        .iter()
        .map(|child| child.as_ptr().cast::<ITEMIDLIST>())
        .collect();
    // SAFETY: a plain shell call with no arguments.
    let desktop = unsafe { SHGetDesktopFolder() }?;
    // SAFETY: folder_id is a whole, zero-terminated ID list (ITEMIDLIST is byte-aligned) that
    // outlives the call.
    let folder: IShellFolder = unsafe { desktop.BindToObject(folder_id, None) }?;
    // SAFETY: the children are whole, zero-terminated ID lists relative to the folder that outlive
    // the call; the data object keeps its own copies.
    let data: IDataObject = unsafe { folder.GetUIObjectOf(HWND::default(), &children, None) }?;
    drag_object_out(&data, image, after_lost_press, DROPEFFECT_MOVE)
}

/// Runs Windows' drag loop for `data`, offering `effects` to the drop target (see
/// [`drag_out`]). UI thread, with GPUI told the modal drag loop runs.
pub fn drag_object_out(
    data: &windows::Win32::System::Com::IDataObject,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
    effects: windows::Win32::System::Ole::DROPEFFECT,
) -> Result<Option<DragOutcome>, PlatformError> {
    run_drag(data, image, after_lost_press, effects, None)
}

/// Where the window system says a finger is on the screen while one is down.
type TouchProbe = fn() -> Option<(i32, i32)>;

static TOUCH_PROBE: std::sync::OnceLock<TouchProbe> = std::sync::OnceLock::new();

/// Tells drags out how to find out whether a finger is down (#1621). Windows' drag loop reads the
/// mouse buttons, and a finger holds none, so a drag begun with one would end at its first look.
/// Set once, by whatever reports the touch screen; without it only the mouse holds a drag.
pub fn follow_finger_with(probe: TouchProbe) {
    let _ = TOUCH_PROBE.set(probe);
}

fn finger_down() -> bool {
    TOUCH_PROBE.get().is_some_and(|probe| probe().is_some())
}

/// Whether a drag goes on, from the keys Windows reports: the left or right button is down, or a
/// finger is (asked only when no button is, so a mouse drag costs nothing more).
fn button_held(keys: u32, finger: impl FnOnce() -> bool) -> bool {
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON};
    keys & (MK_LBUTTON.0 | MK_RBUTTON.0) != 0 || finger()
}

/// The window under the pointer of a drag out, and what its program says to the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Over {
    /// Its top-level window.
    pub window: isize,
    /// It is Windows' own: File Explorer, the desktop or the taskbar.
    pub explorer: bool,
    /// Its program would take the data.
    pub takes: bool,
}

/// How long a program has to turn a drag down before it is taken at its word: browsers say no as
/// the pointer enters, and yes once their page has answered.
const REFUSED_FOR: std::time::Duration = std::time::Duration::from_millis(200);

/// What the program under the pointer of a watched drag answered, window by window.
#[derive(Default)]
struct Answers {
    window: isize,
    explorer: bool,
    /// Since when it turns the data down, while it does.
    refused: Option<std::time::Instant>,
    /// The last answer passed on.
    told: Option<bool>,
}

impl Answers {
    /// The program of `window` answered whether it `takes` the data. Returns what is new about
    /// it: another window, or another answer, a refusal only once it lasted [`REFUSED_FOR`].
    fn answered(
        &mut self,
        window: isize,
        explorer: impl FnOnce() -> bool,
        takes: bool,
        now: std::time::Instant,
    ) -> Option<Over> {
        if self.window != window {
            *self = Self {
                window,
                explorer: explorer(),
                refused: None,
                told: None,
            };
        }
        if takes {
            self.refused = None;
        }
        let refuses = !takes && now.duration_since(*self.refused.get_or_insert(now)) >= REFUSED_FOR;
        self.tell(!refuses)
    }

    /// The button was let go: a refusal counts now, however short.
    fn released(&mut self) -> Option<Over> {
        self.refused.and_then(|_| self.tell(false))
    }

    fn tell(&mut self, takes: bool) -> Option<Over> {
        (self.told.replace(takes) != Some(takes)).then_some(Over {
            window: self.window,
            explorer: self.explorer,
            takes,
        })
    }
}

/// Follows a drag whose data may change on the way ([`drag_object_out_watched`]).
pub struct DragWatch {
    /// Set once the button was let go over a window: what its program asks for from then on is
    /// for the drop, not to see what is being dragged.
    pub dropped: Rc<std::cell::Cell<bool>>,
    /// Asked whenever the pointer is over another window, or its program answers differently.
    /// `true` ends this drag as [`DragOutcome::Again`].
    pub change: Box<dyn Fn(Over) -> bool>,
    /// This drag goes on from one that ended so: the button is down and the pointer off Arke.
    pub goes_on: bool,
}

/// [`drag_object_out`] with `watch`, which may ask to go on with other data: a program is only
/// told what a drag holds as the pointer enters its window, so changing that takes a new drag.
pub fn drag_object_out_watched(
    data: &windows::Win32::System::Com::IDataObject,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
    effects: windows::Win32::System::Ole::DROPEFFECT,
    watch: DragWatch,
) -> Result<Option<DragOutcome>, PlatformError> {
    run_drag(data, image, after_lost_press, effects, Some(watch))
}

fn run_drag(
    data: &windows::Win32::System::Com::IDataObject,
    image: Option<&crate::types::DragImage>,
    after_lost_press: bool,
    effects: windows::Win32::System::Ole::DROPEFFECT,
    watch: Option<DragWatch>,
) -> Result<Option<DragOutcome>, PlatformError> {
    use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::SHDoDragDrop;

    if let Some(image) = image {
        crate::windows::dragimage::attach(data, image);
    }
    // Custom drop source: cancel when the cursor returns to the Arke window so Arke's
    // internal drag can take over.
    let home = drag_home();
    let source = drag_source::ReturnAware::new(home, after_lost_press, watch);
    let returned = Rc::clone(&source.returned);
    let (end, target) = (Rc::clone(&source.end), Rc::clone(&source.target));
    let source: windows::Win32::System::Ole::IDropSource = source.into();
    // SAFETY: SHDoDragDrop runs on the UI thread, which is OLE-initialized.
    let effect = unsafe { SHDoDragDrop(None, data, &source, effects) };
    let effect = match effect {
        Ok(effect) => effect,
        Err(err) => {
            log::info!("drag out: failed to run: {err}");
            return Err(err.into());
        }
    };
    log::info!(
        "{}",
        end_line(end.get(), target.borrow().as_deref(), effect.0)
    );
    if end.get() == End::Again {
        return Ok(Some(DragOutcome::Again));
    }
    if returned.get() {
        // Arke's drag goes on: it takes the mouse back, so it still sees the pointer when it
        // goes on over another program's window on top of Arke (the one it was dragged to over
        // the taskbar) and hands the drag out again there, and sees the release. Without it,
        // the pointer over that window reached nobody, and the drop went nowhere (#1261).
        // SAFETY: home is a window of this thread; a button is down, so the capture holds over
        // other programs' windows too.
        unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(home);
        }
        return Ok(Some(DragOutcome::Returned));
    }
    Ok(if effect.0 & DROPEFFECT_MOVE.0 != 0 {
        Some(DragOutcome::Moved)
    } else if effect.0 & (DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0) != 0 {
        Some(DragOutcome::Copied)
    } else {
        None
    })
}

/// How a drag out ended, as far as the drop source could tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Windows ended it without asking the source to: the drag lost capture, or another program
    /// took the mouse.
    Open,
    /// Esc.
    Escape,
    /// The button was released before the hand-over was seen.
    ReleasedEarly,
    /// Dropped on a window.
    Dropped,
    /// The pointer came back over Arke, whose own drag goes on.
    HandedBack,
    /// It goes on as another drag, with other data ([`DragWatch::change`]).
    Again,
}

/// The one log line a drag out ends with: where it was dropped (the program's file name) and what
/// the target answered, or why it didn't end in a drop. `effect` is the target's answer.
fn end_line(end: End, target: Option<&str>, effect: u32) -> String {
    match end {
        End::Dropped if effect == 0 => format!(
            "drag out: dropped on {}, no effect (it refused it, or moves the files itself)",
            target.unwrap_or("an unknown program")
        ),
        End::Dropped => format!(
            "drag out: dropped on {}, effect {effect:#x}",
            target.unwrap_or("an unknown program")
        ),
        End::Escape => "drag out: cancelled with Esc".to_owned(),
        End::ReleasedEarly => {
            "drag out: cancelled, the button was released before the hand-over was seen".to_owned()
        }
        End::HandedBack => "drag out: back over Arke, its own drag goes on".to_owned(),
        End::Again => "drag out: goes on with other data".to_owned(),
        End::Open => format!(
            "drag out: ended by Windows with no drop (capture lost or another program took the \
             mouse), effect {effect:#x}"
        ),
    }
}

/// The file name of the program that owns the window `hwnd` ("notepad.exe"), `None` when it can't
/// be told (a protected process).
fn exe_of_window(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    use windows::core::{Owned, PWSTR};
    let mut pid = 0u32;
    // SAFETY: a plain window query with a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: query-only access; no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: OpenProcess returned a new handle that only this function holds.
    let process = unsafe { Owned::new(process) };
    let mut buf = [0u16; 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(0);
    // SAFETY: buf is writable for `len` characters; the handle is open with query access.
    unsafe {
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
    }
    .ok()?;
    let full = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    full.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// The top-level window under the cursor.
fn root_at_cursor() -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint,
    };
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    unsafe { GetCursorPos(&raw mut cursor) }.ok()?;
    // SAFETY: a plain window query.
    let hit = unsafe { WindowFromPoint(cursor) };
    if hit.is_invalid() {
        return None;
    }
    // SAFETY: a plain window query; hit is a valid window handle.
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    Some(if root.is_invalid() { hit } else { root })
}

/// The program under the cursor, for the log of a drop: the top-level window there.
fn program_at_cursor() -> Option<String> {
    exe_of_window(root_at_cursor()?)
}

/// The Arke window the drag started in: the one holding the mouse since the press. A press on a
/// window behind another program doesn't activate it (like Explorer, so the window doesn't cover
/// the drop target), so the active window can be none; it is the fallback.
fn drag_home() -> HWND {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetCapture};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    // SAFETY: a plain query about this thread's windows.
    let captured = unsafe { GetCapture() };
    if captured.is_invalid() {
        // SAFETY: a plain query about this thread's windows.
        unsafe { GetActiveWindow() }
    } else {
        // SAFETY: a plain query about a window of this thread.
        unsafe { GetAncestor(captured, GA_ROOT) }
    }
}

/// Puts the paths on `data` as CF_HDROP, the format most drop targets read.
fn add_hdrop(
    data: &windows::Win32::System::Com::IDataObject,
    paths: &[PathBuf],
) -> Result<(), PlatformError> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    let mut mem = Global::new(&hdrop_bytes(paths))?;
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
    };
    let Some(handle) = mem.handle() else {
        return Err(PlatformError::GlobalMemory);
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(handle.0),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // SAFETY: the data object takes ownership of the HGLOBAL once SetData succeeds
    // (fRelease = true); format and medium are valid for the call.
    unsafe {
        data.SetData(
            std::ptr::from_ref(&format),
            std::ptr::from_ref(&medium),
            true,
        )
    }?;
    mem.release();
    Ok(())
}

/// The data object for a drag, before CF_HDROP is added. For files on local drives it also
/// carries Shell IDList Array, as Explorer's drags do: some targets take only that, such as
/// shortcuts on launcher toolbars (#109). `SHCreateDataObject` builds the shell's own object from
/// the PIDLs without binding any handler for the items (Explorer's `GetUIObjectOf` can load a
/// file type's data handler), so no third-party code loads. Network paths keep the plain object:
/// parsing them could wait on the network, and this runs on the UI thread.
///
/// Items of one folder are given as that folder plus one-level child IDs, so the object has the
/// shape of the one Explorer's folder hands out for the same files: a target may expect every ID
/// to be a direct child of the folder in the array, as it always is in Explorer's drags.
/// Items from different folders (search results) use the desktop as the folder and full IDs.
fn drag_data_object(
    paths: &[PathBuf],
) -> windows::core::Result<windows::Win32::System::Com::IDataObject> {
    use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ILFindLastID, IPersistFolder2, SHBindToParent, SHCreateDataObject, SHParseDisplayName,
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
    let plain = || {
        // SAFETY: an empty shell data object, no items, nothing loaded.
        unsafe { SHCreateDataObject::<_, IDataObject>(None, None, None::<&IDataObject>) }
    };
    if paths.iter().any(|p| crate::windows::is_network_path(p)) {
        return plain();
    }
    let parse = |path: &Path| {
        // Past `MAX_PATH`, by a form the shell can parse (#645).
        let name = wide(long_path::shell_form(path).as_os_str());
        let mut pidl = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; pidl is an out variable, owned by the caller on success.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
            .ok()
            .map(|()| pidl)
    };
    let mut pidls = Pidls(Vec::with_capacity(paths.len() + 1));
    for path in paths {
        let Some(pidl) = parse(path) else {
            return plain();
        };
        pidls.0.push(pidl);
    }
    // The folder's ID as the folder itself gives it (what Explorer's drags carry), which can be
    // shorter than the parsed path's.
    let folder = common_parent(paths).and_then(|_| {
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
    let last_id = |pidl: &*mut ITEMIDLIST| {
        // SAFETY: pidl is a valid, zero-terminated list from SHParseDisplayName; its last ID
        // points into it and stays valid while Pidls is alive.
        unsafe { ILFindLastID(pidl.cast_const()) }.cast_const()
    };
    let (folder, list): (*const ITEMIDLIST, Vec<*const ITEMIDLIST>) = match folder {
        Some(folder) => (
            folder.cast_const(),
            pidls.0[..paths.len()].iter().map(last_id).collect(),
        ),
        // The desktop (an empty PIDL) as the folder, so full PIDLs are its children and items
        // from different folders go in one object.
        None => (
            DESKTOP_PIDL.as_ptr().cast::<ITEMIDLIST>(),
            pidls.0.iter().map(|p| p.cast_const()).collect(),
        ),
    };
    // SAFETY: the folder and item IDs stay alive (Pidls, or the static empty list) for the call,
    // and the data object keeps its own copy.
    unsafe { SHCreateDataObject::<_, IDataObject>(Some(folder), Some(&list), None::<&IDataObject>) }
        .or_else(|_| plain())
}

/// An empty ITEMIDLIST (the desktop): just its zero terminator.
static DESKTOP_PIDL: [u16; 1] = [0];

/// The folder all `paths` are directly in, if there is one (a drive root has none).
pub(super) fn common_parent(paths: &[PathBuf]) -> Option<&Path> {
    let (first, rest) = paths.split_first()?;
    let parent = first.parent().filter(|p| !p.as_os_str().is_empty())?;
    rest.iter()
        .all(|p| p.parent() == Some(parent))
        .then_some(parent)
}

/// Whether Esc is down now, or was pressed since this was last asked.
pub fn escape_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    // SAFETY: a plain key state query.
    unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) != 0 }
}

/// Whether the top-level window under the cursor is another one than `home`: another program's
/// window on top of Arke (a launcher toolbar, an always-on-top window), or outside Arke
/// altogether. Windows that ignore the mouse (the drag image) aren't counted.
pub fn other_window_at_cursor(home: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint,
    };
    if home.is_invalid() {
        return false;
    }
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
        return false;
    }
    // SAFETY: a plain window query.
    let hit = unsafe { WindowFromPoint(cursor) };
    if hit.is_invalid() {
        return false;
    }
    // SAFETY: a plain window query; hit is a valid window handle.
    unsafe { GetAncestor(hit, GA_ROOT) != home }
}

/// For the log: the cursor, the window under it and its top-level window, and `home` (#1261).
fn cursor_window_note(home: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetClassNameW, GetCursorPos, WindowFromPoint,
    };
    let class = |hwnd: HWND| {
        let mut buf = [0u16; 64];
        // SAFETY: a plain window query into a buffer of the given size.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..usize::try_from(len).unwrap_or(0)])
    };
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    let _ = unsafe { GetCursorPos(&raw mut cursor) };
    // SAFETY: plain window queries.
    let hit = unsafe { WindowFromPoint(cursor) };
    // SAFETY: as above.
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    format!(
        "cursor {},{}; window {:?} {}; top-level {:?} {}; home {:?}",
        cursor.x,
        cursor.y,
        hit.0,
        class(hit),
        root.0,
        class(root),
        home.0
    )
}

/// The top-level window under the cursor and the cursor in its client area (physical pixels).
pub fn window_at_cursor() -> Option<(isize, (i32, i32))> {
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint,
    };
    let mut cursor = POINT::default();
    // SAFETY: a plain query with a valid out pointer.
    unsafe { GetCursorPos(&raw mut cursor) }.ok()?;
    // SAFETY: a plain window query.
    let hit = unsafe { WindowFromPoint(cursor) };
    if hit.is_invalid() {
        return None;
    }
    // SAFETY: a plain window query; hit is a valid window handle.
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if root.is_invalid() {
        return None;
    }
    // SAFETY: root is a valid window handle; cursor is a valid in/out pointer.
    if !unsafe { ScreenToClient(root, &raw mut cursor) }.as_bool() {
        return None;
    }
    Some((root.0 as isize, (cursor.x, cursor.y)))
}

/// What the drop target did with dragged-out files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// The target copied (or linked) them.
    Copied,
    /// The target moved them.
    Moved,
    /// Dragged back onto the Arke window; the Windows drag was cancelled.
    Returned,
    /// Ended to go on as another drag, with other data ([`DragWatch::change`]).
    Again,
}

/// Drop source for dragging out. Behaves like the system default (Esc cancels, releasing
/// the button drops, default cursors), but also cancels once the cursor is back inside the
/// Arke client area so Arke's own drag takes over. Otherwise GPUI reports every drop as a
/// copy and drop targets don't highlight. `#[implement]` output trips two pedantic lints,
/// allowed for this module.
#[expect(
    clippy::ref_as_ptr,
    clippy::inline_always,
    reason = "code generated by #[implement]"
)]
mod drag_source {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Instant;

    use windows::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, POINT, RECT,
    };
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Ole::{DROPEFFECT, IDropSource, IDropSource_Impl};
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos, SetCursorPos};
    use windows::core::{BOOL, HRESULT};

    /// Distance inside the client edge that counts as "back", so a drag just leaving the
    /// window isn't caught again immediately.
    const INSET: i32 = 8;

    /// [`ReturnAware::answer`].
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Answer {
        Drop,
        Cancel,
        /// Back over Arke: cancel, and Arke's own drag goes on.
        Home,
        Go,
    }

    #[windows::core::implement(IDropSource)]
    pub(super) struct ReturnAware {
        home: HWND,
        pub(super) returned: Rc<Cell<bool>>,
        /// Handed over after another program took the mouse (Alt+Tab, #326): see
        /// the app's `Shell::drag_out`.
        after_lost_press: bool,
        /// Windows has reported the button down in this drag.
        seen_down: Cell<bool>,
        /// The pointer has been seen off Arke in this drag.
        been_away: Cell<bool>,
        /// Windows has asked whether to go on at least once (for the log).
        asked: Cell<bool>,
        /// How the drag ended, for the log line it ends with.
        pub(super) end: Rc<Cell<super::End>>,
        /// The program a drop went to (its file name), for the same line.
        pub(super) target: Rc<RefCell<Option<String>>>,
        /// Whether the drag's data should change, if it can.
        watch: Option<super::DragWatch>,
        /// What the program under the pointer says.
        over: RefCell<super::Answers>,
        /// It should: this drag ends for another.
        again: Cell<bool>,
    }

    impl ReturnAware {
        pub(super) fn new(
            home: HWND,
            after_lost_press: bool,
            watch: Option<super::DragWatch>,
        ) -> Self {
            let goes_on = watch.as_ref().is_some_and(|w| w.goes_on);
            Self {
                home,
                end: Rc::new(Cell::new(super::End::Open)),
                target: Rc::default(),
                returned: Rc::default(),
                after_lost_press,
                seen_down: Cell::new(goes_on),
                been_away: Cell::new(goes_on),
                asked: Cell::new(goes_on),
                watch,
                over: RefCell::default(),
                again: Cell::default(),
            }
        }

        /// The program under the pointer answered `effect`.
        fn note_answer(&self, effect: DROPEFFECT) {
            if self.watch.is_none() || self.again.get() {
                return;
            }
            let Some(window) = super::root_at_cursor().filter(|w| *w != self.home) else {
                return;
            };
            let explorer = || {
                super::exe_of_window(window)
                    .is_some_and(|exe| exe.eq_ignore_ascii_case("explorer.exe"))
            };
            let news = self.over.borrow_mut().answered(
                window.0 as isize,
                explorer,
                effect.0 != 0,
                Instant::now(),
            );
            if !news.is_some_and(|over| self.changes(over)) {
                return;
            }
            // The drag loop only looks again at the next mouse message, and the pointer may rest
            // from here on.
            let mut cursor = POINT::default();
            // SAFETY: a valid out pointer.
            if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                // SAFETY: plain call; the pointer stays where it is.
                let _ = unsafe { SetCursorPos(cursor.x, cursor.y) };
            }
        }

        /// Whether the drag ends for another, with other data for the window under the pointer.
        fn changes(&self, over: super::Over) -> bool {
            let again = self.watch.as_ref().is_some_and(|w| (w.change)(over));
            if again {
                self.again.set(true);
            }
            again
        }

        /// What to do with the button state Windows reports. Released: drop, unless the drag
        /// was handed over after a lost press and the button was never seen down in it (then
        /// it may have been released before the hand-over, and nothing was aimed: cancel).
        /// Held over Arke again after being off it: hand back to Arke's own drag (not after a
        /// lost press, which has ended it). Arke hands the drag over as the pointer leaves, and
        /// Windows may ask before the pointer is off the window (on its edge, a maximized window
        /// above the taskbar): handing it back then would end the drag where Arke no longer sees
        /// the pointer, and the drop would go nowhere (#1261).
        pub(super) fn answer(&self, button_down: bool, over_home: impl FnOnce() -> bool) -> Answer {
            if !button_down {
                return if self.after_lost_press && !self.seen_down.get() {
                    Answer::Cancel
                } else {
                    Answer::Drop
                };
            }
            self.seen_down.set(true);
            if self.after_lost_press {
                return Answer::Go;
            }
            if over_home() {
                if self.been_away.get() {
                    return Answer::Home;
                }
            } else {
                self.been_away.set(true);
            }
            Answer::Go
        }

        /// Whether the cursor is inside the Arke client area, on Arke itself rather than on
        /// another program's window on top of it (#128).
        fn cursor_home(&self) -> bool {
            if self.home.is_invalid() || super::other_window_at_cursor(self.home) {
                return false;
            }
            // Pointers are valid; home is this thread's window and can't close during the drag
            // loop.
            let mut cursor = POINT::default();
            let mut rect = RECT::default();
            // SAFETY: a valid out pointer.
            if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
                return false;
            }
            // SAFETY: home is a live window of this thread; a valid out pointer.
            if unsafe { GetClientRect(self.home, &raw mut rect) }.is_err() {
                return false;
            }
            let mut origin = POINT::default();
            // SAFETY: home is a live window of this thread; a valid in/out pointer.
            if !unsafe { ClientToScreen(self.home, &raw mut origin) }.as_bool() {
                return false;
            }
            let (x, y) = (cursor.x - origin.x, cursor.y - origin.y);
            x >= INSET && y >= INSET && x < rect.right - INSET && y < rect.bottom - INSET
        }
    }

    impl IDropSource_Impl for ReturnAware_Impl {
        fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if escape.as_bool() {
                self.end.set(super::End::Escape);
                return DRAGDROP_S_CANCEL;
            }
            let down = super::button_held(keys.0, super::finger_down);
            if !down && !self.again.get() {
                let refused = self.over.borrow_mut().released();
                if let Some(over) = refused {
                    self.changes(over);
                }
            }
            // Also when the button was let go: the next drag starts by entering the window here,
            // and drops on it.
            if self.again.get() {
                self.end.set(super::End::Again);
                return DRAGDROP_S_CANCEL;
            }
            let (asked, away) = (self.asked.replace(true), self.been_away.get());
            if !asked {
                log::info!(
                    "drag out: first asked ({})",
                    super::cursor_window_note(self.home)
                );
            }
            let answer = self.answer(down, || self.cursor_home());
            if !away && self.been_away.get() {
                log::info!(
                    "drag out: off Arke ({})",
                    super::cursor_window_note(self.home)
                );
            }
            match answer {
                Answer::Drop => {
                    // The program under the pointer now is the one the drop goes to.
                    self.end.set(super::End::Dropped);
                    *self.target.borrow_mut() = super::program_at_cursor();
                    if let Some(watch) = &self.watch {
                        watch.dropped.set(true);
                    }
                    DRAGDROP_S_DROP
                }
                Answer::Cancel => {
                    self.end.set(super::End::ReleasedEarly);
                    DRAGDROP_S_CANCEL
                }
                Answer::Home => {
                    log::info!(
                        "drag out: the pointer is back over Arke ({}), handing back",
                        super::cursor_window_note(self.home)
                    );
                    self.end.set(super::End::HandedBack);
                    self.returned.set(true);
                    DRAGDROP_S_CANCEL
                }
                Answer::Go => HRESULT(0),
            }
        }

        fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
            self.note_answer(effect);
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;
    use windows::Win32::System::Com::{
        CoCreateInstance, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
    };
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::HDROP;
    use windows::core::w;

    use crate::windows::fileops::Com;
    use crate::windows::fileops::clipboard::parse_hdrop;

    /// A finger holds a drag as a button does, and is only asked when no button is down (#1621).
    #[test]
    fn a_finger_holds_a_drag_like_a_button() {
        use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MK_SHIFT};
        assert!(button_held(MK_LBUTTON.0, || panic!("a button is down")));
        assert!(button_held(MK_RBUTTON.0 | MK_SHIFT.0, || panic!(
            "a button is down"
        )));
        assert!(button_held(MK_SHIFT.0, || true));
        assert!(!button_held(MK_SHIFT.0, || false));
        assert!(!button_held(0, || false));
    }

    /// Each way a drag out can end has its own line, naming the program a drop went to.
    #[test]
    fn a_drag_ends_with_one_line_saying_why() {
        assert_eq!(
            end_line(End::Dropped, Some("notepad.exe"), 1),
            "drag out: dropped on notepad.exe, effect 0x1"
        );
        assert_eq!(
            end_line(End::Dropped, None, 0),
            "drag out: dropped on an unknown program, no effect (it refused it, or moves the files \
             itself)"
        );
        assert_eq!(
            end_line(End::Escape, None, 0),
            "drag out: cancelled with Esc"
        );
        assert!(end_line(End::ReleasedEarly, None, 0).contains("released before"));
        assert!(end_line(End::HandedBack, None, 0).contains("back over Arke"));
        assert!(end_line(End::Open, None, 0).contains("capture lost"));
    }

    fn format(cf: u16) -> FORMATETC {
        FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0.cast_unsigned(),
        }
    }

    /// Drops `data` on `target` through the shell's own drop target for it, the way a launcher
    /// toolbar or Explorer does when files land on a shortcut.
    fn drop_on(target: &Path, data: &windows::Win32::System::Com::IDataObject) {
        use windows::Win32::Foundation::{HWND, POINTL};
        use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget};
        use windows::Win32::System::SystemServices::MK_LBUTTON;
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{
            ILFindLastID, IShellFolder, SHBindToParent, SHParseDisplayName,
        };
        let name = wide(target.as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: name is NUL-terminated; the PIDL is freed at the end.
        unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }.unwrap();
        // SAFETY: pidl is a valid absolute PIDL.
        let folder: IShellFolder = unsafe { SHBindToParent(pidl, None) }.unwrap();
        // SAFETY: pidl is valid; the child points into it, which lives until the end.
        let child = [unsafe { ILFindLastID(pidl) }.cast_const()];
        // SAFETY: a valid folder and child ID for the call.
        let drop: IDropTarget =
            unsafe { folder.GetUIObjectOf(HWND::default(), &child, None) }.unwrap();
        let keys = windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS(MK_LBUTTON.0);
        let mut effect = DROPEFFECT(7);
        // SAFETY: a valid data object and a valid in/out effect.
        unsafe { drop.DragEnter(data, keys, POINTL::default(), &raw mut effect) }.unwrap();
        let mut effect = DROPEFFECT(7);
        // SAFETY: a valid data object and a valid in/out effect.
        unsafe { drop.Drop(data, keys, POINTL::default(), &raw mut effect) }.unwrap();
        // SAFETY: allocated by SHParseDisplayName with the COM allocator; not used after this.
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast_const().cast())) };
    }

    /// #109 for real: files dropped on a shortcut reach the program it starts. A shortcut to a
    /// script that writes its arguments stands in for Notepad on a launcher toolbar.
    #[test]
    #[ignore = "starts cmd.exe through the shell; run by hand"]
    fn files_dropped_on_a_shortcut_reach_its_program() {
        let tmp_dir = crate::windows::long_tempdir("arke-drop-");
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("dropped.txt");
        std::fs::write(&file, "x").unwrap();
        let script = dir.join("args.cmd");
        std::fs::write(&script, "@echo %*> \"%~dp0args.txt\"\r\n").unwrap();
        let _com = Com::init().unwrap();
        let shortcut = dir.join("args.lnk");
        // A ShellLink object saved through IPersistFile; strings are NUL-terminated.
        {
            use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, IPersistFile};
            use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
            use windows::core::Interface as _;
            // SAFETY: COM is initialized on this thread.
            let link: IShellLinkW =
                unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
            let target = wide(script.as_os_str());
            // SAFETY: target is NUL-terminated and outlives the call.
            unsafe { link.SetPath(PCWSTR(target.as_ptr())) }.unwrap();
            let save = wide(shortcut.as_os_str());
            let file = link.cast::<IPersistFile>().unwrap();
            // SAFETY: save is NUL-terminated and outlives the call.
            unsafe { file.Save(PCWSTR(save.as_ptr()), true) }.unwrap();
        }
        let wait = |what: &str| {
            let out = dir.join("args.txt");
            for _ in 0..50 {
                if let Ok(text) = std::fs::read_to_string(&out) {
                    let _ = std::fs::remove_file(&out);
                    return text;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            panic!("{what}: the script never ran");
        };

        let data = drag_data_object(std::slice::from_ref(&file)).unwrap();
        add_hdrop(&data, std::slice::from_ref(&file)).unwrap();
        drop_on(&shortcut, &data);
        let got = wait("Arke's drag");
        assert!(got.contains("dropped.txt"), "{got:?}");
    }

    /// Items in the object's Shell IDList Array (a CIDA: item count, then offsets); `None` when
    /// it can't be read.
    fn id_count(object: &windows::Win32::System::Com::IDataObject, ids: u16) -> Option<u32> {
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(ids)) }.ok()?;
        // SAFETY: a Shell IDList Array medium holds an HGLOBAL.
        let global = unsafe { medium.u.hGlobal };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(global) }.cast::<u32>();
        // SAFETY: the block is locked and starts with the item count; read unaligned.
        let count = unsafe { ptr.read_unaligned() };
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        Some(count)
    }

    /// #109: dragged local files carry their Shell IDList Array, like Explorer's drags. The empty
    /// shell object used before offered that format too, with no items in it, so targets that
    /// take only it (launcher toolbar shortcuts) got nothing. Network paths aren't parsed (it
    /// could wait on the network) and keep the plain object.
    #[test]
    fn drags_of_local_files_carry_shell_ids() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let _com = Com::init().unwrap();
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        assert_eq!(id_count(&drag_data_object(&[a, b]).unwrap(), ids), Some(2));
        let network = drag_data_object(&[PathBuf::from(r"\\no-such-server\share\a.txt")]);
        let network = network.unwrap();
        // Offered, but there is nothing in it: what every drag used to give.
        // SAFETY: format is valid for the call.
        assert!(unsafe { network.QueryGetData(&format(ids)) }.is_ok());
        assert_eq!(
            id_count(&network, ids).unwrap_or(0),
            0,
            "network paths stay plain"
        );
    }

    /// #1583: File Explorer copies within the drop, with both programs waiting, unless the dragged
    /// object says the copy can go on in the background.
    #[test]
    fn a_drop_can_go_on_in_the_background() {
        use windows::Win32::UI::Shell::IDataObjectAsyncCapability;
        use windows::core::Interface as _;
        let tmp_dir = crate::windows::long_tempdir("arke-drag-async-");
        let file = tmp_dir.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        let _com = Com::init().unwrap();
        let data = DragData::new(&[file]).unwrap();
        let capability = data.object.cast::<IDataObjectAsyncCapability>().unwrap();
        // SAFETY: a plain call on a valid object.
        let background = unsafe { capability.GetAsyncMode() }.unwrap();
        assert!(
            background.as_bool(),
            "the drop would hold up both programs until the files are copied"
        );
    }

    /// The formats an object offers, in its own order, as (format, storage media).
    fn formats(object: &windows::Win32::System::Com::IDataObject) -> Vec<(u16, u32)> {
        use windows::Win32::System::Com::DATADIR_GET;
        let mut found = Vec::new();
        // SAFETY: a plain call on a valid data object.
        let list = unsafe { object.EnumFormatEtc(DATADIR_GET.0.cast_unsigned()) }.unwrap();
        loop {
            let mut one = [FORMATETC::default()];
            let mut got = 0u32;
            // SAFETY: the enumerator fills one FORMATETC at a time into a valid buffer.
            if unsafe { list.Next(&mut one, Some(&raw mut got)) }.is_err() || got == 0 {
                break;
            }
            found.push((one[0].cfFormat, one[0].tymed));
        }
        found
    }

    /// The bytes of one format, `None` when it can't be read.
    fn bytes(object: &windows::Win32::System::Com::IDataObject, cf: u16) -> Option<Vec<u8>> {
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(cf)) }.ok()?;
        // SAFETY: an HGLOBAL medium was asked for.
        let global = unsafe { medium.u.hGlobal };
        // SAFETY: a valid HGLOBAL.
        let size = unsafe { windows::Win32::System::Memory::GlobalSize(global) };
        // SAFETY: a valid HGLOBAL; unlocked below.
        let ptr = unsafe { GlobalLock(global) }.cast::<u8>();
        let read = (!ptr.is_null()).then(|| {
            // SAFETY: the block is locked and `size` bytes long.
            unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec()
        });
        // The last unlock reports itself as a failure (zero with NO_ERROR): nothing to check.
        // SAFETY: pairs with the GlobalLock above.
        let _ = unsafe { GlobalUnlock(global) };
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
        read
    }

    /// The data object Explorer drags for `paths` (all in one folder): the folder's own, from
    /// `IShellFolder::GetUIObjectOf`.
    fn explorer_object(paths: &[PathBuf]) -> windows::Win32::System::Com::IDataObject {
        use windows::Win32::UI::Shell::Common::ITEMIDLIST;
        use windows::Win32::UI::Shell::{
            ILFindLastID, IShellFolder, SHBindToParent, SHParseDisplayName,
        };
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        // The PIDLs are freed at the end, after the call that reads the children pointing into
        // them.
        for path in paths {
            let name = wide(path.as_os_str());
            let mut pidl = std::ptr::null_mut();
            // SAFETY: name is NUL-terminated; pidl is an out variable, freed at the end.
            unsafe { SHParseDisplayName(PCWSTR(name.as_ptr()), None, &raw mut pidl, 0, None) }
                .unwrap();
            pidls.push(pidl);
        }
        // SAFETY: the first PIDL is a valid absolute one.
        let folder: IShellFolder = unsafe { SHBindToParent(pidls[0], None) }.unwrap();
        let children: Vec<*const ITEMIDLIST> = pidls
            .iter()
            // SAFETY: each PIDL is valid; its last ID points into it, which lives until the end.
            .map(|p| unsafe { ILFindLastID(p.cast_const()) }.cast_const())
            .collect();
        // SAFETY: a valid folder and child IDs for the call.
        let object = unsafe { folder.GetUIObjectOf(HWND::default(), &children, None) }.unwrap();
        for pidl in pidls {
            // SAFETY: allocated by SHParseDisplayName with the COM allocator; freed once each.
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast_const().cast())) };
        }
        object
    }

    /// A Shell IDList Array (CIDA) taken apart: the folder's ID list and each item's, as bytes
    /// with their terminators.
    fn cida(bytes: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let list = |mut at: usize| {
            let start = at;
            loop {
                let size = usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
                at += size.max(2);
                if size == 0 {
                    return bytes[start..at].to_vec();
                }
            }
        };
        let count = word(0);
        let items = (1..=count).map(|i| list(word(4 + 4 * i))).collect();
        (list(word(4)), items)
    }

    /// The file system path of an ID list, empty when it has none (the desktop).
    fn path_of(ids: &[u8]) -> String {
        let mut path = [0u16; 260];
        // A list without a file system path leaves the buffer empty, which is the answer then.
        // SAFETY: ids is a whole, zero-terminated ID list (ITEMIDLIST is byte-aligned).
        let _ = unsafe {
            windows::Win32::UI::Shell::SHGetPathFromIDListW(
                ids.as_ptr()
                    .cast::<windows::Win32::UI::Shell::Common::ITEMIDLIST>(),
                &mut path,
            )
        };
        let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        String::from_utf16_lossy(&path[..end])
    }

    /// Chat apps (WeChat) take files dragged from Explorer but not from Arke. Arke's drag of files
    /// from one folder is now shaped like Explorer's: the same formats in the same order, the same
    /// bytes for the file list and the first file's name, and shell IDs given as the folder plus
    /// one-level items, the items byte for byte. Before, they were full IDs under the desktop, a
    /// shape Explorer never drags. The folder's own ID differs between any two binds (a field
    /// changes each time, even between two Explorer objects), so it is compared by its path and
    /// its length.
    #[test]
    fn drags_from_one_folder_match_explorers() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-ex-");
        let dir = tmp_dir.path().to_path_buf();
        let a = dir.join("a.txt");
        let b = dir.join("b 報告.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let paths = [a, b];
        let _com = Com::init().unwrap();
        let arke = drag_data_object(&paths).unwrap();
        add_hdrop(&arke, &paths).unwrap();
        let explorer = explorer_object(&paths);
        assert_eq!(formats(&arke), formats(&explorer));
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        // SAFETY: registers (or looks up) a format name.
        let name = unsafe { RegisterClipboardFormatW(w!("FileNameW")) } as u16;
        for (cf, what) in [(CF_HDROP.0, "CF_HDROP"), (name, "FileNameW")] {
            let theirs = bytes(&explorer, cf);
            assert!(theirs.is_some(), "Explorer offers {what}");
            assert_eq!(bytes(&arke, cf), theirs, "{what}");
        }
        let (our_folder, our_items) = cida(&bytes(&arke, ids).unwrap());
        let (their_folder, their_items) = cida(&bytes(&explorer, ids).unwrap());
        assert_eq!(our_items, their_items, "items");
        assert_eq!(path_of(&our_folder), dir.to_string_lossy());
        assert_eq!(path_of(&our_folder), path_of(&their_folder));
        assert_eq!(our_folder.len(), their_folder.len(), "folder ID length");
    }

    /// Items from different folders (search results) still go in one object, all of them.
    #[test]
    fn drags_from_several_folders_carry_every_id() {
        let tmp_dir = crate::windows::long_tempdir("arke-drag-mix-");
        let dir = tmp_dir.path().to_path_buf();
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = dir.join("a.txt");
        let b = sub.join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let paths = [a, b];
        let _com = Com::init().unwrap();
        let object = drag_data_object(&paths).unwrap();
        add_hdrop(&object, &paths).unwrap();
        // SAFETY: registers (or looks up) a format name.
        let ids = unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) } as u16;
        assert_eq!(id_count(&object, ids), Some(2));
        // SAFETY: format is valid for the call; the medium is released below.
        let mut medium = unsafe { object.GetData(&format(CF_HDROP.0)) }.unwrap();
        // SAFETY: a CF_HDROP medium holds an HGLOBAL.
        let hdrop = unsafe { medium.u.hGlobal };
        assert_eq!(parse_hdrop(HDROP(hdrop.0)), paths);
        // SAFETY: releases the medium GetData returned, once.
        unsafe { windows::Win32::System::Ole::ReleaseStgMedium(&raw mut medium) };
    }

    #[test]
    fn the_common_folder_is_found_only_when_all_share_it() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            common_parent(&[p(r"C:\a\x.txt"), p(r"C:\a\y")]),
            Some(Path::new(r"C:\a"))
        );
        assert_eq!(common_parent(&[p(r"C:\a\x.txt"), p(r"C:\b\y")]), None);
        assert_eq!(common_parent(&[p(r"C:\a\x.txt"), p(r"C:\a\sub\y")]), None);
        assert_eq!(common_parent(&[p(r"C:\")]), None, "a drive has no folder");
        assert_eq!(common_parent(&[]), None);
    }

    /// #1433: a program that turns a drag down for a moment, as browsers do, isn't said to refuse
    /// it; one that keeps to it is, and at the drop any refusal counts.
    #[test]
    fn a_refusal_counts_once_it_lasts_or_at_the_drop() {
        let start = std::time::Instant::now();
        let at = |ms| start + std::time::Duration::from_millis(ms);
        let over = |window, takes| {
            Some(Over {
                window,
                explorer: false,
                takes,
            })
        };
        let no = || false;
        let mut answers = Answers::default();
        assert_eq!(answers.answered(1, no, false, at(0)), over(1, true));
        assert_eq!(answers.answered(1, no, false, at(100)), None);
        assert_eq!(answers.answered(1, no, true, at(150)), None, "it does");
        assert_eq!(answers.answered(1, no, false, at(160)), None);
        assert_eq!(
            answers.answered(1, no, false, at(300)),
            None,
            "counted anew"
        );
        assert_eq!(answers.answered(1, no, false, at(360)), over(1, false));
        assert_eq!(answers.released(), None, "said already");

        assert_eq!(answers.answered(2, no, false, at(400)), over(2, true));
        assert_eq!(answers.released(), over(2, false));
        assert_eq!(answers.answered(3, no, true, at(500)), over(3, true));
        assert_eq!(answers.released(), None, "it takes them");
    }

    /// #326: a drag handed to Windows after Alt+Tab took the mouse drops only once Windows has
    /// seen the button down in it (Arke, in the background, can't read the button), and passing
    /// over Arke doesn't hand it back. An ordinary drag out drops on release and returns home.
    #[test]
    fn a_drag_after_a_lost_press_drops_only_once_the_button_was_seen() {
        use super::drag_source::{Answer, ReturnAware};
        use windows::Win32::Foundation::HWND;
        let lost = ReturnAware::new(HWND::default(), true, None);
        assert_eq!(
            lost.answer(false, || true),
            Answer::Cancel,
            "never seen down"
        );
        assert_eq!(lost.answer(true, || true), Answer::Go, "over Arke: goes on");
        assert_eq!(lost.answer(false, || false), Answer::Drop);

        let ordinary = ReturnAware::new(HWND::default(), false, None);
        assert_eq!(ordinary.answer(true, || false), Answer::Go);
        assert_eq!(ordinary.answer(true, || true), Answer::Home);
        assert_eq!(ordinary.answer(false, || false), Answer::Drop);

        // #1261: handed over with the pointer still on Arke's edge, the drag stays Windows'
        // until the pointer has been off Arke; then coming back hands it back.
        let edge = ReturnAware::new(HWND::default(), false, None);
        assert_eq!(edge.answer(true, || true), Answer::Go, "not off Arke yet");
        assert_eq!(edge.answer(true, || true), Answer::Go);
        assert_eq!(edge.answer(true, || false), Answer::Go, "off Arke");
        assert_eq!(edge.answer(true, || true), Answer::Home, "back over Arke");
    }
}
