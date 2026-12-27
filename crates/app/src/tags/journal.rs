// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The file that remembers what is tagged ([`arke_core::tags`]), read and written in the
//! background.
//!
//! - One thread writes it, so a later change can't land before an earlier one. What was asked
//!   while it wrote is one more write, and one flush to the disk, however much that is.
//! - What couldn't be written is kept, and tried again with the next change, and by itself.
//! - What is added starts on a line of its own, whatever a power cut left at the end of the file.
//! - A file that is there and can't be read is waited for: the changes made meanwhile would
//!   overwrite what it holds.

use std::io::{self, ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use arke_core::tags::{Read, TagItems};

/// The shortest wait before what failed is tried again; each wait is as long as it has been
/// failing for.
const RETRY: Duration = Duration::from_millis(250);

fn next_try(failing_since: Instant) -> Duration {
    failing_since.elapsed().max(RETRY)
}

/// What the file held.
pub(super) struct Loaded {
    pub(super) read: Read,
    /// It wasn't there, or not all of it could be read.
    pub(super) lost: bool,
}

/// Reads the file at `path`. `None` once `given_up` says nobody waits for it any more.
pub(super) fn load(path: &Path, given_up: impl Fn() -> bool) -> Option<Loaded> {
    let mut failing = None;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => {
                let read = TagItems::read(&String::from_utf8_lossy(&bytes));
                let lost = read.unread > 0;
                return Some(Loaded { read, lost });
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Some(Loaded {
                    read: Read::default(),
                    lost: true,
                });
            }
            Err(err) => {
                let since = *failing.get_or_insert_with(|| {
                    log::warn!("could not read {}, trying again: {err}", path.display());
                    Instant::now()
                });
                std::thread::sleep(next_try(since));
                if given_up() {
                    return None;
                }
            }
        }
    }
}

/// What the thread that writes is asked.
enum Ask {
    /// Add these lines.
    Append(String),
    /// The whole list, in place of the file.
    Afresh(String),
    /// Say so once what was asked before was written, or tried.
    Flush(flume::Sender<()>),
}

/// The thread that writes the file. It ends when this is dropped, with nothing left to write.
pub(super) struct Journal(flume::Sender<Ask>);

impl Journal {
    pub(super) fn open(path: PathBuf) -> Self {
        let (asks, asked) = flume::unbounded::<Ask>();
        crate::explorer::spawn_thread("tags-save", move || {
            let shown = path.display().to_string();
            let mut file = File { path, whole: None };
            run(&asked, &shown, |left| file.write(left));
        });
        Self(asks)
    }

    /// Adds `lines`. `false` when the thread is gone.
    pub(super) fn append(&self, lines: String) -> bool {
        self.0.send(Ask::Append(lines)).is_ok()
    }

    /// Puts `list` in place of all the file has. `false` when the thread is gone.
    pub(super) fn afresh(&self, list: String) -> bool {
        self.0.send(Ask::Afresh(list)).is_ok()
    }

    /// Hears once what was asked until now was written, or tried once more.
    pub(super) fn flush(&self) -> flume::Receiver<()> {
        let (written, hears) = flume::bounded(1);
        let _ = self.0.send(Ask::Flush(written));
        hears
    }
}

/// What isn't in the file yet.
#[derive(Default)]
struct Left {
    /// The whole list, for the place of what the file has.
    afresh: Option<String>,
    /// The lines after that.
    lines: String,
}

/// Does what is asked until nobody asks any more, with `write`, which takes out of what is left
/// what it wrote.
fn run(
    asked: &flume::Receiver<Ask>,
    shown: &str,
    mut write: impl FnMut(&mut Left) -> io::Result<()>,
) {
    let mut left = Left::default();
    let mut failing: Option<Instant> = None;
    loop {
        let heard = match failing {
            None => asked
                .recv()
                .map_err(|flume::RecvError::Disconnected| flume::RecvTimeoutError::Disconnected),
            Some(since) => asked.recv_timeout(next_try(since)),
        };
        let over = matches!(heard, Err(flume::RecvTimeoutError::Disconnected));
        let mut flushes = Vec::new();
        for ask in heard.into_iter().chain(asked.try_iter()) {
            match ask {
                Ask::Append(lines) => left.lines.push_str(&lines),
                Ask::Afresh(list) => {
                    left = Left {
                        afresh: Some(list),
                        lines: String::new(),
                    };
                }
                Ask::Flush(written) => flushes.push(written),
            }
        }
        if left.afresh.is_some() || !left.lines.is_empty() {
            match write(&mut left) {
                Ok(()) => failing = None,
                Err(err) => {
                    failing.get_or_insert_with(|| {
                        log::warn!("could not write {shown}, trying again: {err}");
                        Instant::now()
                    });
                }
            }
        }
        for written in flushes {
            let _ = written.send(());
        }
        if over {
            return;
        }
    }
}

struct File {
    path: PathBuf,
    /// Where it ended before lines were added that didn't all get there: what did is taken back
    /// before they are added again, as moving something twice isn't moving it once.
    whole: Option<u64>,
}

impl File {
    fn write(&mut self, left: &mut Left) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let Some(list) = &mut left.afresh else {
            self.add(&left.lines)?;
            left.lines.clear();
            return Ok(());
        };
        let end = list.len();
        list.push_str(&left.lines);
        let tmp = self.path.with_extension("jsonl.tmp");
        let replaced = arke_core::fs::replace_file(&self.path, &tmp, list.as_str());
        if replaced.is_ok() {
            self.whole = None;
            *left = Left::default();
        } else if !left.lines.is_empty() {
            // Another program holds on to the file: it can be added to all the same. The list has
            // those lines as well, for when it can take the file's place.
            list.truncate(end);
            self.add(&left.lines)?;
            list.push_str(&left.lines);
            left.lines.clear();
        }
        replaced
    }

    fn add(&mut self, lines: &str) -> io::Result<()> {
        if let Some(whole) = self.whole {
            match std::fs::OpenOptions::new().write(true).open(&self.path) {
                Ok(file) if file.metadata()?.len() > whole => file.set_len(whole)?,
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            self.whole = None;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        let end = file.seek(SeekFrom::End(0))?;
        let mut last = *b"\n";
        if end > 0 {
            file.seek(SeekFrom::Start(end - 1))?;
            file.read_exact(&mut last)?;
        }
        self.whole = Some(end);
        if last != *b"\n" {
            file.write_all(b"\n")?;
        }
        file.write_all(lines.as_bytes())?;
        file.sync_data()?;
        self.whole = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(lines: &str) -> Left {
        Left {
            afresh: None,
            lines: lines.to_owned(),
        }
    }

    fn in_temp() -> (tempfile::TempDir, File) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tags.jsonl");
        (temp, File { path, whole: None })
    }

    /// Asked for one after the other while nothing was written yet, all of it is one write.
    #[test]
    fn what_is_queued_is_written_at_once() {
        let (asks, asked) = flume::unbounded();
        for n in 0..1000 {
            asks.send(Ask::Append(format!("{n}\n"))).unwrap();
        }
        let (written, hears) = flume::bounded(1);
        asks.send(Ask::Flush(written)).unwrap();
        drop(asks);
        let mut writes = Vec::new();
        run(&asked, "", |left| {
            writes.push(std::mem::take(&mut left.lines));
            Ok(())
        });
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].lines().count(), 1000);
        assert!(hears.try_recv().is_ok());
    }

    /// What couldn't be written goes with the next write, in front of what is new.
    #[test]
    fn a_failed_write_is_kept_and_tried_again() {
        let (asks, asked) = flume::unbounded();
        asks.send(Ask::Append("first\n".to_owned())).unwrap();
        let mut asks = Some(asks);
        let mut tried = Vec::new();
        run(&asked, "", |left| {
            tried.push(left.lines.clone());
            if let Some(asks) = asks.take() {
                asks.send(Ask::Append("second\n".to_owned())).unwrap();
                return Err(io::Error::other("held by another program"));
            }
            left.lines.clear();
            Ok(())
        });
        assert_eq!(tried, ["first\n", "first\nsecond\n"]);
    }

    #[test]
    fn lines_go_on_after_one_cut_off() {
        let (_temp, mut file) = in_temp();
        file.write(&mut left("one\n")).unwrap();
        file.write(&mut left("two\n")).unwrap();
        let kept = || std::fs::read_to_string(&file.path).unwrap();
        assert_eq!(kept(), "one\ntwo\n");
        std::fs::write(&file.path, "one\ntw").unwrap();
        file.write(&mut left("three\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file.path).unwrap(),
            "one\ntw\nthree\n"
        );
    }

    /// What a write that failed left behind isn't there twice after the next.
    #[test]
    fn half_a_write_is_taken_back() {
        let (_temp, mut file) = in_temp();
        std::fs::write(&file.path, "one\ntwo\nthr").unwrap();
        file.whole = Some(4);
        file.write(&mut left("two\nthree\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file.path).unwrap(),
            "one\ntwo\nthree\n"
        );
    }

    /// The list can't take the file's place, whose changes are written all the same, and once
    /// each when it can.
    #[test]
    fn changes_are_added_while_the_file_cant_be_replaced() {
        let (_temp, mut file) = in_temp();
        std::fs::write(&file.path, "old\nold\none\n").unwrap();
        // In the way of the file the list is written to first.
        let tmp = file.path.with_extension("jsonl.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let mut left = Left {
            afresh: Some("one\n".to_owned()),
            lines: "two\n".to_owned(),
        };
        assert!(file.write(&mut left).is_err());
        let kept = std::fs::read_to_string(&file.path).unwrap();
        assert_eq!(kept, "old\nold\none\ntwo\n");
        std::fs::remove_dir(&tmp).unwrap();
        file.write(&mut left).unwrap();
        let kept = std::fs::read_to_string(&file.path).unwrap();
        assert_eq!(kept, "one\ntwo\n");
        assert!(left.afresh.is_none());
    }

    /// A list that is there and can't be read isn't taken for none.
    #[test]
    fn a_file_that_cant_be_read_is_waited_for() {
        let (_temp, file) = in_temp();
        std::fs::create_dir(&file.path).unwrap();
        assert!(load(&file.path, || true).is_none(), "nobody waits");
        let read = load(&file.path, || {
            std::fs::remove_dir(&file.path).unwrap();
            std::fs::write(&file.path, r#"{"tag":{"id":1,"name":"Work"}}"#).unwrap();
            false
        });
        let read = read.unwrap();
        assert!(!read.lost);
        assert_eq!(read.read.tags.len(), 1);
    }
}
