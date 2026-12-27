// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The apps a file's "Open with" submenu lists (#821): the ones Windows recommends for the
//! file's type, as File Explorer's submenu lists them, and opening the file with one of them.
//!
//! Only the menu host calls these (`arke.exe --shell-host`, the app's `shell_host.rs`), never
//! Arke's own process: opening a file with an app (`IAssocHandler::Invoke`) may create the app's
//! own COM objects in the process that asks, and Arke loads nothing third-party. The list comes
//! from the registry (`SHAssocEnumHandlers`); each app's icon is sent as where it is (a file and
//! an index), for Arke to read as data. Both run on a thread of the host, in an STA of their own.

use std::path::Path;

use arke_core::{SortKey, wide};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::UI::Shell::{
    ASSOC_FILTER_RECOMMENDED, ASSOCF_INIT_BYEXENAME, ASSOCF_INIT_IGNOREUNKNOWN,
    ASSOCSTR_DELEGATEEXECUTE, ASSOCSTR_EXECUTABLE, BHID_DataObject, IAssocHandler,
    IObjectWithProgID, IShellItem, SHARD_PATHW, SHAddToRecentDocs, SHAssocEnumHandlers,
    SHCreateItemFromParsingName,
};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::error::PlatformError;
use crate::types::AssocApp;
use crate::windows::assoc::associated;
use crate::windows::fileops::Com;
use crate::windows::viewsite::Class;
use crate::windows::{long_path, photo_viewer, viewsite};

/// At most this many apps are listed: File Explorer's submenu has a handful.
const MOST: usize = 16;

/// The apps Windows recommends for `path`'s type, in its order. Empty for a file without an
/// extension. Menu host only, on a background thread.
pub fn recommended_apps(path: &Path) -> Result<Vec<AssocApp>, PlatformError> {
    let _com = Com::init()?;
    let Some(ext) = dotted_extension(path) else {
        return Ok(Vec::new());
    };
    Ok(handlers(&ext)?.iter().filter_map(app_of).collect())
}

/// Opens `path` with the app Windows names `id` (an [`AssocApp::id`] from
/// [`recommended_apps`]), as File Explorer's "Open with" submenu does. `view` is the sort of the
/// folder view it is opened from (`SortSpec::keys`), `None` outside one: a packaged app gets
/// that view, as from File Explorer, so Photos steps through the folder in its order (#2172), and
/// Windows Photo Viewer the folder's pictures in that order (`photo_viewer.rs`).
/// `Ok(false)` when Windows no longer offers that app for the file's type. Menu host only, on a
/// background thread.
pub fn open_with_app(
    path: &Path,
    id: &str,
    view: Option<&[SortKey]>,
) -> Result<bool, PlatformError> {
    let _com = Com::init()?;
    let Some(ext) = dotted_extension(path) else {
        return Ok(false);
    };
    let Some(handler) = handlers(&ext)?.into_iter().find(|handler| {
        // SAFETY: plain COM call on this STA thread; the string is freed by `take`.
        unsafe { handler.GetName() }
            .ok()
            .map(take)
            .is_some_and(|name| name.eq_ignore_ascii_case(id))
    }) else {
        return Ok(false);
    };
    // Through the app's class, as a double-click opens it: `IAssocHandler::Invoke` takes no view,
    // and for a type whose default app Windows wants to ask about again (one more app for it was
    // installed), it shows "How do you want to open this file?" whichever app was picked.
    if let Some((class, verb)) = class_of(&handler, id) {
        let file_type = match &class {
            Class::Type(name) => Some(name.as_str()),
            Class::Program(_) => None,
        };
        if let Some((keys, file_type)) = view.zip(file_type) {
            match photo_viewer::open_in_order(path, file_type, keys.iter().copied()) {
                Ok(true) => {
                    let file = wide(path.as_os_str());
                    // As the shell does for what it opens itself; it honors the user's setting.
                    // SAFETY: a NUL-terminated wide path that lives past the call.
                    unsafe {
                        SHAddToRecentDocs(
                            SHARD_PATHW.0.cast_unsigned(),
                            Some(file.as_ptr().cast()),
                        );
                    }
                    return Ok(true);
                }
                Ok(false) => {}
                Err(err) => log::info!("{} opens without its folder: {err}", path.display()),
            }
        }
        // Classic programs never get the view: handed one, Windows Photo Viewer stays on
        // "Loading..." (#412).
        let site = view
            .filter(|_| viewsite::handler_wants_site(file_type))
            .and_then(|keys| viewsite::site(path, keys.iter().copied()));
        match viewsite::open_as_class(path, &class, verb.name(), site.as_ref()) {
            Ok(()) => return Ok(true),
            // Declined where Windows asked (as an administrator, say): not to be asked again.
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(true),
            // Not started: the shell failed before handing the app anything.
            Err(err) => log::info!(
                "could not open {} with {id} by {class:?}: {err}",
                path.display()
            ),
        }
    } else {
        log::info!("{id} opens {ext} by no class of its own");
    }
    // Past `MAX_PATH`, by a form short enough (#645).
    let file = wide(long_path::shell_form(path).as_os_str());
    // SAFETY: COM is initialized on this thread; `file` is NUL-terminated and outlives the call.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(file.as_ptr()), None) }?;
    // SAFETY: plain COM call on this STA thread.
    let data: IDataObject = unsafe { item.BindToHandler(None, &BHID_DataObject) }?;
    // SAFETY: plain COM call; the handler starts its app with the file.
    unsafe { handler.Invoke(&data) }?;
    Ok(true)
}

/// Which verb of a class opens a file with its app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpeningVerb {
    Open,
    /// The class's default one, whatever it is.
    Default,
}

impl OpeningVerb {
    const fn name(self) -> Option<&'static str> {
        match self {
            Self::Open => Some("open"),
            Self::Default => None,
        }
    }
}

/// The class (ProgID) `handler`, named `id`, opens files by, and the verb to open them with.
/// `None` when none is known to start it.
///
/// The handler says its class itself: its name doesn't tell a packaged app, which Windows may name
/// by what it shows ("Photos") or by its program's path. A program only picked once in "Open with"
/// has none for the type, but Windows keeps how the program itself opens files.
fn class_of(handler: &IAssocHandler, id: &str) -> Option<(Class, OpeningVerb)> {
    let own = handler.cast::<IObjectWithProgID>().ok().and_then(|named| {
        // SAFETY: plain COM call on this STA thread; the string is freed by `take`.
        let class = take(unsafe { named.GetProgID() }.ok()?);
        (!class.is_empty()).then_some(Class::Type(class))
    });
    let program = Path::new(id)
        .file_name()
        .filter(|_| Path::new(id).is_absolute())
        .map(|name| Class::Program(name.to_string_lossy().into_owned()));
    [own, program].into_iter().flatten().find_map(|class| {
        let verb = opening_verb(&class, id)?;
        Some((class, verb))
    })
}

/// The verb by which `class` starts the app named `id`: `open`, or its default one (Paint's
/// class only has that). `None` when neither is known to: the shell would run a script itself for a
/// class without a program of its own.
fn opening_verb(class: &Class, id: &str) -> Option<OpeningVerb> {
    let (name, flags) = match class {
        Class::Type(name) => (name, ASSOCF_INIT_IGNOREUNKNOWN),
        Class::Program(name) => (name, ASSOCF_INIT_IGNOREUNKNOWN | ASSOCF_INIT_BYEXENAME),
    };
    [OpeningVerb::Open, OpeningVerb::Default]
        .into_iter()
        .find(|verb| {
            let ask = |what| associated(name, flags, what, verb.name());
            // A packaged app is started by an object of Windows', a program by its path.
            ask(ASSOCSTR_DELEGATEEXECUTE).is_some()
                || ask(ASSOCSTR_EXECUTABLE).is_some_and(|exe| exe.eq_ignore_ascii_case(id))
        })
}

/// `path`'s extension with its dot (`.txt`), as Windows' associations are keyed. A name that
/// starts with its only dot (`.gitignore`) is all extension to Windows.
fn dotted_extension(path: &Path) -> Option<String> {
    if let Some(ext) = path.extension() {
        let ext = ext.to_str()?;
        return (!ext.is_empty()).then(|| format!(".{ext}"));
    }
    let name = path.file_name()?.to_str()?;
    (name.len() > 1 && name.starts_with('.')).then(|| name.to_owned())
}

/// The apps Windows recommends for the type `ext` (`.txt`), at most [`MOST`].
fn handlers(ext: &str) -> windows::core::Result<Vec<IAssocHandler>> {
    let ext = wide(ext);
    // SAFETY: COM is initialized on this thread; `ext` is NUL-terminated and outlives the call.
    let list = unsafe { SHAssocEnumHandlers(PCWSTR(ext.as_ptr()), ASSOC_FILTER_RECOMMENDED) }?;
    let mut found = Vec::new();
    while found.len() < MOST {
        let mut one: [Option<IAssocHandler>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: plain COM call; `one` has room for the one handler asked for, and `fetched`
        // is a valid out pointer. S_FALSE (none left) is a success with nothing fetched.
        unsafe { list.Next(&mut one, Some(&raw mut fetched)) }?;
        match one {
            [Some(handler)] if fetched == 1 => found.push(handler),
            _ => break,
        }
    }
    Ok(found)
}

/// The app `handler` stands for, with where its icon is; `None` when Windows has no name for it.
fn app_of(handler: &IAssocHandler) -> Option<AssocApp> {
    // SAFETY: plain COM calls on this STA thread; the strings are freed by `take`.
    let id = take(unsafe { handler.GetName() }.ok()?);
    // SAFETY: as above.
    let name = take(unsafe { handler.GetUIName() }.ok()?);
    if id.is_empty() || name.is_empty() {
        return None;
    }
    // A handler that gives no icon location (or fails to) shows its program's own icon, when the
    // program is known by its path.
    let icon = icon_of(handler).or_else(|| exe_icon(&id));
    Some(AssocApp { id, name, icon })
}

/// The icon of the program `id` names, when `id` is the path of an `.exe` (the first icon in
/// it, as File Explorer shows a program): where a handler's own icon location is missing. `None`
/// for anything else (a packaged app's name, a relative name).
fn exe_icon(id: &str) -> Option<(String, i32)> {
    let path = Path::new(id);
    let is_exe = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    (is_exe && path.is_absolute()).then(|| (id.to_owned(), 0))
}

/// Where `handler`'s icon is: the file and the index. A packaged app's is a reference into its
/// package (`@{…}`), not a file: none then.
fn icon_of(handler: &IAssocHandler) -> Option<(String, i32)> {
    let mut file = PWSTR::null();
    let mut index = 0i32;
    // SAFETY: plain COM call on this STA thread; both are valid out pointers.
    unsafe { handler.GetIconLocation(&raw mut file, &raw mut index) }.ok()?;
    let file = take(file);
    (!file.is_empty() && !file.starts_with('@')).then_some((file, index))
}

/// A string a COM call allocated, freed.
fn take(text: PWSTR) -> String {
    if text.0.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string allocated with CoTaskMemAlloc, not freed yet.
    let s = unsafe { text.to_string() }.unwrap_or_default();
    // SAFETY: as above; freed once, here.
    unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
    s
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Class, dotted_extension, exe_icon, opening_verb};

    /// A class is only used to open a file when it starts the app picked: for one that has no
    /// program of its own, the shell would run a script itself.
    #[test]
    fn a_class_opens_only_with_the_app_it_starts() {
        // A script's class starts the script: no app is named by that.
        let edit = |class| opening_verb(&class, r"C:\Tools\edit.exe");
        for class in ["batfile", "exefile", "NoSuchClass.arke-test"] {
            assert_eq!(edit(Class::Type(class.into())), None, "{class}");
        }
        // Another program's class isn't this one's, and one Windows knows nothing of has none.
        assert_eq!(edit(Class::Type("txtfile".into())), None);
        assert_eq!(edit(Class::Program("arke-test-no-such.exe".into())), None);
    }

    #[test]
    fn a_program_path_gives_its_first_icon() {
        assert_eq!(
            exe_icon(r"C:\Tools\Edit\edit.EXE"),
            Some((r"C:\Tools\Edit\edit.EXE".to_owned(), 0))
        );
        assert_eq!(exe_icon("notepad.exe"), None);
        assert_eq!(exe_icon("Microsoft.Photos_8wekyb3d8bbwe!App"), None);
        assert_eq!(exe_icon(r"C:\Tools\readme.txt"), None);
    }

    #[test]
    fn the_type_is_the_extension_with_its_dot() {
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\notes.txt")).as_deref(),
            Some(".txt")
        );
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\b.tar.gz")).as_deref(),
            Some(".gz")
        );
        assert_eq!(dotted_extension(Path::new(r"C:\a\README")), None);
        assert_eq!(
            dotted_extension(Path::new(r"C:\a\.gitignore")).as_deref(),
            Some(".gitignore")
        );
    }
}
