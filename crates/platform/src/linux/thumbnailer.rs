// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Thumbnails as the freedesktop.org thumbnail specification has every desktop share them: looked
//! up in the shared cache (`$XDG_CACHE_HOME/thumbnails`), else made by the thumbnailer the desktop
//! has for the file's type (`thumbnailers/*.thumbnailer` in the XDG data folders: Totem's or
//! ffmpegthumbnailer's for videos, Evince's or Papers' for PDFs, the font viewer's for fonts...)
//! in a process of its own, ended past a time limit, and written back to the cache as GNOME Files
//! and Dolphin write theirs, so they and Arke share the work.
//!
//! A cached picture counts only while its `Thumb::URI`, `Thumb::MTime` and `Thumb::Size` (when
//! given) still match the file. A thumbnailer that failed on a file is written down in Arke's own
//! `fail/arke` folder and not run on that file again for a day: the file may be readable by then
//! (a newer thumbnailer, a download that was still going on). Other programs' failures aren't
//! believed: their thumbnailers may not be the ones installed now.
//!
//! The processes run here (`run`) also serve poppler's and ffprobe's (`pdf.rs`, `ffprobe.rs`).

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use arke_core::thumbs::{Thumbnail, decode_thumbnail};

use super::mime::{self, MimeDb};

/// Longest a thumbnailer (or poppler, or ffprobe) may run: as long as Windows' thumbnail host
/// waits, where a cold frame of a large 8K video takes a few seconds.
pub(super) const TIMEOUT: Duration = Duration::from_secs(8);

/// How often a running program is looked at to see whether it ended.
const POLL: Duration = Duration::from_millis(15);

/// How long a failure written down is believed.
const FAIL_TRUST: Duration = Duration::from_hours(24);

/// The cache's folders, by the longest side their pictures have at most, smallest first.
const BUCKETS: [(u32, &str); 4] = [
    (128, "normal"),
    (256, "large"),
    (512, "x-large"),
    (1024, "xx-large"),
];

/// Arke's own folder of failures, under the cache's `fail`.
const FAIL_DIR: &str = "arke";

/// What the cache's pictures Arke writes say made them.
const SOFTWARE: &str = "Arke";

/// Largest cached picture read: thumbnails are a few hundred kilobytes at most.
const MAX_CACHED: u64 = 32 * 1024 * 1024;

const PNG_SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

/// The cache folder for a picture `px` wide on its longest side, and its side: the smallest that
/// holds pictures at least that big, else the largest.
pub fn bucket(px: u32) -> (u32, &'static str) {
    BUCKETS
        .iter()
        .copied()
        .find(|(side, _)| *side >= px)
        .unwrap_or((1024, "xx-large"))
}

/// The name a file's picture has in every cache folder: the MD5 of its URI in hex, as `.png`.
pub fn cache_name(uri: &str) -> String {
    format!("{:x}.png", md5::compute(uri.as_bytes()))
}

/// A file as the cache tells its pictures apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// Its `file://` URI, escaped as GLib does ([`super::file_manager::file_uri`]).
    pub uri: String,
    /// When it was last modified, in whole seconds since 1970.
    pub mtime: u64,
    /// Its size in bytes.
    pub size: u64,
}

impl Source {
    /// The file at `path` (absolute) as it is now; `None` when it can't be read about.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(Self {
            uri: super::file_manager::file_uri(path),
            mtime,
            size: meta.len(),
        })
    }

    /// The text a cached picture of it carries.
    fn text(&self) -> [(&'static str, String); 4] {
        [
            ("Thumb::URI", self.uri.clone()),
            ("Thumb::MTime", self.mtime.to_string()),
            ("Thumb::Size", self.size.to_string()),
            ("Software", SOFTWARE.to_owned()),
        ]
    }
}

/// Whether a cached picture's text says it is of `source` as it is now: `Thumb::URI` the same,
/// `Thumb::MTime` the same second (a fraction some programs write is left out), and
/// `Thumb::Size`, which is optional, the same when given.
pub fn is_valid(text: &[(String, String)], source: &Source) -> bool {
    let get = |key: &str| text.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim());
    let mtime = get("Thumb::MTime")
        .and_then(|t| t.split('.').next())
        .and_then(|t| t.parse::<u64>().ok());
    get("Thumb::URI") == Some(source.uri.as_str())
        && mtime == Some(source.mtime)
        && get("Thumb::Size").is_none_or(|size| size.parse::<u64>().ok() == Some(source.size))
}

// ─── PNG text

/// A PNG's chunks, type and data, in order up to `IEND`; `None` for what isn't a whole PNG.
fn png_chunks(png: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let mut rest = png.strip_prefix(PNG_SIGNATURE.as_slice())?;
    let mut chunks = Vec::new();
    loop {
        let (head, after) = rest.split_at_checked(8)?;
        let (len, kind) = head.split_at(4);
        let len = usize::try_from(u32::from_be_bytes(len.try_into().ok()?)).ok()?;
        let kind: [u8; 4] = kind.try_into().ok()?;
        let (data, after) = after.split_at_checked(len)?;
        // The CRC, not checked: a decoder reading the picture does.
        rest = after.get(4..)?;
        chunks.push((kind, data));
        if &kind == b"IEND" {
            return Some(chunks);
        }
    }
}

/// Text as Latin-1, which `tEXt` chunks are in.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// `text` as Latin-1 bytes; a character past it as `?` (URIs are ASCII).
fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

/// `bytes` split at their first NUL, which is left out.
fn split_nul(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|&b| b == 0)?;
    Some((bytes.get(..at)?, bytes.get(at + 1..)?))
}

/// An uncompressed `iTXt` chunk's keyword and text.
fn itxt(data: &[u8]) -> Option<(String, String)> {
    let (keyword, rest) = split_nul(data)?;
    let (&compressed, rest) = rest.split_first()?;
    // The compression method, then the language and the translated keyword.
    let (_, rest) = split_nul(rest.get(1..)?)?;
    let (_, text) = split_nul(rest)?;
    (compressed == 0).then(|| (latin1(keyword), String::from_utf8_lossy(text).into_owned()))
}

/// The text a PNG carries, keyword and text: its `tEXt` chunks and uncompressed `iTXt` ones.
/// Empty for what isn't a PNG.
pub fn png_text(png: &[u8]) -> Vec<(String, String)> {
    let Some(chunks) = png_chunks(png) else {
        return Vec::new();
    };
    chunks
        .into_iter()
        .filter_map(|(kind, data)| match &kind {
            b"tEXt" => split_nul(data).map(|(k, v)| (latin1(k), latin1(v))),
            b"iTXt" => itxt(data),
            _ => None,
        })
        .collect()
}

/// Appends a chunk, with its length and CRC.
fn put_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    // A chunk read from a PNG, or a line of text: never past 4 GB.
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32fast::hash(out.get(start..).unwrap_or_default());
    out.extend_from_slice(&crc.to_be_bytes());
}

/// `png` with `text` as `tEXt` chunks right after its header; any text it had under the same
/// keywords goes. `None` for what isn't a whole PNG.
pub fn with_text(png: &[u8], text: &[(&str, &str)]) -> Option<Vec<u8>> {
    let chunks = png_chunks(png)?;
    let ((first, header), rest) = chunks.split_first()?;
    if first != b"IHDR" {
        return None;
    }
    let header: &[u8] = header;
    let replaced = |kind: &[u8; 4], data: &[u8]| {
        let key = data.split(|&b| b == 0).next().unwrap_or_default();
        matches!(kind, b"tEXt" | b"iTXt" | b"zTXt") && text.iter().any(|(k, _)| k.as_bytes() == key)
    };
    let mut out = Vec::with_capacity(png.len() + 256);
    out.extend_from_slice(&PNG_SIGNATURE);
    put_chunk(&mut out, *first, header);
    for (key, value) in text {
        let mut data = latin1_bytes(key);
        data.push(0);
        data.extend(latin1_bytes(value));
        put_chunk(&mut out, *b"tEXt", &data);
    }
    for (kind, data) in rest {
        if !replaced(kind, data) {
            put_chunk(&mut out, *kind, data);
        }
    }
    Some(out)
}

/// The width and height a PNG's header gives.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    let chunks = png_chunks(png)?;
    let (kind, data) = chunks.first()?;
    if kind != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
    let height = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?);
    Some((width, height))
}

/// `picture` written as a PNG.
fn encode_png(picture: &Thumbnail) -> Option<Vec<u8>> {
    let image = image::RgbaImage::from_raw(picture.width, picture.height, picture.rgba.clone())?;
    arke_core::thumbs::to_png(&image).ok()
}

// ─── The cache

/// The cache of thumbnails every desktop program shares.
#[derive(Clone, Debug)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// The user's: `$XDG_CACHE_HOME/thumbnails` (`~/.cache/thumbnails`); `None` without a home.
    pub fn user() -> Option<Self> {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
                Some(PathBuf::from(home).join(".cache"))
            })?;
        Some(Self::at(cache.join("thumbnails")))
    }

    /// The cache in the folder `root`.
    pub const fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// Whether `path` is in the cache: its pictures never get pictures of their own, which
    /// would each make another.
    pub fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// The PNG of `source` at least `px` wide on its longest side, where the cache has one still
    /// true to the file: from the folder for that size, else a bigger one's.
    pub fn find(&self, source: &Source, px: u32) -> Option<Vec<u8>> {
        let name = cache_name(&source.uri);
        let (side, _) = bucket(px);
        BUCKETS
            .iter()
            .filter(|(s, _)| *s >= side)
            .find_map(|(_, folder)| {
                let png = read_small(&self.root.join(folder).join(&name))?;
                is_valid(&png_text(&png), source).then_some(png)
            })
    }

    /// Whether Arke wrote down in the last day that the thumbnailer failed on `source` as it is
    /// now.
    pub fn failed(&self, source: &Source) -> bool {
        let path = self.fail_dir().join(cache_name(&source.uri));
        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        let recent = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age < FAIL_TRUST);
        recent && read_small(&path).is_some_and(|png| is_valid(&png_text(&png), source))
    }

    /// Keeps `png` as the picture of `source` in the folder `folder` (`normal`, `large`...),
    /// with the text that says what it is of.
    pub fn store(&self, folder: &str, source: &Source, png: &[u8]) -> std::io::Result<()> {
        self.store_in(&self.root.join(folder), source, png)
    }

    /// Writes down that the thumbnailer failed on `source` as it is now: an empty picture with
    /// its text, in Arke's own folder of failures.
    pub fn store_failure(&self, source: &Source) -> std::io::Result<()> {
        let blank = encode_png(&Thumbnail {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        })
        .ok_or_else(|| std::io::Error::other("cannot write a PNG"))?;
        self.store_in(&self.fail_dir(), source, &blank)
    }

    /// Keeps `png`, with the text that says it is of `source`, in `dir` (one of the cache's).
    fn store_in(&self, dir: &Path, source: &Source, png: &[u8]) -> std::io::Result<()> {
        debug_assert!(self.holds(dir));
        let text = source.text();
        let text: Vec<(&str, &str)> = text.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let png = with_text(png, &text).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "not a whole PNG")
        })?;
        write_private(dir, &cache_name(&source.uri), &png)
    }

    fn fail_dir(&self) -> PathBuf {
        self.root.join("fail").join(FAIL_DIR)
    }
}

/// The file at `path` when it is small enough to be a thumbnail.
fn read_small(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CACHED {
        return None;
    }
    std::fs::read(path).ok()
}

/// Writes `bytes` as `dir/name` as the specification asks: the folders made readable by the
/// user alone (0700) and the file too (0600), under a temporary name first and renamed, so no
/// program reads half a picture.
fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let temp = dir.join(format!(
        ".{name}.arke-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = write_new(&temp, bytes).and_then(|()| std::fs::rename(&temp, dir.join(name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// Writes `bytes` to a new file at `path` that only the user may read.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

// ─── Thumbnailers

/// A thumbnailer, as its `.thumbnailer` file describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnailer {
    /// Its command line, with the codes `%i`, `%u`, `%o`, `%s` and `%%` (`Exec`).
    pub exec: String,
    /// The program that must be installed for it to run: `TryExec`, else `Exec`'s first word.
    pub program: String,
    /// The types it makes pictures of (`MimeType`).
    pub types: Vec<String>,
}

/// The thumbnailer a `.thumbnailer` file describes (its `[Thumbnailer Entry]`); `None` without a
/// command line or a type.
pub fn parse(text: &str) -> Option<Thumbnailer> {
    let mut inside = false;
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Thumbnailer Entry]";
        } else if inside
            && !line.starts_with('#')
            && let Some((k, v)) = line.split_once('=')
        {
            fields.push((k.trim(), v.trim()));
        }
    }
    let get = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .filter(|v| !v.is_empty())
    };
    let exec = get("Exec")?;
    let program = match get("TryExec") {
        Some(program) => program.to_owned(),
        None => super::file_actions::shell_words(exec)?
            .into_iter()
            .next()?
            .into_string()
            .ok()?,
    };
    let types: Vec<String> = get("MimeType")?
        .split(';')
        .map(str::trim)
        .filter(|t| t.contains('/'))
        .map(str::to_owned)
        .collect();
    (!types.is_empty()).then(|| Thumbnailer {
        exec: exec.to_owned(),
        program,
        types,
    })
}

/// What a thumbnail is made of and into, for a thumbnailer's command line.
#[derive(Clone, Copy, Debug)]
pub struct Job<'a> {
    /// The file's path (`%i`).
    pub input: &'a Path,
    /// The file's URI (`%u`).
    pub uri: &'a str,
    /// Where the picture is to be written (`%o`).
    pub output: &'a Path,
    /// The longest side the picture should have (`%s`).
    pub size: u32,
}

/// `exec` split into words as GLib does (quotes undone), with its codes filled in: `%i` the
/// file's path, `%u` its URI, `%o` the picture to write, `%s` its size, `%%` a `%`. A code is
/// filled in inside its word and never splits it: a name with spaces stays one argument, and
/// nothing goes through a shell. `None` for an unknown code, a quote left open, or a line that
/// doesn't name both the file and the picture, which GNOME refuses too.
pub fn command(exec: &str, job: &Job<'_>) -> Option<Vec<OsString>> {
    let (mut input, mut output) = (false, false);
    let mut line = Vec::new();
    for word in super::file_actions::shell_words(exec)? {
        let mut out = Vec::with_capacity(word.len());
        // `%` and the codes are ASCII: no byte of another UTF-8 character is one.
        let mut bytes = word.as_bytes().iter().copied();
        while let Some(b) = bytes.next() {
            if b != b'%' {
                out.push(b);
                continue;
            }
            match bytes.next()? {
                b'%' => out.push(b'%'),
                b'i' => {
                    input = true;
                    out.extend_from_slice(job.input.as_os_str().as_bytes());
                }
                b'u' => {
                    input = true;
                    out.extend_from_slice(job.uri.as_bytes());
                }
                b'o' => {
                    output = true;
                    out.extend_from_slice(job.output.as_os_str().as_bytes());
                }
                b's' => out.extend_from_slice(job.size.to_string().as_bytes()),
                _ => return None,
            }
        }
        line.push(OsString::from_vec(out));
    }
    (input && output).then_some(line)
}

/// The thumbnailers installed, most important first.
#[derive(Debug, Default)]
pub struct Thumbnailers(Vec<Thumbnailer>);

impl Thumbnailers {
    /// Those of the `thumbnailers` folders of `dirs` (most important first) whose program is
    /// installed, as `installed` finds it. A file in a more important folder hides one of the
    /// same name in the others, so a user can replace one of the system's (or switch it off
    /// with a file that describes none).
    pub fn read(dirs: &[PathBuf], installed: impl Fn(&str) -> bool) -> Self {
        let mut seen: HashSet<OsString> = HashSet::new();
        let mut found = Vec::new();
        for dir in dirs {
            let Ok(listing) = std::fs::read_dir(dir.join("thumbnailers")) else {
                continue;
            };
            let mut files: Vec<PathBuf> = listing
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "thumbnailer"))
                .collect();
            files.sort();
            for path in files {
                let Some(name) = path.file_name().map(OsStr::to_owned) else {
                    continue;
                };
                if !seen.insert(name) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                if let Some(thumbnailer) = parse(&text).filter(|t| installed(&t.program)) {
                    found.push(thumbnailer);
                }
            }
        }
        Self(found)
    }

    /// The system's, their types under the names the type database lists them by; read on first
    /// use. Reads files: not on the UI thread.
    pub fn system() -> &'static Self {
        static SYSTEM: OnceLock<Thumbnailers> = OnceLock::new();
        SYSTEM.get_or_init(|| {
            let db = MimeDb::system();
            let mut all = Self::read(&super::xdg::data_dirs(), |program| {
                super::apps::find_program(program).is_some()
            });
            // Least important: only for videos no desktop thumbnailer is installed for.
            if let Some(host) = super::ffprobe::video_host().and_then(video_host_thumbnailer) {
                all.0.push(host);
            }
            for thumbnailer in &mut all.0 {
                for mime in &mut thumbnailer.types {
                    let canonical = db.canonical(mime).to_owned();
                    *mime = canonical;
                }
            }
            all
        })
    }

    /// The thumbnailer for a file whose type and what it is a kind of are `lineage`, nearest
    /// first: the most important one for its own type, else for the nearest type one is for.
    /// Never one for any stream of bytes.
    pub fn for_types(&self, lineage: &[String]) -> Option<&Thumbnailer> {
        lineage
            .iter()
            .filter(|ty| ty.as_str() != mime::OCTET_STREAM)
            .find_map(|ty| self.0.iter().find(|t| t.types.contains(ty)))
    }
}

/// The video types Arke's video host makes thumbnails of (GStreamer's usual demuxers).
const VIDEO_TYPES: [&str; 12] = [
    "video/mp4",
    "video/x-m4v",
    "video/quicktime",
    "video/x-matroska",
    "video/webm",
    "video/x-msvideo",
    "video/mpeg",
    "video/mp2t",
    "video/ogg",
    "video/3gpp",
    "video/x-flv",
    "video/x-ms-wmv",
];

/// Arke's video host (`host`) as a thumbnailer of videos, as if a `.thumbnailer` file described
/// it; `None` when its path can't be written in a command line.
fn video_host_thumbnailer(host: &Path) -> Option<Thumbnailer> {
    let path = host.to_str()?;
    // Quoted whole (a quote can't be), `%` doubled so no code is read in it.
    if path.contains('\'') {
        return None;
    }
    Some(Thumbnailer {
        exec: format!("'{}' --thumbnail %i %o %s", path.replace('%', "%%")),
        program: path.to_owned(),
        types: VIDEO_TYPES.iter().map(|&t| t.to_owned()).collect(),
    })
}

// ─── Running programs

/// How a program run with a time limit ended.
#[derive(Debug)]
pub(super) enum Ran {
    /// It exited: whether it said it succeeded, and what it wrote to its output (when kept).
    Exited { success: bool, stdout: Vec<u8> },
    /// It ran past the limit and was ended, with whatever it started.
    TimedOut,
    /// It couldn't be started (not installed, most likely).
    NotStarted(std::io::Error),
}

/// Runs `command` reading nothing, its output kept with `capture` (else dropped, as its errors
/// are), in a process group of its own that is killed whole past `limit`. Waits for it:
/// background threads only.
pub(super) fn run(mut command: Command, limit: Duration, capture: bool) -> Ran {
    use std::os::unix::process::CommandExt as _;
    command
        .stdin(Stdio::null())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return Ran::NotStarted(err),
    };
    // Read on a thread of its own, so a full pipe never holds the program up.
    let reader = child.stdout.take().map(|mut out| {
        std::thread::Builder::new()
            .name("program-output".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let mut bytes = Vec::new();
                let _ = out.read_to_end(&mut bytes);
                bytes
            })
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            _ => break None,
        }
    };
    if status.is_none() {
        kill_group(&child);
        let _ = child.wait();
    }
    let stdout = match reader {
        Some(Ok(handle)) => handle.join().unwrap_or_default(),
        _ => Vec::new(),
    };
    match status {
        Some(status) => Ran::Exited {
            success: status.success(),
            stdout,
        },
        None => Ran::TimedOut,
    }
}

/// Kills `child`'s process group: the program and what it started.
fn kill_group(child: &Child) {
    let Ok(pid) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    // SAFETY: `pid` is the child's, not waited for yet (so not reused), and leads the process
    // group it was started in; a signal to it touches no memory of ours.
    unsafe { libc::killpg(pid, libc::SIGKILL) };
}

/// A folder of Arke's own for a program's output, removed with what is in it when dropped.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    /// A new, empty one in the temporary folder, that only the user may read.
    pub(super) fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("arke-thumb-{}-{n}", std::process::id()));
        let make = || std::fs::DirBuilder::new().mode(0o700).create(&dir);
        match make() {
            // Left by an Arke that had the same process id and ended mid-way.
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::remove_dir_all(&dir)?;
                make()?;
            }
            other => other?,
        }
        Ok(Self(dir))
    }

    /// Where it is.
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ─── Thumbnails

/// What came of asking for a file's thumbnail.
#[derive(Debug)]
pub enum Outcome {
    /// The picture, from the cache or just made.
    Picture(Thumbnail),
    /// There is none: the thumbnailer failed on the file (lately), or ran too long.
    Nothing,
    /// No installed thumbnailer makes pictures of the file's type, or the file isn't one to ask
    /// about (a picture in the cache itself).
    NoThumbnailer,
}

impl Outcome {
    /// The picture, if one came.
    pub fn picture(self) -> Option<Thumbnail> {
        match self {
            Self::Picture(picture) => Some(picture),
            Self::Nothing | Self::NoThumbnailer => None,
        }
    }
}

/// The thumbnail of the file at `path` (absolute), fitted within `max_side`: the shared cache's
/// when it has one still true to the file, else made by the desktop's thumbnailer for its type
/// and kept in the cache for every program. Waits for the thumbnailer, up to `TIMEOUT`:
/// background threads only.
pub fn thumbnail(path: &Path, max_side: u32) -> Outcome {
    let cache = Cache::user();
    if !path.is_absolute() || cache.as_ref().is_some_and(|c| c.holds(path)) {
        return Outcome::NoThumbnailer;
    }
    let Some(source) = Source::of(path) else {
        return Outcome::Nothing;
    };
    let max_side = max_side.max(1);
    if let Some(png) = cache.as_ref().and_then(|c| c.find(&source, max_side))
        && let Ok(picture) = decode_thumbnail(&png, max_side)
    {
        return Outcome::Picture(picture);
    }
    let db = MimeDb::system();
    let Some(thumbnailer) = Thumbnailers::system().for_types(&db.lineage(&db.type_of(path))) else {
        return Outcome::NoThumbnailer;
    };
    if cache.as_ref().is_some_and(|c| c.failed(&source)) {
        return Outcome::Nothing;
    }
    let (side, folder) = bucket(max_side);
    match make(thumbnailer, path, &source, side) {
        Made::Png(png) => {
            if let Some(cache) = &cache
                && let Err(err) = cache.store(folder, &source, &png)
            {
                log::info!("cannot keep a thumbnail in the shared cache: {err}");
            }
            decode_thumbnail(&png, max_side).map_or(Outcome::Nothing, Outcome::Picture)
        }
        Made::Failed => {
            if let Some(cache) = &cache
                && let Err(err) = cache.store_failure(&source)
            {
                log::info!("cannot write down a thumbnail that failed: {err}");
            }
            Outcome::Nothing
        }
        Made::Unfinished => Outcome::Nothing,
    }
}

/// What a thumbnailer's run made.
enum Made {
    /// The picture, as a PNG within the size asked for.
    Png(Vec<u8>),
    /// It failed on the file, or wrote nothing that reads as a picture.
    Failed,
    /// It didn't finish, or couldn't be run: that says nothing of the file.
    Unfinished,
}

/// Runs `thumbnailer` on the file at `path` for a picture `side` wide.
fn make(thumbnailer: &Thumbnailer, path: &Path, source: &Source, side: u32) -> Made {
    let output = match Output::new() {
        Ok(output) => output,
        Err(err) => {
            log::warn!("no file for a thumbnailer's picture: {err}");
            return Made::Unfinished;
        }
    };
    let job = Job {
        input: path,
        uri: &source.uri,
        output: &output.0,
        size: side,
    };
    let Some(line) = command(&thumbnailer.exec, &job) else {
        log::info!("cannot run the thumbnailer {:?}", thumbnailer.exec);
        return Made::Unfinished;
    };
    let Some((program, args)) = line.split_first() else {
        return Made::Unfinished;
    };
    let mut started = Command::new(program);
    // No display, as GNOME runs thumbnailers (in a sandbox without one): they only write a
    // picture, and a video one handed a display lets GStreamer's VA-API decoders open it, which
    // can crash them (Arke's own video host did, on GNOME's Wayland with an NVIDIA card).
    started
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY");
    match run(started, TIMEOUT, false) {
        Ran::Exited { success: true, .. } => {}
        Ran::Exited { .. } => return Made::Failed,
        Ran::TimedOut => {
            log::info!("thumbnailer ran too long on {}", path.display());
            return Made::Unfinished;
        }
        Ran::NotStarted(err) => {
            log::info!("cannot start the thumbnailer {}: {err}", program.display());
            return Made::Unfinished;
        }
    }
    read_small(&output.0)
        .and_then(|bytes| fitted_png(&bytes, side))
        .map_or(Made::Failed, Made::Png)
}

/// The file a thumbnailer writes its picture into, removed when dropped. In `/tmp` itself and
/// named as GNOME names its own: Ubuntu's AppArmor profile of Evince's thumbnailer lets it write
/// there and nowhere else Arke could offer (`/tmp/.gnome_desktop_thumbnail*`). Made here first,
/// new and readable by the user alone, as GNOME did, so the thumbnailer never writes through a
/// link someone left under that name.
struct Output(PathBuf);

impl Output {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tmp = Path::new("/tmp");
        let dir = if tmp.is_dir() {
            tmp.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        // Not a name another program can tell in advance.
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = dir.join(format!(
            ".gnome_desktop_thumbnail.arke-{}-{}-{nanos}.png",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        write_new(&path, &[])?;
        Ok(Self(path))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `bytes` (what a thumbnailer wrote) as a PNG at most `side` wide, as the cache's folder for
/// that size holds them: as they are when they are one, else decoded, shrunk and written again.
fn fitted_png(bytes: &[u8], side: u32) -> Option<Vec<u8>> {
    if let Some((width, height)) = png_size(bytes)
        && width > 0
        && height > 0
        && width.max(height) <= side
    {
        return Some(bytes.to_vec());
    }
    encode_png(&decode_thumbnail(bytes, side).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        encode_png(&Thumbnail {
            width,
            height,
            rgba: vec![200; (width * height * 4) as usize],
        })
        .unwrap()
    }

    fn source() -> Source {
        Source {
            uri: "file:///home/me/Videos/a%20trip.mp4".to_owned(),
            mtime: 1_700_000_000,
            size: 1234,
        }
    }

    #[test]
    fn sizes_go_to_the_smallest_folder_that_holds_them() {
        assert_eq!(bucket(1), (128, "normal"));
        assert_eq!(bucket(128), (128, "normal"));
        assert_eq!(bucket(129), (256, "large"));
        assert_eq!(bucket(384), (512, "x-large"));
        assert_eq!(bucket(1024), (1024, "xx-large"));
        assert_eq!(bucket(4000), (1024, "xx-large"));
    }

    #[test]
    fn cache_names_are_the_md5_of_the_escaped_uri() {
        // The specification's own example.
        assert_eq!(
            cache_name("file:///home/jens/photos/me.png"),
            "c6ee772d9e49320e97ec29a7eb5b1697.png"
        );
        // Of the URI as GLib escapes it: spaces and other bytes as `%XX`.
        let uri = super::super::file_manager::file_uri(Path::new("/tmp/a b/日.mp4"));
        assert_eq!(uri, "file:///tmp/a%20b/%E6%97%A5.mp4");
        assert_eq!(cache_name(&uri), "f5f4076d6a4835c05caff094eb25211f.png");
    }

    #[test]
    fn text_written_reads_back_and_replaces_the_old() {
        let picture = png(3, 2);
        let first = with_text(
            &picture,
            &[("Thumb::URI", "file:///old"), ("Other", "kept")],
        )
        .unwrap();
        let second = with_text(
            &first,
            &[("Thumb::URI", "file:///new"), ("Software", "Arke")],
        )
        .unwrap();
        let mut text = png_text(&second);
        text.sort();
        assert_eq!(
            text,
            [
                ("Other".to_owned(), "kept".to_owned()),
                ("Software".to_owned(), "Arke".to_owned()),
                ("Thumb::URI".to_owned(), "file:///new".to_owned()),
            ]
        );
        // Still a picture, of the same size.
        assert_eq!(png_size(&second), Some((3, 2)));
        let decoded = decode_thumbnail(&second, 16).unwrap();
        assert_eq!((decoded.width, decoded.height), (3, 2));
        assert!(with_text(b"not a png", &[]).is_none());
        assert!(png_text(b"not a png").is_empty());
    }

    #[test]
    fn uncompressed_international_text_is_read() {
        let mut data = b"Thumb::URI\0\0\0\0\0file:///x".to_vec();
        let mut chunk = Vec::new();
        put_chunk(&mut chunk, *b"iTXt", &data);
        let picture = png(1, 1);
        // After the header: signature (8) + IHDR (12 + 13).
        let mut with = picture[..33].to_vec();
        with.extend_from_slice(&chunk);
        with.extend_from_slice(&picture[33..]);
        assert_eq!(
            png_text(&with),
            [("Thumb::URI".to_owned(), "file:///x".to_owned())]
        );
        // Compressed: not read.
        data[11] = 1;
        assert_eq!(itxt(&data), None);
    }

    #[test]
    fn a_picture_counts_while_its_file_is_unchanged() {
        let source = source();
        let text = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let uri = source.uri.as_str();
        assert!(is_valid(
            &text(&[("Thumb::URI", uri), ("Thumb::MTime", "1700000000")]),
            &source
        ));
        assert!(is_valid(
            &text(&[
                ("Thumb::URI", uri),
                ("Thumb::MTime", "1700000000.25"),
                ("Thumb::Size", "1234"),
            ]),
            &source
        ));
        // Changed since, another size, another file, or not said.
        assert!(!is_valid(
            &text(&[("Thumb::URI", uri), ("Thumb::MTime", "1700000001")]),
            &source
        ));
        assert!(!is_valid(
            &text(&[
                ("Thumb::URI", uri),
                ("Thumb::MTime", "1700000000"),
                ("Thumb::Size", "99"),
            ]),
            &source
        ));
        assert!(!is_valid(
            &text(&[
                ("Thumb::URI", "file:///other"),
                ("Thumb::MTime", "1700000000")
            ]),
            &source
        ));
        assert!(!is_valid(&text(&[("Thumb::URI", uri)]), &source));
    }

    #[test]
    fn the_cache_keeps_pictures_for_other_programs() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::at(dir.path().join("thumbnails"));
        let source = source();
        assert!(cache.find(&source, 100).is_none());
        cache.store("large", &source, &png(256, 144)).unwrap();
        let folder = dir.path().join("thumbnails/large");
        let file = folder.join(cache_name(&source.uri));
        assert_eq!(
            std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // No temporary file left behind.
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let text = png_text(&std::fs::read(&file).unwrap());
        assert!(text.contains(&("Software".to_owned(), "Arke".to_owned())));
        assert!(text.contains(&("Thumb::Size".to_owned(), "1234".to_owned())));
        // Found for its size and smaller ones, from the bigger folder.
        assert!(cache.find(&source, 256).is_some());
        assert!(cache.find(&source, 96).is_some());
        assert!(cache.find(&source, 400).is_none(), "nothing bigger kept");
        // Not once the file changed.
        let changed = Source {
            mtime: source.mtime + 1,
            ..source
        };
        assert!(cache.find(&changed, 256).is_none());
        assert!(cache.holds(&file));
        assert!(!cache.holds(Path::new("/home/me/Videos/a trip.mp4")));
    }

    #[test]
    fn failures_are_believed_for_the_same_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::at(dir.path().to_path_buf());
        let source = source();
        assert!(!cache.failed(&source));
        cache.store_failure(&source).unwrap();
        assert!(cache.failed(&source));
        assert!(
            dir.path()
                .join("fail/arke")
                .join(cache_name(&source.uri))
                .is_file()
        );
        let changed = Source {
            size: 1,
            ..source.clone()
        };
        assert!(!cache.failed(&changed));
        // Another program's failure isn't Arke's.
        let other = dir.path().join("fail/gnome-thumbnail-factory");
        std::fs::create_dir_all(&other).unwrap();
        let elsewhere = Source {
            uri: "file:///elsewhere".to_owned(),
            ..source
        };
        std::fs::write(other.join(cache_name(&elsewhere.uri)), png(1, 1)).unwrap();
        assert!(!cache.failed(&elsewhere));
    }

    const TOTEM: &str = "\
[Thumbnailer Entry]
TryExec=/usr/bin/totem-video-thumbnailer
Exec=/usr/bin/totem-video-thumbnailer -s %s %u %o
MimeType=video/mp4;video/x-matroska;application/ogg;
";

    #[test]
    fn thumbnailer_files_are_read() {
        let totem = parse(TOTEM).unwrap();
        assert_eq!(totem.program, "/usr/bin/totem-video-thumbnailer");
        assert_eq!(totem.exec, "/usr/bin/totem-video-thumbnailer -s %s %u %o");
        assert_eq!(
            totem.types,
            ["video/mp4", "video/x-matroska", "application/ogg"]
        );
        // Without TryExec, the program is Exec's first word, quotes undone.
        let quoted = parse(
            "[Thumbnailer Entry]\nExec=\"/opt/my thumbs/run\" -i %i -o %o\nMimeType=image/x-a\n",
        )
        .unwrap();
        assert_eq!(quoted.program, "/opt/my thumbs/run");
        // Another section's keys, a missing type or command: none.
        assert!(parse("[Desktop Entry]\nExec=a %i %o\nMimeType=image/png;\n").is_none());
        assert!(parse("[Thumbnailer Entry]\nExec=a %i %o\nMimeType=\n").is_none());
        assert!(parse("[Thumbnailer Entry]\nMimeType=image/png;\n").is_none());
    }

    #[test]
    fn codes_are_filled_in_within_their_words() {
        let job = Job {
            input: Path::new("/home/me/my clip's.mp4"),
            uri: "file:///home/me/my%20clip's.mp4",
            output: Path::new("/tmp/out dir/t.png"),
            size: 256,
        };
        let words = |line: Vec<OsString>| -> Vec<String> {
            line.into_iter().map(|w| w.into_string().unwrap()).collect()
        };
        assert_eq!(
            words(command("totem -s %s %u %o", &job).unwrap()),
            [
                "totem",
                "-s",
                "256",
                "file:///home/me/my%20clip's.mp4",
                "/tmp/out dir/t.png"
            ]
        );
        assert_eq!(
            words(command("ffmpegthumbnailer -i %i -o %o -s %s -f", &job).unwrap()),
            [
                "ffmpegthumbnailer",
                "-i",
                "/home/me/my clip's.mp4",
                "-o",
                "/tmp/out dir/t.png",
                "-s",
                "256",
                "-f"
            ]
        );
        // Quotes group, codes inside a word and `%%` stay within it.
        assert_eq!(
            words(command("'my tool' --in=%i \"--size %s\" 100%% %o", &job).unwrap()),
            [
                "my tool",
                "--in=/home/me/my clip's.mp4",
                "--size 256",
                "100%",
                "/tmp/out dir/t.png"
            ]
        );
        // An unknown code, an open quote, no file or no output: not run.
        assert!(command("tool %x %i %o", &job).is_none());
        assert!(command("tool \"%i %o", &job).is_none());
        assert!(command("tool -s %s %o", &job).is_none());
        assert!(command("tool %u", &job).is_none());
    }

    #[test]
    fn the_nearest_type_finds_the_most_important_thumbnailer() {
        let home = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        let write = |dir: &Path, name: &str, text: &str| {
            std::fs::create_dir_all(dir.join("thumbnailers")).unwrap();
            std::fs::write(dir.join("thumbnailers").join(name), text).unwrap();
        };
        write(system.path(), "totem.thumbnailer", TOTEM);
        write(
            system.path(),
            "evince.thumbnailer",
            "[Thumbnailer Entry]\nTryExec=evince-thumbnailer\n\
             Exec=evince-thumbnailer -s %s %u %o\nMimeType=application/pdf;\n",
        );
        write(
            system.path(),
            "missing.thumbnailer",
            "[Thumbnailer Entry]\nTryExec=not-installed\nExec=x %i %o\nMimeType=text/plain;\n",
        );
        // The user's own evince.thumbnailer hides the system's.
        write(
            home.path(),
            "evince.thumbnailer",
            "[Thumbnailer Entry]\nTryExec=papers-thumbnailer\n\
             Exec=papers-thumbnailer -s %s %u %o\nMimeType=application/pdf;\n",
        );
        let all = Thumbnailers::read(
            &[home.path().to_path_buf(), system.path().to_path_buf()],
            |program| program != "not-installed",
        );
        let lineage =
            |types: &[&str]| -> Vec<String> { types.iter().map(|t| (*t).to_owned()).collect() };
        let pdf = all.for_types(&lineage(&["application/pdf"])).unwrap();
        assert_eq!(pdf.program, "papers-thumbnailer");
        // A kind of Ogg falls back to its parent's.
        let ogv = all
            .for_types(&lineage(&["video/ogg", "application/ogg"]))
            .unwrap();
        assert_eq!(ogv.program, "/usr/bin/totem-video-thumbnailer");
        // Not installed, or only bytes in common: none.
        assert!(
            all.for_types(&lineage(&["text/plain", mime::OCTET_STREAM]))
                .is_none()
        );
    }

    /// Arke's video host thumbnails videos no desktop thumbnailer is installed for: its path is
    /// one word, whatever it holds, and a desktop thumbnailer for the type comes first.
    #[test]
    fn the_video_host_thumbnails_videos_last() {
        let host = video_host_thumbnailer(Path::new("/opt/my apps/100%/arke-video-host")).unwrap();
        let job = Job {
            input: Path::new("/v/a clip.mkv"),
            uri: "file:///v/a%20clip.mkv",
            output: Path::new("/tmp/t.png"),
            size: 128,
        };
        let line: Vec<String> = command(&host.exec, &job)
            .unwrap()
            .into_iter()
            .map(|w| w.into_string().unwrap())
            .collect();
        assert_eq!(
            line,
            [
                "/opt/my apps/100%/arke-video-host",
                "--thumbnail",
                "/v/a clip.mkv",
                "/tmp/t.png",
                "128"
            ]
        );
        assert!(video_host_thumbnailer(Path::new("/opt/it's/arke-video-host")).is_none());
        let totem = parse(TOTEM).unwrap();
        let all = Thumbnailers(vec![totem.clone(), host.clone()]);
        let lineage = |t: &str| vec![t.to_owned()];
        assert_eq!(all.for_types(&lineage("video/x-matroska")), Some(&totem));
        assert_eq!(all.for_types(&lineage("video/webm")), Some(&host));
        assert_eq!(all.for_types(&lineage("image/png")), None);
    }

    #[test]
    fn big_output_is_shrunk_to_its_folder() {
        let small = png(100, 50);
        assert_eq!(fitted_png(&small, 128).unwrap(), small);
        let big = fitted_png(&png(400, 200), 128).unwrap();
        assert_eq!(png_size(&big), Some((128, 64)));
        assert!(fitted_png(b"garbage", 128).is_none());
    }

    #[test]
    fn programs_past_their_time_are_ended() {
        let mut echo = Command::new("sh");
        echo.args(["-c", "printf hello"]);
        match run(echo, TIMEOUT, true) {
            Ran::Exited { success, stdout } => {
                assert!(success);
                assert_eq!(stdout, b"hello");
            }
            other => panic!("{other:?}"),
        }
        let mut slow = Command::new("sh");
        slow.args(["-c", "sleep 5"]);
        let started = Instant::now();
        assert!(matches!(
            run(slow, Duration::from_millis(100), false),
            Ran::TimedOut
        ));
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(matches!(
            run(
                Command::new("/no/such/program"),
                Duration::from_secs(1),
                false
            ),
            Ran::NotStarted(_)
        ));
    }
}
