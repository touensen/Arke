// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The password of a zip, as the bytes the tool that packed it made of the text.
//!
//! A zip doesn't say how those were made: some tools write UTF-8, others the code page of the
//! Windows they ran on, so a Chinese password that is right was refused (#2867). Plain ASCII is
//! the same in all of them.

use std::io::{self, Read, Seek};

use zip::ZipArchive;

use super::{ArchiveError, zip_error};

/// Read at most this much of an entry to try a password.
const PROBE: u64 = 64 << 20;

/// `password` as the tools write it, UTF-8 first; each form once.
pub(super) fn forms(password: &str) -> Vec<Vec<u8>> {
    let mut forms = vec![password.as_bytes().to_vec()];
    for form in in_system_pages(password).into_iter().flatten() {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// `password` in the code pages of this Windows.
#[cfg(windows)]
fn in_system_pages(password: &str) -> [Option<Vec<u8>>; 2] {
    use windows::Win32::Globalization::{CP_ACP, CP_OEMCP};
    [CP_ACP, CP_OEMCP].map(|page| in_page(password, page).filter(|_| !password.is_ascii()))
}

/// Other systems write UTF-8 only.
#[cfg(not(windows))]
const fn in_system_pages(_: &str) -> [Option<Vec<u8>>; 0] {
    []
}

/// `text` in code page `page`; `None` if a character has no place in it.
#[cfg(windows)]
fn in_page(text: &str, page: u32) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::WideCharToMultiByte;
    use windows::core::{BOOL, PCSTR};
    let wide: Vec<u16> = text.encode_utf16().collect();
    // At most four bytes for a unit, in any code page.
    let mut out = vec![0u8; wide.len() * 4];
    let mut lossy = BOOL(0);
    // SAFETY: a pure conversion between two slices passed with their lengths; the flag pointer is
    // valid for the call.
    let len = unsafe {
        WideCharToMultiByte(
            page,
            0,
            &wide,
            Some(&mut out),
            PCSTR::null(),
            Some(&raw mut lossy),
        )
    };
    out.truncate(usize::try_from(len).ok().filter(|&len| len > 0)?);
    (!lossy.as_bool()).then_some(out)
}

/// The form of `password` that opens `entries` (their number, and method for the error), each of
/// which has its own check value, read without decoding anything.
pub(super) fn find<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    entries: &[(usize, u16)],
    password: &str,
) -> Result<Vec<u8>, ArchiveError> {
    find_among(zip, entries, forms(password))
}

fn find_among<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    entries: &[(usize, u16)],
    mut forms: Vec<Vec<u8>>,
) -> Result<Vec<u8>, ArchiveError> {
    // Which form it is, the first entry tells: the others are only checked with that one.
    if let (Some(&(index, method)), 2..) = (entries.first(), forms.len()) {
        let mut refused = None;
        forms.retain(|form| match zip.by_index_decrypt(index, form) {
            Ok(_) => true,
            Err(error) => {
                refused.get_or_insert(error);
                false
            }
        });
        if let (true, Some(error)) = (forms.is_empty(), refused) {
            return Err(zip_error(error, true, method));
        }
        if forms.len() > 1 {
            let smallest = entries.iter().copied().min_by_key(|&(index, _)| {
                zip.by_index_raw(index)
                    .map_or(u64::MAX, |entry| entry.size())
            });
            let right = smallest.and_then(|entry| {
                forms
                    .iter()
                    .position(|form| try_whole(zip, entry, form).is_ok())
            });
            forms.swap(0, right.unwrap_or(0));
        }
    }
    let password = forms.into_iter().next().unwrap_or_default();
    for &(index, method) in entries {
        zip.by_index_decrypt(index, &password)
            .map_err(|source| zip_error(source, true, method))?;
    }
    Ok(password)
}

/// Whether `password` opens the entry, by reading it: one wrong password in 256 passes the check
/// at the start of an entry, but not its checksum. For a method that can't be decoded the check at
/// the start has to do.
pub(super) fn try_whole<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    (index, method): (usize, u16),
    password: &[u8],
) -> Result<(), ArchiveError> {
    let entry = zip
        .by_index_decrypt(index, password)
        .map_err(|source| zip_error(source, true, method))?;
    match io::copy(&mut entry.take(PROBE), &mut io::sink()) {
        Err(error) if error.kind() != io::ErrorKind::Unsupported => {
            Err(ArchiveError::WrongPassword)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use zip::unstable::write::FileOptionsExt as _;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// "密码" as a tool on a Simplified Chinese Windows writes it.
    const GBK: &[u8] = &[0xC3, 0xDC, 0xC2, 0xEB];
    const TEXT: &str = "密码";

    fn locked(password: &[u8], aes: bool) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["a.txt", "b.txt"] {
            let options = SimpleFileOptions::default();
            let options = if aes {
                options.with_aes_encryption_bytes(zip::AesMode::Aes256, password)
            } else {
                options.with_deprecated_encryption(password).unwrap()
            };
            zip.start_file(name, options).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn a_password_is_found_in_the_form_it_was_packed_with() {
        let forms = || vec![TEXT.as_bytes().to_vec(), GBK.to_vec()];
        let entries = [(0, 0), (1, 0)];
        for aes in [false, true] {
            for packed in forms() {
                let mut zip = ZipArchive::new(Cursor::new(locked(&packed, aes))).unwrap();
                let found = find_among(&mut zip, &entries, forms()).unwrap();
                assert_eq!(found, packed, "aes {aes}");
            }
            // Another password: which form passes the check of one entry is up to chance, but none
            // of them opens both by it.
            let mut zip = ZipArchive::new(Cursor::new(locked(b"another one", true))).unwrap();
            let error = find_among(&mut zip, &entries, forms()).unwrap_err();
            assert!(matches!(error, ArchiveError::WrongPassword), "{error:?}");
        }
    }

    #[test]
    fn plain_ascii_has_one_form() {
        assert_eq!(forms("secret"), [b"secret".to_vec()]);
        assert_eq!(forms(TEXT)[0], TEXT.as_bytes());
    }

    #[cfg(windows)]
    #[test]
    fn a_password_is_written_in_a_code_page() {
        assert_eq!(in_page(TEXT, 936).as_deref(), Some(GBK));
        assert_eq!(
            in_page("密碼", 950).as_deref(),
            Some(&[0xB1, 0x4B, 0xBD, 0x58][..])
        );
        assert_eq!(in_page(TEXT, 1252), None, "no place for it there");
    }
}
