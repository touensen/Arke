// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "New" from the registry (#735): [`crate::shell_new::scan`] over `HKEY_CLASSES_ROOT`, and what
//! a new file of a type is given once Arke has made it. The registry is only read. Background
//! thread.

use std::io::Write as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;

use crate::shell_new::{ClassesSource, NewFill, NewTypes, PackagedType, RegData};

/// The real `HKEY_CLASSES_ROOT`.
struct Classes;

impl ClassesSource for Classes {
    fn subkeys(&self, key: &str) -> Vec<String> {
        crate::windows::reg_subkeys(HKEY_CLASSES_ROOT, key)
    }

    fn value(&self, key: &str, name: &str) -> Option<RegData> {
        const REG_SZ: u32 = 1;
        const REG_EXPAND_SZ: u32 = 2;
        let (kind, data) = crate::windows::read_reg_raw(HKEY_CLASSES_ROOT, key, name)?;
        Some(if kind == REG_SZ || kind == REG_EXPAND_SZ {
            let units: Vec<u16> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            RegData::Text(String::from_utf16_lossy(&units[..end]))
        } else {
            RegData::Bytes(data)
        })
    }

    fn type_name(&self, ext: &str) -> Option<String> {
        crate::windows::dragimage::registered_type_name(ext)
    }

    fn indirect(&self, text: &str) -> String {
        crate::windows::text::resolve_indirect(text)
    }

    fn template(&self, file: &str) -> Option<PathBuf> {
        let file = expand(file);
        let given = Path::new(&file);
        if given.is_absolute() {
            return given.is_file().then(|| given.to_path_buf());
        }
        // The user's templates, everyone's, then Windows' own folder, as File Explorer looks.
        [
            r"%APPDATA%\Microsoft\Windows\Templates",
            r"%ProgramData%\Microsoft\Windows\Templates",
            r"%SystemRoot%\ShellNew",
        ]
        .into_iter()
        .map(|dir| PathBuf::from(expand(dir)).join(given))
        .find(|path| path.is_file())
    }

    fn packaged(&self) -> Vec<PackagedType> {
        crate::windows::packaged::new_types()
            .into_iter()
            .filter_map(|(package, root, kind)| {
                let template = root.join(&kind.template);
                template.is_file().then(|| PackagedType {
                    label: kind
                        .name
                        .map(|name| {
                            let name = crate::windows::packaged::resource_name(&package, &name);
                            crate::windows::text::resolve_indirect(&name)
                        })
                        .filter(|name| !name.trim().is_empty()),
                    ext: kind.ext,
                    template,
                })
            })
            .collect()
    }
}

/// Every file type registered for "New", and the shortcut. Reads every extension's key: a
/// background thread, and kept by the caller.
pub fn types() -> NewTypes {
    crate::shell_new::scan(&Classes)
}

/// Gives the file Arke just made at `path` what its type starts with: the template's or the
/// registry's bytes, or the type's command run on it. The file is only written if it is still
/// there (renamed meanwhile, it is left alone). Background thread.
pub fn fill(path: &Path, fill: &NewFill) -> std::io::Result<()> {
    let bytes = match fill {
        NewFill::Empty => return Ok(()),
        NewFill::Command(command) => return run(command, path),
        NewFill::Data(bytes) => bytes.clone(),
        NewFill::Template(template) => std::fs::read(template)?,
    };
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    out.write_all(&bytes)
}

/// Runs a `ShellNew` command line for the new file `path` (`%1`), its environment variables
/// expanded first (so `%LOCALAPPDATA%` is never taken for `%L`): the program, then the rest of
/// the line as it is.
fn run(command: &str, path: &Path) -> std::io::Result<()> {
    let line = crate::shell_new::command_for(&expand(command), path);
    let line = line.trim();
    let (program, rest) = if let Some(quoted) = line.strip_prefix('"') {
        quoted.split_once('"').unwrap_or((quoted, ""))
    } else {
        line.split_once(' ').unwrap_or((line, ""))
    };
    if program.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no program",
        ));
    }
    let mut child = std::process::Command::new(program.trim());
    if !rest.trim().is_empty() {
        child.raw_arg(rest.trim());
    }
    if let Some(dir) = path.parent() {
        child.current_dir(dir);
    }
    child.spawn().map(drop)
}

/// `text` with its `%VARIABLES%` expanded.
pub(crate) fn expand(text: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::core::PCWSTR;
    if !text.contains('%') {
        return text.to_owned();
    }
    let src = arke_core::wide(text);
    let mut buf = vec![0u16; 2048];
    // SAFETY: src is NUL-terminated; buf is writable for its length.
    let len = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return text.to_owned();
    }
    String::from_utf16_lossy(&buf[..len.saturating_sub(1)])
}
