// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reading an SQLite database (Subversion's `wc.db`) with the system's own SQLite: Windows has had
//! `winsqlite3.dll` since Windows 10, and Linux has `libsqlite3.so.0` wherever Subversion is
//! installed. Loaded at run time, for the few who have such a working copy.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;

/// `sqlite3` and `sqlite3_stmt` (opaque).
type Raw = *mut c_void;

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const NULL: c_int = 5;
const OPEN_READONLY: c_int = 0x1;
#[cfg(test)]
const OPEN_TO_MAKE: c_int = 0x2 | 0x4;
/// `SQLITE_TRANSIENT`: SQLite makes a copy of what is bound.
const COPIED: isize = -1;
/// How long another program's change is waited for before giving up.
const BUSY_MS: c_int = 2000;

/// Where the functions are.
#[cfg(windows)]
mod library {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{PCSTR, w};

    pub(super) struct Library(HMODULE);

    impl Library {
        pub(super) fn load() -> Option<Self> {
            // SAFETY: a plain load restricted to System32 (no current-directory or PATH search,
            // so no planted copy). Never freed: the functions live for the rest of the process.
            unsafe { LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()
                .map(Self)
        }

        /// The address of the function `name`.
        pub(super) fn find(&self, name: &std::ffi::CStr) -> Option<*const ()> {
            // SAFETY: the name ends with a NUL and the module is loaded.
            let found = unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr().cast())) }?;
            Some(found as *const ())
        }
    }
}

/// Where the functions are.
#[cfg(unix)]
mod library {
    use std::ffi::c_void;

    pub(super) struct Library(*mut c_void);

    impl Library {
        pub(super) fn load() -> Option<Self> {
            // SAFETY: a plain load of a system library by its versioned name. Never closed: the
            // functions live for the rest of the process.
            let library = unsafe { libc::dlopen(c"libsqlite3.so.0".as_ptr(), libc::RTLD_NOW) };
            (!library.is_null()).then_some(Self(library))
        }

        /// The address of the function `name`.
        pub(super) fn find(&self, name: &std::ffi::CStr) -> Option<*const ()> {
            // SAFETY: the name ends with a NUL and the library is loaded.
            let found = unsafe { libc::dlsym(self.0, name.as_ptr()) };
            (!found.is_null()).then_some(found.cast_const().cast())
        }
    }
}

/// A browser has no SQLite.
#[cfg(not(any(windows, unix)))]
mod library {
    pub(super) struct Library;

    impl Library {
        pub(super) fn load() -> Option<Self> {
            None
        }

        pub(super) fn find(&self, _name: &std::ffi::CStr) -> Option<*const ()> {
            None
        }
    }
}

macro_rules! api {
    ($($field:ident: fn($($arg:ty),*) -> $ret:ty = $symbol:literal;)*) => {
        /// The SQLite functions used. SQLite is a C library with one calling convention on x64
        /// and ARM64, where `extern "C"` is the DLL's too.
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }

        impl Api {
            fn load() -> Option<Self> {
                let library = library::Library::load()?;
                Some(Self {
                    $($field: {
                        let found = library.find($symbol)?;
                        // SAFETY: the signature is the one in SQLite's documented, stable C API.
                        unsafe {
                            std::mem::transmute::<
                                *const (),
                                unsafe extern "C" fn($($arg),*) -> $ret,
                            >(found)
                        }
                    },)*
                })
            }
        }
    };
}

api! {
    open: fn(*const c_char, *mut Raw, c_int, *const c_char) -> c_int = c"sqlite3_open_v2";
    close: fn(Raw) -> c_int = c"sqlite3_close_v2";
    busy_timeout: fn(Raw, c_int) -> c_int = c"sqlite3_busy_timeout";
    prepare: fn(Raw, *const c_char, c_int, *mut Raw, *mut *const c_char) -> c_int
        = c"sqlite3_prepare_v2";
    finalize: fn(Raw) -> c_int = c"sqlite3_finalize";
    bind_text: fn(Raw, c_int, *const c_char, c_int, isize) -> c_int = c"sqlite3_bind_text";
    step: fn(Raw) -> c_int = c"sqlite3_step";
    column_type: fn(Raw, c_int) -> c_int = c"sqlite3_column_type";
    column_int64: fn(Raw, c_int) -> i64 = c"sqlite3_column_int64";
    column_blob: fn(Raw, c_int) -> *const c_void = c"sqlite3_column_blob";
    column_bytes: fn(Raw, c_int) -> c_int = c"sqlite3_column_bytes";
}

/// The functions, loaded once; `None` where the system has no SQLite.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

/// An open database.
pub(super) struct Database {
    api: &'static Api,
    raw: Raw,
}

impl Drop for Database {
    fn drop(&mut self) {
        // SAFETY: opened in `with`, closed once, and no query outlives the borrow of `self`.
        unsafe { (self.api.close)(self.raw) };
    }
}

/// One row of a query's answer, good until the next one.
pub(super) struct Row<'q> {
    api: &'static Api,
    query: Raw,
    /// The row is of this query.
    of: std::marker::PhantomData<&'q ()>,
}

impl Row<'_> {
    /// The number in `column`, unless it is empty.
    pub(super) fn number(&self, column: c_int) -> Option<i64> {
        // SAFETY: the query is on a row; a column that isn't there reads as empty.
        let kind = unsafe { (self.api.column_type)(self.query, column) };
        if kind == NULL {
            return None;
        }
        // SAFETY: as above.
        Some(unsafe { (self.api.column_int64)(self.query, column) })
    }

    /// The bytes in `column`, unless it is empty.
    pub(super) fn bytes(&self, column: c_int) -> Option<&[u8]> {
        // SAFETY: the query is on a row; a column that isn't there reads as empty.
        let kind = unsafe { (self.api.column_type)(self.query, column) };
        if kind == NULL {
            return None;
        }
        // SAFETY: as above. The bytes are asked for before their length, as SQLite wants it.
        let start = unsafe { (self.api.column_blob)(self.query, column) };
        // SAFETY: as above.
        let len = unsafe { (self.api.column_bytes)(self.query, column) };
        // A text without a letter has no address.
        if start.is_null() {
            return Some(&[]);
        }
        // SAFETY: SQLite has `len` bytes there until the query steps on, which takes `&mut` of
        // what this row borrows.
        Some(unsafe { std::slice::from_raw_parts(start.cast(), usize::try_from(len).ok()?) })
    }

    /// The text in `column`, unless it is empty.
    pub(super) fn text(&self, column: c_int) -> Option<&str> {
        std::str::from_utf8(self.bytes(column)?).ok()
    }
}

impl Database {
    /// Opens the database at `path` to read only.
    pub(super) fn open(path: &Path) -> Option<Self> {
        Self::with(path, OPEN_READONLY)
    }

    /// Makes one, for a test.
    #[cfg(test)]
    pub(super) fn create(path: &Path) -> Option<Self> {
        Self::with(path, OPEN_TO_MAKE)
    }

    fn with(path: &Path, how: c_int) -> Option<Self> {
        let api = api()?;
        // SQLite takes UTF-8 on Windows too.
        let name = CString::new(path.to_str()?).ok()?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: the name ends with a NUL, and `raw` is a place for the handle.
        let opened = unsafe { (api.open)(name.as_ptr(), &raw mut raw, how, std::ptr::null()) };
        // One that failed to open has to be closed too.
        let database = Self { api, raw };
        if opened != OK {
            return None;
        }
        // SAFETY: the database is open.
        unsafe { (api.busy_timeout)(raw, BUSY_MS) };
        Some(database)
    }

    /// Runs `query` with `words` for its `?1`, `?2`..., and gives `each` its rows. `None` when it
    /// fails, or once `each` says so.
    pub(super) fn rows(
        &self,
        query: &CStr,
        words: &[&str],
        mut each: impl FnMut(&Row<'_>) -> Option<()>,
    ) -> Option<()> {
        /// Ends the query whichever way out is taken.
        struct Query(&'static Api, Raw);
        impl Drop for Query {
            fn drop(&mut self) {
                // SAFETY: prepared below, ended once; a null one is fine too.
                unsafe { (self.0.finalize)(self.1) };
            }
        }
        let api = self.api;
        let mut raw = std::ptr::null_mut();
        // SAFETY: the database is open, the text ends with a NUL (so its length may be left out),
        // and `raw` is a place for the query.
        let prepared = unsafe {
            (api.prepare)(
                self.raw,
                query.as_ptr(),
                -1,
                &raw mut raw,
                std::ptr::null_mut(),
            )
        };
        let query = Query(api, raw);
        if prepared != OK {
            return None;
        }
        for (at, word) in (1..).zip(words) {
            let len = c_int::try_from(word.len()).ok()?;
            // SAFETY: the query is prepared, and SQLite copies the `len` bytes.
            let bound = unsafe { (api.bind_text)(query.1, at, word.as_ptr().cast(), len, COPIED) };
            if bound != OK {
                return None;
            }
        }
        loop {
            // SAFETY: the query is prepared, and no row of it is held.
            match unsafe { (api.step)(query.1) } {
                ROW => each(&Row {
                    api,
                    query: query.1,
                    of: std::marker::PhantomData,
                })?,
                DONE => return Some(()),
                _ => return None,
            }
        }
    }
}
