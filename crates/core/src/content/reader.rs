// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The files of one content search, read in an order that keeps the big ones out of the way.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;

use super::{ContentMatcher, DocumentKind, kind_of_document};
use crate::fs::Fs;
use crate::office::Searched;

/// Text files larger than this are read after the rest. It only sets the order: every file is
/// read.
const BIG_TEXT: u64 = 20 * 1024 * 1024;
/// The same for PDF and Office documents.
const BIG_DOCUMENT: u64 = 50 * 1024 * 1024;

/// Reads the files of one content search. Big files and documents that take long are set aside
/// by [`Self::read`] and get their turn in [`Self::read_later`], once the caller has no others;
/// what a file is to the caller (`T`) comes back with its outcome. Shared by the threads of a
/// search.
pub struct ContentReader<T> {
    matcher: ContentMatcher,
    /// Set aside, the smallest last.
    later: Mutex<Vec<Later<T>>>,
    /// Held while a big PDF is read: it is in memory whole, so there is one at a time.
    in_memory: Mutex<()>,
    unread: AtomicU64,
}

struct Later<T> {
    size: u64,
    path: PathBuf,
    item: T,
}

/// What became of a file.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    /// It has the text, in this line.
    Match(T, String),
    /// It is done with: it doesn't have the text, or couldn't be read.
    Done,
    /// It is set aside.
    Later,
}

impl<T> ContentReader<T> {
    /// `None` for blank text.
    pub fn new(text: &str) -> Option<Self> {
        Some(Self {
            matcher: ContentMatcher::new(text)?,
            later: Mutex::new(Vec::new()),
            in_memory: Mutex::new(()),
            unread: AtomicU64::new(0),
        })
    }

    /// The underlying text matcher, for callers searching pre-extracted metadata bytes.
    pub fn matcher(&self) -> &ContentMatcher {
        &self.matcher
    }

    /// Files that couldn't be searched, or not to their end, and don't have the text in what was
    /// read.
    pub fn unread(&self) -> u64 {
        self.unread.load(Ordering::Relaxed)
    }

    /// Reads a file of `size` bytes, or sets it aside.
    pub fn read(
        &self,
        fs: &dyn Fs,
        path: PathBuf,
        size: u64,
        item: T,
        cancel: &AtomicBool,
    ) -> Outcome<T> {
        let is_media_meta = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(crate::media_meta_text::media_meta_kind)
            .is_some();
        let big = if is_media_meta {
            u64::MAX
        } else if kind_of_document(&path).is_some() {
            BIG_DOCUMENT
        } else {
            BIG_TEXT
        };
        if size <= big {
            match self.matcher.search_file(fs, &path, false, cancel) {
                Searched::Cut => {}
                searched => return self.outcome(searched, item, cancel),
            }
        }
        let mut later = self.later.lock();
        let at = later.partition_point(|other| other.size > size);
        later.insert(at, Later { size, path, item });
        Outcome::Later
    }

    /// Reads the smallest file set aside, to its end. `None` when there is none left, or when
    /// cancelled. A thread of the search calls it until then after its last [`Self::read`]; a
    /// file another thread sets aside meanwhile is read by that one.
    pub fn read_later(&self, fs: &dyn Fs, cancel: &AtomicBool) -> Option<Outcome<T>> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Later { size, path, item } = self.later.lock().pop()?;
        let searched = if size > BIG_DOCUMENT && kind_of_document(&path) == Some(DocumentKind::Pdf)
        {
            let _alone = self.in_memory.lock();
            self.read_big_pdf(fs, &path, size, crate::index::free_memory() as u64, cancel)
        } else {
            self.matcher.search_file(fs, &path, true, cancel)
        };
        Some(self.outcome(searched, item, cancel))
    }

    /// A PDF is in memory twice at worst, as it is in the file and as parsed: it may take up to
    /// half of what is `free`, or the rest of the PC would have to make room (0: not known).
    fn read_big_pdf(
        &self,
        fs: &dyn Fs,
        path: &Path,
        size: u64,
        free: u64,
        cancel: &AtomicBool,
    ) -> Searched<String> {
        if free > 0 && size > free / 4 {
            log::info!(
                "content search: no room to read {} ({size} bytes, {free} free)",
                path.display()
            );
            return Searched::Broken;
        }
        self.matcher.search_file(fs, path, true, cancel)
    }

    fn outcome(&self, searched: Searched<String>, item: T, cancel: &AtomicBool) -> Outcome<T> {
        match searched {
            Searched::Found(line) => return Outcome::Match(item, line),
            Searched::Nothing => {}
            Searched::Cut | Searched::Broken => {
                if !cancel.load(Ordering::Relaxed) {
                    self.unread.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Outcome::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::RealFs;

    /// The names of the files that match, in the order they were read, and how many couldn't be.
    fn search(text: &str, files: &[(PathBuf, u64)]) -> (Vec<String>, u64) {
        let cancel = AtomicBool::new(false);
        let reader = ContentReader::new(text).unwrap();
        let mut found = Vec::new();
        let mut keep = |outcome| {
            if let Outcome::Match(name, _) = outcome {
                found.push(name);
            }
        };
        for (path, size) in files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            keep(reader.read(&RealFs, path.clone(), *size, name, &cancel));
        }
        while let Some(outcome) = reader.read_later(&RealFs, &cancel) {
            keep(outcome);
        }
        (found, reader.unread())
    }

    #[test]
    fn big_files_are_read_after_the_rest_the_smallest_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, size: u64| {
            let path = dir.path().join(name);
            std::fs::write(&path, "a needle").unwrap();
            (path, size)
        };
        let files = [
            file("huge.log", BIG_TEXT * 9),
            file("big.log", BIG_TEXT + 1),
            file("small.txt", 8),
            file("at the line.txt", BIG_TEXT),
        ];
        assert_eq!(
            search("needle", &files),
            (
                ["small.txt", "at the line.txt", "big.log", "huge.log"]
                    .map(str::to_owned)
                    .to_vec(),
                0
            )
        );
    }

    #[test]
    fn a_text_file_over_the_old_limit_is_read_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.log");
        let mut text = b"a line of a log\n".repeat(21 * 1024 * 1024 / 16);
        text.extend_from_slice(b"the needle\n");
        std::fs::write(&path, &text).unwrap();
        let files = [(path, text.len() as u64)];
        assert_eq!(search("needle", &files), (vec!["server.log".to_owned()], 0));
    }

    #[test]
    fn files_that_cant_be_read_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            (path, bytes.len() as u64)
        };
        let secret = crate::pdf_text::fixtures::protected_pdf(&[&["secret needle"]]);
        let files = [
            file("locked.pdf", &secret),
            file("not a document.docx", b"needle"),
            file("fine.txt", b"needle"),
            // Binary, and deleted since: nothing was missed.
            file("tool.dat", b"needle\0"),
            (dir.path().join("gone.txt"), 5),
        ];
        assert_eq!(search("needle", &files), (vec!["fine.txt".to_owned()], 2));
    }

    #[test]
    fn a_pdf_there_is_no_room_for_isnt_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.pdf");
        let pdf = crate::pdf_text::fixtures::pdf(&[&["needle"]], true);
        std::fs::write(&path, pdf).unwrap();
        let reader = ContentReader::<()>::new("needle").unwrap();
        let cancel = AtomicBool::new(false);
        let read = |free| reader.read_big_pdf(&RealFs, &path, 100, free, &cancel);
        assert_eq!(read(399), Searched::Broken);
        for free in [400, 0] {
            assert_eq!(read(free), Searched::Found("needle".to_owned()));
        }
    }

    #[test]
    fn a_cancelled_search_reads_no_more_and_counts_nothing() {
        let reader = ContentReader::new("needle").unwrap();
        let cancel = AtomicBool::new(false);
        let gone = PathBuf::from("gone.log");
        let read = reader.read(&RealFs, gone, BIG_TEXT + 1, (), &cancel);
        assert_eq!(read, Outcome::Later);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(reader.read_later(&RealFs, &cancel), None);
        assert_eq!(reader.unread(), 0);
    }
}
