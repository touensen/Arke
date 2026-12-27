// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Text the system converts: code page bytes to and from Unicode, and indirect strings
//! (`@file.dll,-123`) read from a module's string table.

use windows::Win32::Globalization::{
    GetACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar, WideCharToMultiByte,
};
use windows::core::PCSTR;

/// The encoding of the system's language, its ANSI code page; `None` when that is UTF-8 or one
/// that isn't known.
pub fn ansi_encoding() -> Option<&'static encoding_rs::Encoding> {
    // SAFETY: takes nothing and only reads the system's setting.
    encoding_of(unsafe { GetACP() })
}

fn encoding_of(page: u32) -> Option<&'static encoding_rs::Encoding> {
    Some(match page {
        874 => encoding_rs::WINDOWS_874,
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1252 => encoding_rs::WINDOWS_1252,
        1253 => encoding_rs::WINDOWS_1253,
        1254 => encoding_rs::WINDOWS_1254,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        _ => return None,
    })
}

/// `bytes` in code page `page`.
pub fn decode(bytes: &[u8], page: u32) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: pure conversion; without a buffer the call only returns the length.
    let len = unsafe { MultiByteToWideChar(page, flags, bytes, None) };
    let Ok(len) = usize::try_from(len) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let mut buf = vec![0u16; len];
    // SAFETY: pure conversion into a buffer of the length asked for.
    let n = unsafe { MultiByteToWideChar(page, flags, bytes, Some(&mut buf)) };
    buf.truncate(usize::try_from(n).unwrap_or(0));
    String::from_utf16_lossy(&buf)
}

/// `text` in code page `page`; `None` if a character has no place in it.
pub fn encode(text: &str, page: u32) -> Option<Vec<u8>> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return Some(Vec::new());
    }
    let mut lossy = windows::core::BOOL(0);
    // SAFETY: pure conversion; without a buffer the call only returns the length.
    let len = unsafe { WideCharToMultiByte(page, 0, &wide, None, PCSTR::null(), None) };
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    let mut out = vec![0u8; len];
    // SAFETY: pure conversion into a buffer of the length asked for; the flag pointer is valid
    // for the call.
    let n = unsafe {
        WideCharToMultiByte(
            page,
            0,
            &wide,
            Some(&mut out),
            PCSTR::null(),
            Some(&raw mut lossy),
        )
    };
    out.truncate(usize::try_from(n).ok()?);
    (!lossy.as_bool()).then_some(out)
}

/// `@file.dll,-123` read from the file's string table (environment variables expanded); any
/// other value is the name itself.
pub fn resolve_indirect(value: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::UI::Shell::SHLoadIndirectString;
    use windows::core::{HSTRING, PCWSTR};
    if !value.starts_with('@') {
        return value.to_owned();
    }
    let source = HSTRING::from(value);
    let mut expanded = vec![0u16; 1024];
    // SAFETY: source is NUL-terminated; the buffer and its length are passed together.
    let len = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut expanded)) } as usize;
    let expanded = if len == 0 || len > expanded.len() {
        source.to_vec()
    } else {
        expanded[..len.saturating_sub(1)].to_vec()
    };
    let mut wide = expanded;
    wide.push(0);
    let mut out = vec![0u16; 512];
    // SAFETY: `wide` is NUL-terminated; the output buffer is ours.
    match unsafe { SHLoadIndirectString(PCWSTR(wide.as_ptr()), &mut out, None) } {
        Ok(()) => {
            let end = out.iter().position(|&c| c == 0).unwrap_or(out.len());
            String::from_utf16_lossy(&out[..end])
        }
        Err(_) => String::new(),
    }
}
