// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Windows' file associations say about a type or a class (`AssocQueryStringW`). Reads the
//! registry; nothing is written.

use arke_core::wide;
use windows::Win32::UI::Shell::{ASSOCF, ASSOCSTR, AssocQueryStringW};
use windows::core::{PCWSTR, PWSTR};

/// What is registered as `what` (with its `extra`: a verb, a `ShellEx` key name) for `assoc`, a
/// type (`.txt`) or a class (`txtfile`); `None` for nothing.
pub(crate) fn associated(
    assoc: &str,
    flags: ASSOCF,
    what: ASSOCSTR,
    extra: Option<&str>,
) -> Option<String> {
    let assoc = wide(assoc);
    let extra = extra.map(wide);
    // Room for a command line of any length Windows starts.
    let mut buffer = vec![0u16; 32_768];
    let mut len = u32::try_from(buffer.len()).ok()?;
    // SAFETY: `assoc` and `extra` are NUL-terminated; the buffer holds `len` characters.
    let asked = unsafe {
        AssocQueryStringW(
            flags,
            what,
            PCWSTR(assoc.as_ptr()),
            extra
                .as_ref()
                .map_or(PCWSTR::null(), |extra| PCWSTR(extra.as_ptr())),
            Some(PWSTR(buffer.as_mut_ptr())),
            &raw mut len,
        )
    };
    // `len` counts the terminating NUL.
    let text = buffer.get(..(len as usize).checked_sub(1)?)?;
    (asked.is_ok() && !text.is_empty()).then(|| String::from_utf16_lossy(text))
}
