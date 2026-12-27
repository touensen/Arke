// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! 7z, decoded in-process by sevenz-rust2.
//!
//! Chosen over Windows' tar.exe because 7z stores names as UTF-16 and this keeps them exact (tar.exe
//! converts names to the ANSI code page and skips or crashes on the rest), progress is per byte,
//! cancelling needs no child process, and it also works on Windows 10, whose tar.exe has no LZMA.
//!
//! The files of a 7z are in blocks. Each block is decoded on its own, but a file in it only after
//! every one before it ("solid"). So a block is gone through once at most, whatever is wanted of
//! it, no further than the last file that is, and not at all when none is.

use super::contents::{Each, Found, FoundKind};
use super::{
    ArchiveError, ArchiveListing, ExtractOptions, ExtractProgress, ExtractSummary, Place, Places,
    Written, cancelled, dates, shortlist,
};
use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, Password};
use std::io::{BufReader, Read, Seek};
use std::time::SystemTime;

/// Windows attribute bit for reparse points (symlinks and junctions archived by 7-Zip).
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// 7-Zip's marker that the high 16 attribute bits hold a Unix mode (archives made on Unix).
const FILE_ATTRIBUTE_UNIX_EXTENSION: u32 = 0x8000;
const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;

#[cfg(test)]
thread_local! {
    /// How many times a block was decoded to take something out of it, for the tests that count.
    pub(super) static BLOCKS_DECODED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Links are stored as small files holding the target; extracting them as files would be wrong
/// and as links unsafe, so they are skipped like zip and tar links.
const fn is_link(entry: &ArchiveEntry) -> bool {
    if !entry.has_windows_attributes {
        return false;
    }
    let attrs = entry.windows_attributes;
    attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (attrs & FILE_ATTRIBUTE_UNIX_EXTENSION != 0 && (attrs >> 16) & S_IFMT == S_IFLNK)
}

/// Maps a sevenz-rust2 error; `corrupt` picks the fallback for errors after the header was read.
/// `password`: one was given, so a bad-password guess is a wrong password, not a missing one.
fn map_error(source: sevenz_rust2::Error, corrupt: bool, password: bool) -> ArchiveError {
    use sevenz_rust2::Error as E;
    match source {
        E::MaybeBadPassword(_) if password => ArchiveError::WrongPassword,
        E::PasswordRequired | E::MaybeBadPassword(_) => ArchiveError::Encrypted,
        E::UnsupportedCompressionMethod(method) => ArchiveError::UnsupportedMethod { method },
        source if corrupt => ArchiveError::CorruptSevenZip { source },
        source => ArchiveError::NotSevenZip { source },
    }
}

/// Lists a 7z from its header alone (no data is decoded, so this is fast even for solid archives).
pub(super) fn list(
    reader: impl Read + Seek,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    shortlist(max, true, decode_legacy, |each| scan(reader, None, each))
}

/// Goes through the entries in the header.
pub(super) fn scan(
    mut reader: impl Read + Seek,
    password: Option<&str>,
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let given = password.is_some();
    let password = password.map_or_else(Password::empty, Password::from);
    let archive = Archive::read(&mut reader, &password).map_err(|e| map_error(e, false, given))?;
    // Only a file that is alone in its block has a packed size of its own.
    let mut sharing = vec![0u32; archive.blocks.len()];
    for (index, entry) in archive.files.iter().enumerate() {
        if entry.has_stream
            && let Some(count) = block_of(&archive, index).and_then(|block| sharing.get_mut(block))
        {
            *count += 1;
        }
    }
    for (index, entry) in archive.files.iter().enumerate() {
        // Anti-items are deletion markers for update archives, not content.
        if entry.is_anti_item {
            continue;
        }
        let block = block_of(&archive, index);
        let alone = block.is_some_and(|block| sharing.get(block) == Some(&1));
        let found = Found {
            index,
            name: entry.name.as_bytes(),
            kind: if is_link(entry) {
                FoundKind::Link
            } else if entry.is_directory {
                FoundKind::Folder
            } else {
                FoundKind::File
            },
            size: if entry.is_directory { 0 } else { entry.size },
            packed: (alone || !entry.has_stream).then_some(entry.compressed_size),
            modified: modified(entry),
            encrypted: archive.is_file_encrypted(index),
            crc32: entry.has_crc.then_some(entry.crc as u32),
            method: None,
        };
        if each(found).is_break() {
            break;
        }
    }
    Ok(())
}

/// The block the content of entry `index` is in; `None` when it has none.
fn block_of(archive: &Archive, index: usize) -> Option<usize> {
    let blocks = &archive.stream_map.file_block_index;
    blocks.get(index).copied().flatten()
}

fn modified(entry: &ArchiveEntry) -> Option<SystemTime> {
    entry
        .has_last_modified_date
        .then(|| dates::from_filetime(entry.last_modified_date.into()))
        .flatten()
}

/// Takes entries out of a 7z with the shared rules (safe paths, never overwrite, links skipped).
pub(super) fn extract(
    source: impl Read + Seek,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let given = opts.password.is_some();
    let password = opts.password.map_or_else(Password::empty, Password::from);
    let mut taking = Taking {
        places,
        opts,
        summary: ExtractSummary::default(),
        progress: ExtractProgress::default(),
        failure: None,
    };
    let mut file = BufReader::new(source);
    let header = Archive::read(&mut file, &password).map_err(|e| map_error(e, false, given));
    // Once the job is cancelled, reading fails.
    if cancelled(opts) {
        return Ok(taking.finish());
    }
    let header = header?;
    let plan = Plan::new(&header, places);
    // Ask for the password, or check it, before writing anything rather than halfway through.
    if let Some(block) = plan.encrypted {
        if !given {
            return Err(ArchiveError::Encrypted);
        }
        let checked = check_password(&mut file, &header, block, &password);
        if cancelled(opts) {
            return Ok(taking.finish());
        }
        checked?;
    }
    let encrypted = plan.encrypted.is_some();
    taking.progress.total = plan.size;
    (opts.progress)(taking.progress);

    for (block, last) in plan.last.iter().enumerate() {
        let Some(last) = *last else {
            continue;
        };
        #[cfg(test)]
        BLOCKS_DECODED.set(BLOCKS_DECODED.get() + 1);
        let mut index = header.stream_map.block_first_file_index[block];
        let decoder = BlockDecoder::new(threads(), block, &header, &password, &mut file);
        let result = decoder.for_each_entries(&mut |entry, data| {
            // One without content may sit between two files; it has its turn below.
            let more = !entry.has_stream || taking.entry(index, entry, data);
            // Going on past the last file checks that the block ends there. Past the last one that
            // is wanted there is nothing to go on for.
            let more = more && (places.wanted.is_none() || index < last);
            index += 1;
            Ok(more)
        });
        if let Some(e) = taking.failure.take() {
            // Data that doesn't decode in an encrypted archive is most likely a wrong password
            // (7-Zip asks the same: "Data error in encrypted file. Wrong password?").
            return Err(match e {
                ArchiveError::Read { .. } if encrypted => ArchiveError::WrongPassword,
                e => e,
            });
        }
        if cancelled(opts) {
            return Ok(taking.finish());
        }
        result.map_err(|e| match map_error(e, true, given) {
            ArchiveError::CorruptSevenZip { .. } if encrypted => ArchiveError::WrongPassword,
            e => e,
        })?;
    }
    for index in plan.without_content {
        let more = taking.entry(index, &header.files[index], &mut std::io::empty());
        if let Some(e) = taking.failure.take() {
            return Err(e);
        }
        if !more {
            break;
        }
    }
    places.set_folder_dates();
    Ok(taking.finish())
}

/// As many as the decoder can use at most; only LZMA2 made with several threads uses more than one.
fn threads() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(256) as u32)
}

/// What there is to decode.
struct Plan {
    /// For each block the last file in it to take out; `None` when there is none.
    last: Vec<Option<usize>>,
    /// Folders and empty files to take out.
    without_content: Vec<usize>,
    /// The first block with something to take out that needs the password.
    encrypted: Option<usize>,
    /// How much content has to be decoded.
    size: u64,
}

impl Plan {
    fn new(header: &Archive, places: &Places<'_>) -> Self {
        let mut plan = Self {
            last: vec![None; header.blocks.len()],
            without_content: Vec::new(),
            encrypted: None,
            size: 0,
        };
        for (index, entry) in header.files.iter().enumerate() {
            if places.wanted.is_some_and(|w| w.place(index).is_none()) {
                continue;
            }
            let Some(block) = block_of(header, index).filter(|_| entry.has_stream) else {
                plan.without_content.push(index);
                continue;
            };
            plan.last[block] = Some(index);
            if plan.encrypted.is_none() && header.is_file_encrypted(index) {
                plan.encrypted = Some(block);
            }
        }
        for (index, entry) in header.files.iter().enumerate() {
            let last = block_of(header, index).and_then(|block| plan.last[block]);
            if last.is_some_and(|last| index <= last) && !entry.is_anti_item {
                plan.size = plan.size.saturating_add(entry.size);
            }
        }
        plan
    }
}

/// What [`extract`] has done so far.
struct Taking<'a> {
    places: &'a Places<'a>,
    opts: &'a ExtractOptions<'a>,
    summary: ExtractSummary,
    progress: ExtractProgress,
    /// The decoder's callback has to return the crate's errors; ours is kept here and wins.
    failure: Option<ArchiveError>,
}

impl Taking<'_> {
    fn finish(self) -> ExtractSummary {
        ExtractSummary {
            cancelled: cancelled(self.opts),
            ..self.summary
        }
    }

    /// Deals with entry `index`, whose content is `data`, and says whether to go on.
    fn entry(&mut self, index: usize, entry: &ArchiveEntry, data: &mut dyn Read) -> bool {
        if cancelled(self.opts) {
            return false;
        }
        self.failure = self.take(index, entry, data).err();
        self.failure.is_none() && !cancelled(self.opts)
    }

    fn take(
        &mut self,
        index: usize,
        entry: &ArchiveEntry,
        data: &mut dyn Read,
    ) -> Result<(), ArchiveError> {
        if entry.is_anti_item {
            return Ok(());
        }
        let (places, opts) = (self.places, self.opts);
        let rel = match places.place(index, entry.name.as_bytes(), opts.decode_legacy) {
            Place::At(rel) if !is_link(entry) => rel,
            Place::Skip => {
                self.pass_over(entry);
                return Ok(());
            }
            Place::At(_) | Place::Unsafe => {
                self.summary.skipped_unsafe += 1;
                self.pass_over(entry);
                return Ok(());
            }
        };
        let modified = modified(entry);
        let dest = places.dest;
        if entry.is_directory {
            dest.make_folder(&rel)?;
            places.date_folder(rel, modified);
            self.summary.dirs += 1;
            return Ok(());
        }
        let progress = &mut self.progress;
        let mut on_bytes = |n: u64| {
            progress.done = progress.done.saturating_add(n);
            (opts.progress)(*progress);
        };
        let written = dest.write(&rel, data, None, modified, &mut on_bytes, opts)?;
        written.count(&mut self.summary);
        self.progress.files = self.summary.files;
        if written == Written::Exists {
            self.pass_over(entry);
        }
        Ok(())
    }

    /// Data nobody reads is still decoded (solid blocks need it), so it counts as progress.
    fn pass_over(&mut self, entry: &ArchiveEntry) {
        self.progress.done = self.progress.done.saturating_add(entry.size);
        (self.opts.progress)(self.progress);
    }
}

/// How much of the first encrypted file is decoded to check a password: a wrong key turns the
/// data into noise the decoder rejects within the first bytes, and a file this small is decoded
/// whole, up to its CRC.
const PASSWORD_PROBE: u64 = 1 << 20;

/// Decodes the start of the first file in the encrypted `block` with `password`, writing nothing: a
/// wrong password fails here, before any file is extracted.
fn check_password(
    reader: &mut (impl Read + Seek),
    header: &Archive,
    block: usize,
    password: &Password,
) -> Result<(), ArchiveError> {
    let mut bad = false;
    let decoder = BlockDecoder::new(threads(), block, header, password, reader);
    let result = decoder.for_each_entries(&mut |entry, data| {
        if entry.size == 0 {
            return Ok(true);
        }
        bad = std::io::copy(&mut data.take(PASSWORD_PROBE), &mut std::io::sink()).is_err();
        Ok(false)
    });
    if bad || result.is_err() {
        return Err(ArchiveError::WrongPassword);
    }
    Ok(())
}
