// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The version a program or library carries (its version resource): number, description and
//! maker, as File Explorer's tooltip and Properties show them (#865, #848). The file is mapped as
//! data; nothing in it runs.

use std::path::Path;

use arke_core::wide;
use windows::Win32::Storage::FileSystem::{
    FILE_VER_GET_LOCALISED, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW,
};
use windows::core::PCWSTR;

use crate::types::ProgramVersion;

/// What the file at `path` says of itself, its texts in the language Windows is in where it has
/// them; `None` without a version. Background thread.
pub fn read(path: &Path) -> Option<ProgramVersion> {
    let block = Block::of(path)?;
    let languages = block.languages();
    let found = ProgramVersion {
        version: block.number().unwrap_or_default(),
        description: block.first_text(&languages, "FileDescription"),
        company: block.first_text(&languages, "CompanyName"),
    };
    (found != ProgramVersion::default()).then_some(found)
}

/// The program the file at `path` belongs to, "Google Drive"; `None` when it doesn't say.
/// Background thread.
pub fn product(path: &Path) -> Option<String> {
    let block = Block::of(path)?;
    let name = block.first_text(&block.languages(), "ProductName");
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The version resource of the file at `path`, as Windows hands it over.
fn load(path: &Path) -> Option<Vec<u32>> {
    let file = wide(path.as_os_str());
    let mut unused = 0u32;
    // SAFETY: `file` is NUL-terminated and outlives the call, `unused` is a valid place to write.
    let len = unsafe {
        GetFileVersionInfoSizeExW(
            FILE_VER_GET_LOCALISED,
            PCWSTR(file.as_ptr()),
            &raw mut unused,
        )
    };
    if len == 0 {
        return None;
    }
    // Of `u32`s: the block holds structures aligned to them.
    let mut block = vec![0u32; (len as usize).div_ceil(size_of::<u32>())];
    // SAFETY: `file` is NUL-terminated and `block` holds at least `len` bytes.
    unsafe {
        GetFileVersionInfoExW(
            FILE_VER_GET_LOCALISED,
            PCWSTR(file.as_ptr()),
            None,
            len,
            block.as_mut_ptr().cast(),
        )
    }
    .ok()?;
    Some(block)
}

/// A version resource as Windows hands it over.
struct Block(Vec<u32>);

/// What the length Windows gives for a value counts.
#[derive(Clone, Copy)]
enum Counts {
    Bytes,
    Characters,
}

impl Block {
    /// The version resource of the file at `path`.
    fn of(path: &Path) -> Option<Self> {
        load(path).map(Self)
    }

    /// The text `name` in the first of `languages` that has it; empty for none.
    fn first_text(&self, languages: &[(u16, u16)], name: &str) -> String {
        languages
            .iter()
            .find_map(|language| self.text(*language, name))
            .unwrap_or_default()
    }

    /// The value at `key` as 16-bit words, or `None` for nothing there.
    fn at(&self, key: &str, counts: Counts) -> Option<Vec<u16>> {
        let key = wide(key);
        let mut value = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: the block is a whole version resource, `key` is NUL-terminated and both outputs
        // are valid places to write. What is written points into the block.
        let found = unsafe {
            VerQueryValueW(
                self.0.as_ptr().cast(),
                PCWSTR(key.as_ptr()),
                &raw mut value,
                &raw mut len,
            )
        };
        if !found.as_bool() || value.is_null() {
            return None;
        }
        // Where in the block that is, so it is read from there, inside its bounds.
        let words = |bytes: usize| bytes / size_of::<u16>();
        let start = words((value as usize).checked_sub(self.0.as_ptr() as usize)?);
        let len = match counts {
            Counts::Bytes => words(len as usize),
            Counts::Characters => len as usize,
        };
        let value: Vec<u16> = self
            .0
            .iter()
            .flat_map(|two| [(two & 0xffff) as u16, (two >> 16) as u16])
            .skip(start)
            .take(len)
            .collect();
        (!value.is_empty()).then_some(value)
    }

    /// The file's version number, "10.0.26100.1", from the fixed part every version resource
    /// starts with (`VS_FIXEDFILEINFO`): two double words after its signature and its own version,
    /// each with the higher number in its upper half.
    fn number(&self) -> Option<String> {
        let fixed = self.at("\\", Counts::Bytes)?;
        let parts = [5, 4, 7, 6].map(|ix| fixed.get(ix).copied().unwrap_or_default());
        (parts != [0; 4]).then(|| parts.map(|part| part.to_string()).join("."))
    }

    /// The languages it has texts in, as (language, code page), then the ones programs without a
    /// list of them use.
    fn languages(&self) -> Vec<(u16, u16)> {
        const USUAL: [(u16, u16); 3] = [(0x0409, 0x04b0), (0x0409, 0x04e4), (0x0000, 0x04b0)];
        self.at("\\VarFileInfo\\Translation", Counts::Bytes)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[language, page]| (language, page))
            .chain(USUAL)
            .collect()
    }

    /// The text `name` in one language; `None` for none or a blank one.
    fn text(&self, (language, page): (u16, u16), name: &str) -> Option<String> {
        let key = format!("\\StringFileInfo\\{language:04x}{page:04x}\\{name}");
        let text = String::from_utf16_lossy(&self.at(&key, Counts::Characters)?);
        let text = text.split('\0').next().unwrap_or_default().trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_says_its_version_and_maker() {
        let windir = std::env::var_os("windir").unwrap();
        let notepad = read(&Path::new(&windir).join(r"System32\notepad.exe")).unwrap();
        // Not which: Windows gives a program that doesn't say it knows Windows 10, as this one
        // the tests are in, 6.2 in place of 10.0.
        assert_eq!(notepad.version.split('.').count(), 4, "{notepad:?}");
        assert!(notepad.company.contains("Microsoft"), "{notepad:?}");
        assert!(!notepad.description.is_empty());
        assert_eq!(read(&Path::new(&windir).join("win.ini")), None);
        assert_eq!(read(Path::new(r"C:\no\such\program.exe")), None);
    }
}
