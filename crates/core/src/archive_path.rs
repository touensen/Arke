// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A place inside an archive file, as a path.
//!
//! Like a server's URL ([`crate::remote`]), it travels through Arke as an ordinary `PathBuf`, so
//! history, tabs, favorites and the directory service carry it unchanged:
//! `archive://C:/docs/pack.zip!/photos/a.jpg` is `photos\a.jpg` in `C:\docs\pack.zip`. People see
//! and type it as any other path, `C:\docs\pack.zip\photos\a.jpg` ([`ArchivePath::shown`]); that
//! spelling isn't used inside Arke, where it would take a look at the disk to tell it from a
//! folder's, and code that doesn't ask would hand it to the system as a path on the disk.
//!
//! # The canonical form
//!
//! - `archive://`, the archive file's path with `/` between the names, `!`, and the place in it.
//!   The archive itself, as a folder, ends with the `!`. A share is `archive:////nas/docs/a.zip!`,
//!   a Linux path `archive:///home/me/a.zip!`.
//! - `!` is also a letter names may end with. In front of the mark, a name's own `!`s at its end
//!   are written twice, so the mark is the first name that ends in an odd number of them:
//!   `C:\new!\pack.zip!` is `archive://C:/new!!/pack.zip!!!`. Nothing else is escaped, and what is
//!   in the archive is written as it is, so `Path::join`, `Path::parent` and `Path::file_name`
//!   work below the root. At the root they don't (`pack.zip!` isn't the archive's name, and the
//!   "parent" is no place at all): [`crate::path`]'s functions do.
//! - An archive in an archive has one `archive://` more for each level:
//!   `archive://archive://C:/outer.zip!/in/b.7z!/c.txt`. So it is told from a folder that is only
//!   called `b.7z!`.
//!
//! Only an archive on this PC's file system (shares included) has such a path, not one on a server
//! or a phone: only SFTP could read its list of contents without the rest, a phone and WebDAV
//! would have to send the whole archive before its first folder shows, and none of them says when
//! it changes. It is opened as any other file there, or copied here first. A name that isn't
//! Unicode (a lone surrogate, other bytes on Linux) has none either.
//!
//! Text work only, but for [`ArchivePath::find`].

use std::fmt;
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};

/// What every such path starts with.
const SCHEME: &str = "archive://";

/// Whether `path` is written as a place inside an archive, also one that can't be read
/// ([`ArchivePath::from_path`] is `None` then). Looks at its first bytes only.
pub fn in_archive(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.len() >= SCHEME.len()
        && bytes[..SCHEME.len() - 2].eq_ignore_ascii_case(b"archive:")
        && matches!(&bytes[SCHEME.len() - 2..SCHEME.len()], b"//" | br"\\")
}

/// The path on the disk that holds `path`: the archive file for a place inside one (the outermost
/// of archives in archives), `path` itself otherwise.
pub fn holding_file(path: &Path) -> PathBuf {
    ArchivePath::from_path(path).map_or_else(|| path.to_path_buf(), |place| place.file)
}

/// `archive://rest` -> `rest`. Also takes `archive:\\rest`, which Windows' path functions may make
/// of it.
fn after_scheme(text: &str) -> Option<&str> {
    in_archive(Path::new(text)).then(|| &text[SCHEME.len()..])
}

/// Whether `path` is an archive opened as a folder, rather than a folder in one or any other.
pub fn is_archive_root(path: &Path) -> bool {
    ArchivePath::from_path(path).is_some_and(|place| place.is_root())
}

/// Splits `text` behind the first name that ends in an odd number of `!`s, the archive's: its
/// path, with the doubled `!`s single again and `/` between the names, and what follows the mark.
fn split_archive(text: &str) -> Option<(String, &str)> {
    let mut file = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let end = rest.find(is_separator).unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        let bare = name.trim_end_matches('!');
        let marks = name.len() - bare.len();
        file.push_str(bare);
        file.extend(std::iter::repeat_n('!', marks / 2));
        if marks % 2 == 1 {
            // A mark behind no name at all.
            return (name.len() > 1).then_some((file, after));
        }
        // Separators are one byte.
        rest = after.get(1..)?;
        file.push('/');
    }
}

/// Adds `names` (`/` between them) to `out`, with the `!`s at each name's end written twice.
fn push_escaped(out: &mut String, names: &str) {
    for (ix, name) in names.split('/').enumerate() {
        if ix > 0 {
            out.push('/');
        }
        out.push_str(name);
        let marks = name.len() - name.trim_end_matches('!').len();
        out.extend(std::iter::repeat_n('!', marks));
    }
}

/// A place in an archive as `a/b`: no empty names and no `.`, `..` taken back as far as the root.
fn normalize_inner(raw: &str) -> String {
    let mut names: Vec<&str> = Vec::new();
    for name in raw.split(is_separator) {
        match name {
            "" | "." => {}
            ".." => {
                names.pop();
            }
            name => names.push(name),
        }
    }
    names.join("/")
}

/// `path` as the archive file of a place: absolute, in its usual spelling. `None` for one that
/// can't be (see the module docs).
fn archive_file(path: &Path) -> Option<PathBuf> {
    let file = crate::path::normalize(&crate::path::unverbatim(path));
    let usable = file.is_absolute() && file.file_name().is_some() && file.to_str().is_some();
    usable.then_some(file)
}

/// Whether a file called `name` is an archive Arke can read, by its name.
fn looks_like_archive(name: &str) -> bool {
    crate::archive::archive_kind(name).is_some()
}

/// A place inside an archive file (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArchivePath {
    /// The archive file on the disk.
    file: PathBuf,
    /// The place in it, `/` between the names, empty for the archive itself. Never no entry; with
    /// more than one, each but the last is an archive in the one before it, and never empty.
    levels: Vec<String>,
}

impl ArchivePath {
    /// The place `inner` (`photos/a.jpg`, empty for the archive itself) in `archive`: a file on the
    /// disk, or a path like this one to an archive in another. `None` when the archive can't have
    /// such places: it is on a server, isn't an absolute path, or its name isn't Unicode.
    pub fn new(archive: &Path, inner: &str) -> Option<Self> {
        let root = if in_archive(archive) {
            Self::from_path(archive)?.enter()?
        } else {
            Self {
                file: archive_file(archive)?,
                levels: vec![String::new()],
            }
        };
        Some(root.join(inner))
    }

    /// Reads a path that holds one, canonical or joined with the system's separator. `None` for
    /// any other path, and for one that only starts like it ([`in_archive`]).
    pub fn from_path(path: &Path) -> Option<Self> {
        if !in_archive(path) {
            return None;
        }
        let mut rest = after_scheme(path.to_str()?)?;
        let mut depth = 1;
        while let Some(inside) = after_scheme(rest) {
            rest = inside;
            depth += 1;
        }
        let (file, mut rest) = split_archive(rest)?;
        let file = if cfg!(windows) {
            file.replace('/', r"\")
        } else {
            file
        };
        let file = archive_file(Path::new(&file))?;
        let mut levels = Vec::with_capacity(depth);
        for _ in 1..depth {
            let (archive, after) = split_archive(rest)?;
            levels.push(normalize_inner(&archive));
            rest = after;
        }
        if levels.iter().any(String::is_empty) {
            return None;
        }
        levels.push(normalize_inner(rest));
        Some(Self { file, levels })
    }

    /// The archive file on the disk: the outermost one, for an archive in an archive.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The archive this place is in: the file on the disk, or the path of the archive in another.
    pub fn archive(&self) -> PathBuf {
        match self.levels.split_last() {
            Some((_, outer)) if !outer.is_empty() => Self {
                file: self.file.clone(),
                levels: outer.to_vec(),
            }
            .to_path(),
            _ => self.file.clone(),
        }
    }

    /// The place in [`Self::archive`], `/` between the names; empty for the archive itself.
    pub fn inner(&self) -> &str {
        self.levels.last().map_or("", String::as_str)
    }

    /// The archive itself, as a folder.
    pub fn is_root(&self) -> bool {
        self.inner().is_empty()
    }

    /// Whether the archive is in an archive itself.
    pub fn is_nested(&self) -> bool {
        self.levels.len() > 1
    }

    /// The name of the file or folder; for the root, the archive's.
    pub fn name(&self) -> String {
        let names = self.levels.iter().rev().find(|names| !names.is_empty());
        names
            .and_then(|names| names.rsplit('/').next())
            .map_or_else(
                || {
                    self.file
                        .file_name()
                        .map_or_default(|name| name.to_string_lossy().into_owned())
                },
                str::to_owned,
            )
    }

    /// The same archive with another place in it.
    fn at(&self, inner: String) -> Self {
        let mut levels = self.levels.clone();
        if let Some(last) = levels.last_mut() {
            *last = inner;
        }
        Self {
            file: self.file.clone(),
            levels,
        }
    }

    /// The folder in the same archive this place is in; `None` at the root.
    pub fn parent_inside(&self) -> Option<Self> {
        let inner = self.inner();
        (!inner.is_empty()).then(|| {
            let up = inner.rsplit_once('/').map_or("", |(up, _)| up);
            self.at(up.to_owned())
        })
    }

    /// What this place is in: a folder of the archive, and for the root the archive file itself.
    /// Not where Up goes from the root, as that file is this root: see [`Self::folder_above`].
    pub fn parent(&self) -> PathBuf {
        self.parent_inside()
            .map_or_else(|| self.archive(), |up| up.to_path())
    }

    /// The folder that lists this place, where Up goes: in the archive, and from its root the
    /// folder the archive file is in.
    pub fn folder_above(&self) -> Option<PathBuf> {
        match self.parent_inside() {
            Some(up) => Some(up.to_path()),
            None => crate::path::parent(&self.archive()),
        }
    }

    /// Item `rel` of this folder (or a path below it, `..` not going above the root).
    #[must_use]
    pub fn join(&self, rel: &str) -> Self {
        self.at(normalize_inner(&format!("{}/{rel}", self.inner())))
    }

    /// This item, an archive in the archive, as a folder; `None` for the root, which is one.
    pub fn enter(&self) -> Option<Self> {
        (!self.is_root()).then(|| {
            let mut levels = self.levels.clone();
            levels.push(String::new());
            Self {
                file: self.file.clone(),
                levels,
            }
        })
    }

    /// The same place in the archive file `file`: it was renamed or moved. `None` as for
    /// [`Self::new`].
    pub fn with_file(&self, file: &Path) -> Option<Self> {
        Some(Self {
            file: archive_file(file)?,
            levels: self.levels.clone(),
        })
    }

    /// The canonical path form.
    pub fn to_path(&self) -> PathBuf {
        PathBuf::from(self.to_string())
    }

    /// The path people see and type: `C:\docs\pack.zip\photos\a.jpg`.
    pub fn shown(&self) -> PathBuf {
        let mut text = self.file.clone().into_os_string();
        let names = self.levels.iter().flat_map(|names| names.split('/'));
        for name in names.filter(|name| !name.is_empty()) {
            // Not `PathBuf::push`: a name that reads as a drive would take the place of it all.
            text.push(MAIN_SEPARATOR_STR);
            text.push(name);
        }
        PathBuf::from(text)
    }

    /// Where `typed` leads from here, a name or a path in the way they are shown: `photos`, `..`
    /// (out of the archive too), `C:\docs\pack.zip\other`, `D:\`. A path to this archive or one
    /// around it stays in it; any other comes back as it was typed. `None` for no text.
    pub fn resolve(&self, typed: &str) -> Option<PathBuf> {
        let there = crate::path::resolve_input(&self.shown(), typed)?;
        if crate::site::off_disk(&there) {
            return Some(there);
        }
        // The innermost archive first.
        let inside = (1..=self.levels.len()).rev().find_map(|depth| {
            let root = Self {
                file: self.file.clone(),
                levels: self.levels[..depth].to_vec(),
            }
            .at(String::new());
            let shown = root.shown();
            crate::path::is_within(&there, &shown).then(|| {
                let names: Vec<_> = there
                    .components()
                    .skip(shown.components().count())
                    .map(|name| name.as_os_str().to_string_lossy())
                    .collect();
                root.join(&names.join("/"))
            })
        });
        Some(inside.map_or(there, |place| place.to_path()))
    }

    /// The place the shown path `shown` names, when one of the names in it is an archive file:
    /// `C:\docs\pack.zip\photos`, or `C:\docs\pack.zip` itself. `None` when none is (a folder may
    /// be called `pack.zip` too). Whether there is such a place in the archive isn't asked, except
    /// to tell an archive in it from a folder. Reads the disk through `fs`, which has to list
    /// places in archives as well: background threads only.
    pub fn find(fs: &dyn crate::Fs, shown: &Path) -> Option<Self> {
        let is_file = |path: &Path| fs.stat(path).is_ok_and(|entry| !entry.is_dir_like());
        let named_so = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(looks_like_archive)
        };
        // Without a separator at its end: Windows finds no file by `pack.zip\`.
        let shown: PathBuf = shown.components().collect();
        // The outermost first: what is in an archive isn't on the disk.
        let on_disk: Vec<&Path> = shown.ancestors().filter(|path| named_so(path)).collect();
        let file = on_disk.into_iter().rev().find(|path| is_file(path))?;
        let mut place = Self::new(file, "")?;
        for name in shown.components().skip(file.components().count()) {
            let name = name.as_os_str().to_str()?;
            place = place.join(name);
            if looks_like_archive(name)
                && is_file(&place.to_path())
                && let Some(inside) = place.enter()
            {
                place = inside;
            }
        }
        Some(place)
    }

    /// Path bar segments: the archive file's, then each folder in it. The archive's own opens it.
    pub fn breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        let mut out = crate::path::breadcrumbs(&self.file);
        for (ix, names) in self.levels.iter().enumerate() {
            let mut at = Self {
                file: self.file.clone(),
                levels: self.levels[..=ix].to_vec(),
            }
            .at(String::new());
            if let Some(archive) = out.last_mut() {
                archive.1 = at.to_path();
            }
            for name in names.split('/').filter(|name| !name.is_empty()) {
                at = at.join(name);
                out.push((name.to_owned(), at.to_path()));
            }
        }
        out
    }

    /// [`crate::path::key`] of this place: the archive file compared as the disk does, what is in
    /// it as written, since an archive can hold both `a.txt` and `A.TXT`.
    pub(crate) fn key(&self) -> String {
        Self {
            file: PathBuf::from(crate::path::key(&self.file)),
            levels: self.levels.clone(),
        }
        .to_string()
    }
}

impl fmt::Display for ArchivePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = SCHEME.repeat(self.levels.len());
        let file = self.file.to_string_lossy();
        if cfg!(windows) {
            push_escaped(&mut out, &file.replace('\\', "/"));
        } else {
            push_escaped(&mut out, &file);
        }
        out.push('!');
        let last = self.levels.len().saturating_sub(1);
        for (ix, names) in self.levels.iter().enumerate() {
            if names.is_empty() {
                continue;
            }
            out.push('/');
            if ix < last {
                push_escaped(&mut out, names);
                out.push('!');
            } else {
                out.push_str(names);
            }
        }
        f.write_str(&out)
    }
}

#[cfg(test)]
mod tests;
