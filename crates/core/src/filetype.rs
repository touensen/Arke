// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Classifies files by extension: which theme icon to use, whether to ask the system
//! for an icon, whether a thumbnail is possible. A `.ts` file and a file without an extension are
//! told by their first bytes when they are previewed ([`sniffed_kind`]).
//!
//! Third-party shell extensions are never loaded. Icons come from the built-in theme
//! (extension only); only `.exe`, `.lnk` and `.ico`, whose icon is their content, ask the system
//! about the file, and types the theme doesn't know ask it about the type ([`wants_type_icon`]).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use parking_lot::Mutex;

use crate::entry::{Entry, EntryKind};
use crate::file_look::Look;
use crate::fs::Fs;
use crate::recent::Recent;

/// Coarse file category for icons, thumbnails and the type column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// Folder, or link to a folder.
    Folder,
    /// Raster or vector image, including camera RAW and PSD.
    Image,
    /// Video container.
    Video,
    /// Audio file.
    Audio,
    /// Compressed archive (not all are extractable; see [`crate::archive`]).
    Archive,
    /// Source code, markup or config file.
    Code,
    /// Plain or lightly formatted text.
    Text,
    /// PDF document.
    Pdf,
    /// Word processor document.
    Document,
    /// Spreadsheet.
    Spreadsheet,
    /// Slide deck.
    Presentation,
    /// Program, installer or library.
    Executable,
    /// `.lnk` or `.url` shortcut.
    Shortcut,
    /// Font file.
    Font,
    /// Disk or virtual drive image.
    DiskImage,
    /// Unknown extension.
    Other,
}

/// Category of an entry: [`FileKind::Folder`] for folder-like entries, else by extension.
pub fn file_kind(entry: &Entry) -> FileKind {
    if matches!(
        entry.kind,
        EntryKind::Dir | EntryKind::Link { is_dir: true }
    ) {
        return FileKind::Folder;
    }
    named_kind(entry)
}

/// Kind of a file by its name: the Go module files by their exact name (their `.mod` is also a
/// camcorder's video format, #1607), else by extension.
fn named_kind(entry: &Entry) -> FileKind {
    if is_go_module_file(&entry.name) {
        FileKind::Code
    } else {
        kind_for_extension(entry.extension())
    }
}

/// Whether `name` is one of the Go tool's text files, `go.mod`, `go.sum`, `go.work` or
/// `go.work.sum`, which Windows files under a video type or none (any case, as on Windows).
pub fn is_go_module_file(name: &str) -> bool {
    ["go.mod", "go.sum", "go.work", "go.work.sum"]
        .iter()
        .any(|go| name.eq_ignore_ascii_case(go))
}

/// Whether a folder holding `entries` is mostly pictures and videos (#916), as File Explorer
/// decides a folder is a Pictures or Videos folder: more than half of its items, and at least
/// five (in a folder of a few items one way or the other says little, and a view that changes
/// for them surprises more than it helps). Decided from a listing already in hand, never by
/// reading the folder again; a big one is judged by an even sample of a few thousand items.
pub fn mostly_media(entries: &[Entry]) -> bool {
    const SAMPLE: usize = 4096;
    const MIN: usize = 5;
    if entries.len() < MIN {
        return false;
    }
    let step = entries.len().div_ceil(SAMPLE).max(1);
    let (mut seen, mut media) = (0usize, 0usize);
    for entry in entries.iter().step_by(step) {
        seen += 1;
        if matches!(file_kind(entry), FileKind::Image | FileKind::Video) {
            media += 1;
        }
    }
    media >= MIN && media * 2 > seen
}

/// Category for a lowercase extension without the dot.
pub fn kind_for_extension(ext: &str) -> FileKind {
    match ext {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico"
        | "cur" | "svg" | "heic" | "heif" | "avif" | "jxl" | "psd" => FileKind::Image,
        // Camera raw files (#333), shown by the preview they carry.
        ext if crate::raw::is_raw_extension(ext) => FileKind::Image,
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" => {
            FileKind::Video
        }
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" => FileKind::Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" => {
            FileKind::Archive
        }
        "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "go" | "py" | "rb"
        | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "vue" | "svelte" | "html" | "htm"
        | "css" | "scss" | "less" | "json" | "jsonc" | "toml" | "yaml" | "yml" | "xml" | "sql"
        | "sh" | "bash" | "ps1" | "psm1" | "bat" | "cmd" | "lua" | "php" | "swift" | "dart"
        | "zig" | "proto" | "graphql" | "ini" | "cfg" | "conf" | "lock" => FileKind::Code,
        ext if is_program_code(ext) => FileKind::Code,
        "txt" | "log" | "md" | "markdown" | "rst" | "csv" | "tsv" | "rtf" | "nfo" => FileKind::Text,
        "pdf" => FileKind::Pdf,
        "doc" | "docx" | "odt" | "pages" => FileKind::Document,
        "xls" | "xlsx" | "xlsm" | "ods" | "numbers" => FileKind::Spreadsheet,
        "ppt" | "pptx" | "odp" | "key" => FileKind::Presentation,
        "exe" | "msi" | "dll" | "sys" | "com" | "appx" | "msix" => FileKind::Executable,
        "lnk" | "url" => FileKind::Shortcut,
        "ttf" | "otf" | "woff" | "woff2" | "ttc" => FileKind::Font,
        "iso" | "img" | "vhd" | "vhdx" | "dmg" => FileKind::DiskImage,
        _ => FileKind::Other,
    }
}

/// Source, project, build and script files that are [`FileKind::Code`] to the type filter, the
/// preview and the sizes by type (#2969), while their icon and thumbnail are still those of a type
/// Arke has no picture for: their program's ([`wants_type_icon`], [`can_handler_thumbnail`]).
/// `.mts` is not one of them: it is also a camcorder's video.
pub(crate) fn is_program_code(ext: &str) -> bool {
    matches!(
        ext,
        "ipynb"
            | "pyw"
            | "pyi"
            | "kts"
            | "cxx"
            | "hxx"
            | "hh"
            | "m"
            | "mm"
            | "asm"
            | "s"
            | "vb"
            | "vbs"
            | "fs"
            | "ahk"
            | "au3"
            | "pl"
            | "pm"
            | "r"
            | "jl"
            | "awk"
            | "scala"
            | "groovy"
            | "gradle"
            | "clj"
            | "ex"
            | "exs"
            | "erl"
            | "hs"
            | "ml"
            | "elm"
            | "nim"
            | "cts"
            | "astro"
            | "sass"
            | "styl"
            | "cshtml"
            | "razor"
            | "aspx"
            | "jsp"
            | "erb"
            | "xaml"
            | "resx"
            | "plist"
            | "json5"
            | "tex"
            | "bib"
            | "csproj"
            | "vbproj"
            | "fsproj"
            | "vcxproj"
            | "sln"
            | "slnx"
            | "props"
            | "targets"
            | "tf"
            | "hcl"
            | "nix"
            | "cmake"
            | "mk"
            | "dockerfile"
            | "zsh"
            | "fish"
            | "psd1"
            | "reg"
            | "properties"
            | "env"
            | "editorconfig"
    )
}

/// Longest extension [`ext_lowercase`] keeps. The ones [`kind_for_extension`] and
/// [`crate::dirsize::Category::of_extension`] know are at most 12 bytes.
pub(crate) const EXT_MAX: usize = 16;

/// `ext` in ASCII lowercase, written into `buf` instead of a new `String`: searches with a
/// `type:` filter and indexed size counts do this once per item. An extension longer than
/// [`EXT_MAX`] comes back empty, which is of no known kind either.
pub(crate) fn ext_lowercase<'a>(ext: &str, buf: &'a mut [u8; EXT_MAX]) -> &'a str {
    let Some(out) = buf.get_mut(..ext.len()) else {
        return "";
    };
    out.copy_from_slice(ext.as_bytes());
    out.make_ascii_lowercase();
    // Lowercasing ASCII bytes keeps UTF-8 valid, so this never falls back.
    std::str::from_utf8(out).unwrap_or("")
}

/// Only these ask the system for an icon (for apps, shortcuts and icon files the icon is the
/// content).
pub fn wants_system_icon(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && has_own_icon(entry.extension())
        && entry.extension() != "url"
}

/// Whether files with the extension `ext` (lowercase) have icons of their own, by their name
/// alone: what is known of a favorite. The entries' [`wants_system_icon`] and [`wants_url_icon`]
/// know more.
pub fn has_own_icon(ext: &str) -> bool {
    matches!(ext, "exe" | "lnk" | "ico" | "url")
}

/// Internet shortcuts (`.url`), which may name an icon of their own (`IconFile` in the file,
/// [`crate::url_shortcut`]). Their icon is read from the file, so not for a cloud placeholder.
pub fn wants_url_icon(entry: &Entry) -> bool {
    entry.kind == EntryKind::File && !entry.is_cloud_placeholder() && entry.extension() == "url"
}

/// Files of a type the icon set has no picture for ([`Look::of_extension`]), and professional
/// formats people tell by their program's icon (CAD, 3D), get the icon Windows has for the type,
/// from the program registered for it, as in File Explorer. Looked up by extension only, so it
/// reads nothing (cloud placeholders and network files included). Where no program is
/// registered, Arke's own picture shows, with the extension on it.
pub fn wants_type_icon(entry: &Entry) -> bool {
    is_other_type(entry) && Look::of_extension(entry.extension()).is_none_or(|l| l.system_first)
}

/// A file of a type in none of the known kinds, or code that keeps its program's look
/// ([`is_program_code`]).
fn is_other_type(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.extension().is_empty()
        && !wants_system_icon(entry)
        && (named_kind(entry) == FileKind::Other || is_program_code(entry.extension()))
}

/// Whether the list never shows this file's extension, whatever "Show file extensions" says:
/// shortcuts (`.lnk`, `.url`), which Windows marks `NeverShowExt`, so File Explorer shows them
/// by name alone (#889). Their rename box holds the name alone too.
pub fn never_shows_extension(entry: &Entry) -> bool {
    !entry.is_dir_like() && kind_for_extension(entry.extension()) == FileKind::Shortcut
}

/// `name`, a file's, without its extension if that is one never shown
/// ([`never_shows_extension`]).
pub fn without_shortcut_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && kind_for_extension(&ext.to_lowercase()) == FileKind::Shortcut =>
        {
            stem
        }
        _ => name,
    }
}

/// Whether a type's registered `DefaultIcon` is the file itself (`%1`, possibly quoted): every
/// file has its own icon, so the one Windows gives for the extension alone is the blank document
/// and the icon has to be asked for per file, as for `.ico`.
pub fn default_icon_is_the_file(default_icon: &str) -> bool {
    default_icon.trim().trim_matches('"') == "%1"
}

/// Size limit for thumbnail sources. Larger images take too long and too much memory to
/// decode, so they get the type icon.
pub const MAX_THUMBNAIL_SOURCE: u64 = 64 * 1024 * 1024;

/// Videos get Windows' thumbnail (a frame), asked for in a separate process. Not cloud
/// placeholders: making one reads the file, which would download it.
pub fn can_video_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && kind_for_extension(entry.extension()) == FileKind::Video
}

/// Office documents (Word, Excel, PowerPoint and the like) get Windows' thumbnail, as File
/// Explorer shows it: the picture the document carries, or one the installed office suite's
/// thumbnail provider draws. Without one they keep their icon. Not cloud placeholders: making one
/// reads the file.
pub fn can_office_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && matches!(
            kind_for_extension(entry.extension()),
            FileKind::Document | FileKind::Spreadsheet | FileKind::Presentation
        )
}

/// A file of a type the theme has no icon for may still have a thumbnail: Windows (or a program
/// installed on it) registers a thumbnail provider for many types, such as macro-enabled Office
/// documents and Visio drawings. Fonts too, though the theme has an icon for them: File Explorer
/// shows a font's own letters (#777). Whether one is registered for the extension is looked up
/// in the background (`media::has_thumbnail_handler`); this is the part that needs no lookup. Not
/// cloud placeholders: making a thumbnail reads the file.
pub fn can_handler_thumbnail(entry: &Entry) -> bool {
    let font =
        entry.kind == EntryKind::File && kind_for_extension(entry.extension()) == FileKind::Font;
    (is_other_type(entry) || font) && !entry.is_cloud_placeholder() && entry.size > 0
}

/// MPEG transport stream packets are this long; each starts with [`TS_SYNC`].
const TS_PACKET: usize = 188;
/// The sync byte that starts every transport stream packet.
const TS_SYNC: u8 = 0x47;
/// Bytes read to tell a transport stream: the start of the first three packets.
pub const TS_SNIFF: u64 = (2 * TS_PACKET + 1) as u64;

/// A `.ts` file may be TypeScript source or a video (an MPEG transport stream, as TV recorders
/// and screen recorders save): only its first bytes tell ([`is_transport_stream`]). Like
/// [`can_video_thumbnail`], never an online-only file. Big enough to hold three packets' starts.
pub fn maybe_transport_stream(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size >= TS_SNIFF
        && entry.extension() == "ts"
}

/// Whether a file's first [`TS_SNIFF`] bytes are an MPEG transport stream's: the sync byte at the
/// start of the first three packets (TypeScript source would need a `G` at exactly those three
/// places).
pub fn is_transport_stream(head: &[u8]) -> bool {
    head.len() >= TS_SNIFF as usize && (0..3).all(|packet| head[packet * TS_PACKET] == TS_SYNC)
}

/// A file without an extension (`README`, `Makefile`, `.bashrc`, a script, a download saved
/// without one, common on Linux) has no kind by its name: only its first bytes tell
/// ([`kind_of_content`]). Like [`maybe_transport_stream`], never an online-only file.
pub fn maybe_untyped(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.extension().is_empty()
}

/// A `.mod` file that isn't a Go module file may be a camcorder's video (an MPEG program stream)
/// or a text file: only its first bytes tell (#1607). Like [`maybe_untyped`], never an online-only
/// file.
pub fn maybe_mod(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.extension() == "mod"
        && !is_go_module_file(&entry.name)
}

/// Bytes read to tell a file's kind by its content: enough for [`is_transport_stream`], and for
/// [`kind_of_content`] to see that text goes on as text.
pub const CONTENT_SNIFF: u64 = 512;

/// The kind a file's first bytes show, for one without an extension: the signatures of the
/// pictures, documents, videos and sounds the preview shows, a program, a script (`#!`), else text
/// when nothing in them is a control character, else [`FileKind::Other`].
pub fn kind_of_content(head: &[u8]) -> FileKind {
    let at = |offset: usize, magic: &[u8]| head.get(offset..offset + magic.len()) == Some(magic);
    let riff = |form: &[u8]| at(0, b"RIFF") && at(8, form);
    if at(0, b"\x89PNG\r\n\x1a\n")
        || at(0, b"\xff\xd8\xff")
        || at(0, b"GIF87a")
        || at(0, b"GIF89a")
        || riff(b"WEBP")
        || at(0, b"II*\0")
        || at(0, b"MM\0*")
        || (at(0, b"BM") && at(6, b"\0\0\0\0"))
    {
        return FileKind::Image;
    }
    // JPEG XL's container; a bare codestream starts with two bytes, too few to tell it from text.
    if at(0, b"\0\0\0\x0cJXL \r\n\x87\n") {
        return FileKind::Image;
    }
    if at(0, b"%PDF-") {
        return FileKind::Pdf;
    }
    // ISO media (MP4, QuickTime, HEIF/AVIF, M4A): the brand after `ftyp` tells which.
    if at(4, b"ftyp") {
        return match head.get(8..12) {
            Some(b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"avis") => FileKind::Image,
            Some(b"M4A " | b"M4B ") => FileKind::Audio,
            _ => FileKind::Video,
        };
    }
    if at(0, b"\x1a\x45\xdf\xa3")
        || riff(b"AVI ")
        || at(0, b"\0\0\x01\xba")
        || is_transport_stream(head)
    {
        return FileKind::Video;
    }
    if at(0, b"OggS") {
        let theora = head.windows(7).any(|w| w == b"\x80theora");
        return if theora {
            FileKind::Video
        } else {
            FileKind::Audio
        };
    }
    if at(0, b"ID3") || at(0, b"fLaC") || riff(b"WAVE") || (at(0, b"FORM") && at(8, b"AIFF")) {
        return FileKind::Audio;
    }
    if at(0, b"\x7fELF") {
        return FileKind::Executable;
    }
    if at(0, b"#!") {
        return FileKind::Code;
    }
    let text = |b: &u8| is_text_unit((*b).into());
    if (!head.is_empty() && head.iter().all(text)) || is_utf16_text(head) {
        FileKind::Text
    } else {
        FileKind::Other
    }
}

/// Whether `unit`, a character or a part of one, may be in a text: not a control character, other
/// than the ones that lay text out and the one that starts a terminal's colors.
pub const fn is_text_unit(unit: u32) -> bool {
    unit >= 0x20 || matches!(unit, 0x09 | 0x0a | 0x0d | 0x0c | 0x1b)
}

/// UTF-16 with its byte order mark, as Notepad and older Windows tools save it.
fn is_utf16_text(head: &[u8]) -> bool {
    let texts = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let (units, _) = rest.as_chunks::<2>();
        !units.is_empty() && units.iter().all(|pair| is_text_unit(unit(*pair).into()))
    };
    match head {
        [0xff, 0xfe, rest @ ..] => texts(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => texts(rest, u16::from_be_bytes),
        _ => false,
    }
}

/// A file as listed: path, modified time, size. A file saved again is looked at again.
type SeenKey = (PathBuf, Option<SystemTime>, u64);
/// Files whose kind their content told ([`sniffed_kind`]): `.ts` files and files without an
/// extension.
static SEEN: LazyLock<Mutex<Recent<SeenKey, FileKind>>> =
    LazyLock::new(|| Mutex::new(Recent::new(2048)));

fn seen_key(path: &Path, entry: &Entry) -> SeenKey {
    (path.to_path_buf(), entry.modified, entry.size)
}

/// The file's kind, reading the first bytes of a `.ts` file to tell a recording (D703) and of a
/// file without an extension ([`maybe_untyped`]); other files by extension, as [`file_kind`].
/// Remembered for [`known_kind`]. Background threads only.
pub fn sniffed_kind(fs: &dyn Fs, path: &Path, entry: &Entry) -> FileKind {
    let stream = maybe_transport_stream(entry);
    let module = maybe_mod(entry);
    if !stream && !module && !maybe_untyped(entry) {
        return file_kind(entry);
    }
    let key = seen_key(path, entry);
    let seen = SEEN.lock().get(&key).copied();
    seen.unwrap_or_else(|| {
        let head = fs.read_head(path, CONTENT_SNIFF).unwrap_or_default();
        let kind = if module {
            // Video or text; whatever else it holds stays of no known kind.
            match kind_of_content(&head) {
                found @ (FileKind::Video | FileKind::Text | FileKind::Code) => found,
                _ => file_kind(entry),
            }
        } else if !stream {
            kind_of_content(&head)
        } else if is_transport_stream(&head) {
            FileKind::Video
        } else {
            file_kind(entry)
        };
        remember_kind(key, kind);
        kind
    })
}

fn remember_kind(key: SeenKey, kind: FileKind) {
    SEEN.lock().insert(key, kind);
}

/// [`sniffed_kind`] for the preview, which also looks into a file of a type Arke has no kind for
/// (`.ahk`, `.csproj`, a program's own; #1037): its content says whether it is text or something
/// else Arke shows. The list doesn't, whose icons go by the type. Background threads only.
pub fn preview_kind(fs: &dyn Fs, path: &Path, entry: &Entry) -> FileKind {
    if !is_unknown_type(entry) {
        return sniffed_kind(fs, path, entry);
    }
    let key = seen_key(path, entry);
    let seen = SEEN.lock().get(&key).copied();
    seen.unwrap_or_else(|| {
        let head = fs.read_head(path, CONTENT_SNIFF).unwrap_or_default();
        let kind = kind_of_content(&head);
        remember_kind(key, kind);
        kind
    })
}

/// A file of a type Arke has no kind for, whose content may tell. Like [`maybe_untyped`], never an
/// online-only file.
pub fn is_unknown_type(entry: &Entry) -> bool {
    is_other_type(entry) && !entry.is_cloud_placeholder() && entry.size > 0
}

/// The file's kind as far as it is known without reading it: what [`sniffed_kind`] or
/// [`preview_kind`] found once it has looked (the file's thumbnail or preview was loaded): a `.ts`
/// file is a video or code, a file without an extension a picture, text...; else by extension.
/// Safe on the UI thread.
pub fn known_kind(path: &Path, entry: &Entry) -> FileKind {
    if !maybe_transport_stream(entry)
        && !maybe_mod(entry)
        && !maybe_untyped(entry)
        && !is_unknown_type(entry)
    {
        return file_kind(entry);
    }
    let seen = SEEN.lock().get(&seen_key(path, entry)).copied();
    seen.unwrap_or_else(|| file_kind(entry))
}

/// Audio files get the cover art they hold as their thumbnail, from Windows like a video's frame
/// (in the same separate process); one without cover art keeps its icon. Not cloud placeholders:
/// reading the cover would download the file.
pub fn can_audio_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && kind_for_extension(entry.extension()) == FileKind::Audio
}

/// A design file that carries a picture of itself (#365), read by `arke_core::design` without
/// asking Windows' thumbnail handlers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DesignFile {
    /// Photoshop (`.psd`, `.psb`): the thumbnail among its image resources.
    Photoshop,
    /// Illustrator (`.ai`): the thumbnail in its XMP metadata.
    Illustrator,
    /// EPUB book (`.epub`): its cover image, named in the package file (#748).
    Epub,
}

/// Which design file a lowercase extension is, if it is one that carries a thumbnail.
pub fn design_file(ext: &str) -> Option<DesignFile> {
    match ext {
        "psd" | "psb" => Some(DesignFile::Photoshop),
        "ai" => Some(DesignFile::Illustrator),
        "epub" => Some(DesignFile::Epub),
        _ => None,
    }
}

/// Design files get the thumbnail they carry: only the part of the file that holds it is read, so
/// there is no size limit. Not cloud placeholders: reading would download the file.
pub fn can_design_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && design_file(entry.extension()).is_some()
}

/// Largest PDF whose first page is rendered as a thumbnail. Windows' renderer reads the page tree
/// and the first page only, but a huge scan still takes long to open, so it keeps its type icon.
pub const MAX_PDF_THUMBNAIL_SOURCE: u64 = 256 * 1024 * 1024;

/// PDFs get their first page as the thumbnail, rendered by Windows. Not cloud placeholders:
/// rendering reads the file, which would download it.
pub fn can_pdf_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_PDF_THUMBNAIL_SOURCE
        && entry.extension() == "pdf"
}

/// Largest image or PDF Windows is asked to make a thumbnail of when it is over
/// [`MAX_THUMBNAIL_SOURCE`] (#824) or [`MAX_PDF_THUMBNAIL_SOURCE`] (#751); beyond this the file
/// keeps its icon.
pub const MAX_OVERSIZED_SOURCE: u64 = 1024 * 1024 * 1024;

/// An image or PDF too big for Arke to make a thumbnail of itself gets Windows' thumbnail, as File
/// Explorer shows it, made in the thumbnail host like a video's. Not cloud placeholders: making
/// one reads the file.
pub fn can_oversized_thumbnail(entry: &Entry) -> bool {
    let over = if entry.extension() == "pdf" {
        entry.size > MAX_PDF_THUMBNAIL_SOURCE
    } else {
        entry.size > MAX_THUMBNAIL_SOURCE && is_decodable_image_extension(entry.extension())
    };
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && over
        && entry.size <= MAX_OVERSIZED_SOURCE
}

/// A photo or video on a phone may have a small picture the phone made of it (#1009), which is
/// asked for instead of reading the file.
pub fn can_device_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && entry.size > 0
        && matches!(
            kind_for_extension(entry.extension()),
            FileKind::Image | FileKind::Video
        )
}

fn is_decodable_image_extension(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "tif" | "tiff"
    )
}

/// Whether `ext` (lowercase, no dot) is a picture format Arke has no decoder for, so only Windows
/// can make its thumbnail and preview: through the provider registered for it (the Store's image
/// extensions, or a program that installs one), as File Explorer does (#1392). JPEG XL is one of
/// them (#1657), whose size Arke does read from the file's start ([`is_jxl_extension`]).
pub fn is_shell_image_extension(ext: &str) -> bool {
    matches!(ext, "heic" | "heif" | "avif") || is_jxl_extension(ext)
}

/// Whether `ext` (lowercase, no dot) is JPEG XL, whose pixel size `arke_core::photo_header` reads
/// from the codestream's header though Arke can't decode the picture (#1661).
pub fn is_jxl_extension(ext: &str) -> bool {
    ext == "jxl"
}

/// A picture Arke can't decode (see [`is_shell_image_extension`]) gets Windows' thumbnail, made in
/// the thumbnail host like a video's; with no provider registered it keeps its icon. Not cloud
/// placeholders: making one reads the file. The limit is the one for oversized pictures.
pub fn can_shell_image_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_OVERSIZED_SOURCE
        && is_shell_image_extension(entry.extension())
}

/// An archive may have a thumbnail too (the cover of a comic or the first picture in it), from a
/// program's provider (#1339). Whether one is registered for its type is looked up in the
/// background (`media::has_thumbnail_handler`); this is the part that needs no lookup. Not cloud
/// placeholders: making one reads the file. Not empty or beyond [`MAX_OVERSIZED_SOURCE`].
pub fn can_shell_archive_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_OVERSIZED_SOURCE
        && kind_for_extension(entry.extension()) == FileKind::Archive
}

/// A camera's raw file (#333): its thumbnail and preview are the JPEG it carries, or the small
/// uncompressed picture a converted DNG has instead (#2980; [`crate::raw`]), read without a raw decoder. Only the parts holding it are read, so there is
/// no size limit; never a cloud placeholder, which reading would download.
pub fn can_raw_thumbnail(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && crate::raw::is_raw_extension(entry.extension())
}

/// Pictures whose size and day the photo wall reads from their header (#289): the formats Arke
/// decodes, camera raw files and JPEG XL (#1661). Only a few small reads at the start, whatever
/// the size; never a cloud placeholder.
pub fn can_read_photo_header(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && (is_decodable_image_extension(entry.extension())
            || crate::raw::is_raw_extension(entry.extension())
            || is_jxl_extension(entry.extension()))
}

/// Whether `entry` is a video or audio file whose length or bitrate is worth asking the system
/// for (the Length and Bitrate columns): a file here, not a cloud placeholder (reading it would download it) and not
/// empty.
pub fn can_read_media_length(entry: &Entry) -> bool {
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && matches!(file_kind(entry), FileKind::Video | FileKind::Audio)
}

/// Whether `entry` is of a kind that carries a version (a program, library, driver, screen saver):
/// a file here, not a cloud placeholder (reading it would download it) and not empty.
pub fn can_read_version(entry: &Entry) -> bool {
    const KINDS: [&str; 9] = ["exe", "dll", "sys", "ocx", "cpl", "scr", "drv", "ax", "mui"];
    entry.kind == EntryKind::File
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && KINDS.contains(&entry.extension())
}

/// An SVG is text; one bigger than this is mostly an embedded picture or a hostile file, so it
/// gets the type icon.
pub const MAX_SVG_SOURCE: u64 = 8 * 1024 * 1024;

/// Whether `ext` (lowercase, no dot) is SVG, which the app draws as vectors instead of decoding.
pub fn is_svg_extension(ext: &str) -> bool {
    ext == "svg"
}

/// Formats we can draw for thumbnails in Rust. `.ico` is decoded too, as the picture it holds
/// (#1377), where thumbnails are shown; `wants_system_icon` still gives it its icon in views
/// without them. `.cur` has the layout of `.ico` apart from its type field, and SVG is drawn by
/// the app.
pub fn can_thumbnail(entry: &Entry) -> bool {
    let ext = entry.extension();
    entry.kind == EntryKind::File
        // Thumbnailing cloud placeholders would download every photo in the folder.
        && !entry.is_cloud_placeholder()
        && entry.size > 0
        && entry.size <= MAX_THUMBNAIL_SOURCE
        && (is_decodable_image_extension(ext)
            || ext == "cur"
            || ext == "ico"
            || (is_svg_extension(ext) && entry.size <= MAX_SVG_SOURCE))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `DefaultIcon` of `%1` (quoted or not) means the file holds its own icon.
    #[test]
    fn default_icon_of_the_file_itself() {
        assert!(default_icon_is_the_file("%1"));
        assert!(default_icon_is_the_file("\"%1\""));
        assert!(default_icon_is_the_file(" \"%1\" "));
        assert!(!default_icon_is_the_file(r"C:\cad\acad.exe,3"));
        assert!(!default_icon_is_the_file(r#""C:\cad\%1.exe""#));
        assert!(!default_icon_is_the_file(""));
    }

    #[test]
    fn lowercases_extensions_without_allocating() {
        let mut buf = [0; EXT_MAX];
        assert_eq!(ext_lowercase("JPG", &mut buf), "jpg");
        assert_eq!(ext_lowercase("Markdown", &mut buf), "markdown");
        assert_eq!(ext_lowercase("", &mut buf), "");
        assert_eq!(
            ext_lowercase("\u{c9}T\u{c9}", &mut buf),
            "\u{c9}t\u{c9}",
            "only ASCII changes"
        );
        assert_eq!(
            ext_lowercase(&"X".repeat(EXT_MAX), &mut buf),
            "x".repeat(EXT_MAX)
        );
        assert_eq!(ext_lowercase(&"x".repeat(EXT_MAX + 1), &mut buf), "");
    }

    fn file(name: &str, size: u64) -> Entry {
        Entry::new(name, EntryKind::File, size, None, 0)
    }

    /// Shortcuts are shown by name alone, in any case; other files and folders named like one
    /// aren't (#889).
    #[test]
    fn shortcuts_never_show_their_extension() {
        assert!(never_shows_extension(&file("Steam.lnk", 1)));
        assert!(never_shows_extension(&file("Docs.URL", 1)));
        assert!(!never_shows_extension(&file("notes.txt", 1)));
        assert!(!never_shows_extension(&file("lnk", 1)));
        for (name, shown) in [
            ("Steam.lnk", "Steam"),
            ("v1.2.URL", "v1.2"),
            ("notes.txt", "notes.txt"),
            (".lnk", ".lnk"),
            ("lnk", "lnk"),
        ] {
            assert_eq!(without_shortcut_extension(name), shown);
        }
        assert!(!never_shows_extension(&Entry::new(
            "links.lnk",
            EntryKind::Dir,
            0,
            None,
            0x10
        )));
    }

    /// Camera raw files are pictures, thumbnailed from the preview they carry (#333); the photo
    /// wall reads the header of raw files and of the formats Arke decodes (#289).
    #[test]
    fn raw_files_are_pictures_with_their_own_preview() {
        for name in [
            "a.CR3", "b.nef", "c.arw", "d.dng", "e.raf", "f.rw2", "g.orf",
        ] {
            let entry = file(name, 1000);
            assert_eq!(file_kind(&entry), FileKind::Image, "{name}");
            assert!(can_raw_thumbnail(&entry), "{name}");
            assert!(can_read_photo_header(&entry), "{name}");
            assert!(!can_thumbnail(&entry), "{name}: not decoded whole");
        }
        assert!(!can_raw_thumbnail(&file("empty.cr2", 0)));
        assert!(!can_raw_thumbnail(&file("photo.jpg", 1000)));
        assert!(can_read_photo_header(&file("photo.jpg", 1000)));
        assert!(!can_read_photo_header(&file("notes.txt", 1000)));
        assert!(!can_read_photo_header(&Entry::new(
            "a.jpg",
            EntryKind::File,
            1000,
            None,
            0x40_0000
        )));
    }

    /// Office documents ask Windows for a thumbnail; not empty ones, cloud placeholders or PDFs
    /// (which Arke renders itself).
    #[test]
    fn office_documents_ask_windows() {
        assert!(can_office_thumbnail(&file("Report.DOCX", 1000)));
        assert!(can_office_thumbnail(&file("old.doc", 1000)));
        assert!(can_office_thumbnail(&file("sheet.xlsx", 1000)));
        assert!(can_office_thumbnail(&file("deck.pptx", 1000)));
        assert!(!can_office_thumbnail(&file("empty.docx", 0)));
        assert!(!can_office_thumbnail(&file("paper.pdf", 1000)));
        assert!(!can_office_thumbnail(&file("notes.txt", 1000)));
        assert!(!can_office_thumbnail(&Entry::new(
            "a.docx",
            EntryKind::File,
            1000,
            None,
            0x40_0000
        )));
    }

    /// Types the theme has no icon for may have a thumbnail provider, and so may fonts (#777);
    /// other types with their own icon, empty files, cloud placeholders and folders never ask.
    #[test]
    fn unknown_types_may_have_a_thumbnail_handler() {
        assert!(can_handler_thumbnail(&file("macro.docm", 1000)));
        assert!(can_handler_thumbnail(&file("plan.VSDX", 1000)));
        assert!(can_handler_thumbnail(&file("arial.ttf", 1000)));
        assert!(can_handler_thumbnail(&file("Inter.OTF", 1000)));
        assert!(!can_handler_thumbnail(&file("empty.ttf", 0)));
        assert!(!can_handler_thumbnail(&file("empty.docm", 0)));
        assert!(!can_handler_thumbnail(&file("report.docx", 1000)));
        assert!(!can_handler_thumbnail(&file("app.exe", 1000)));
        assert!(!can_handler_thumbnail(&file("README", 1000)));
        assert!(!can_handler_thumbnail(&Entry::new(
            "a.docm",
            EntryKind::File,
            1000,
            None,
            0x40_0000
        )));
    }

    /// `.ts` is TypeScript or a video: only big enough local files are looked at, and only a
    /// sync byte at the start of each of the first three packets makes it a video.
    #[test]
    fn transport_streams_are_told_from_typescript() {
        assert!(maybe_transport_stream(&file("Recording.TS", 10_000)));
        assert!(!maybe_transport_stream(&file("app.ts", 100)));
        assert!(!maybe_transport_stream(&file("clip.mp4", 10_000)));
        assert!(!maybe_transport_stream(&Entry::new(
            "rec.ts",
            EntryKind::File,
            10_000,
            None,
            0x40_0000
        )));

        let mut stream = vec![0xff; 3 * 188];
        for packet in 0..3 {
            stream[packet * 188] = 0x47;
        }
        assert!(is_transport_stream(&stream));
        assert!(is_transport_stream(&stream[..TS_SNIFF as usize]));
        assert!(!is_transport_stream(&stream[..TS_SNIFF as usize - 1]));
        stream[376] = 0;
        assert!(!is_transport_stream(&stream));

        let source = "import { a } from './a';\n".repeat(20);
        assert!(!is_transport_stream(source.as_bytes()));
    }

    /// A file without an extension is told by its first bytes (on Linux most scripts, READMEs and
    /// many downloads have none); one with an extension never is, whatever it holds.
    #[test]
    fn files_without_an_extension_are_told_by_their_content() {
        assert!(maybe_untyped(&file("x", 10)));
        assert!(maybe_untyped(&file(".bashrc", 10)));
        assert!(!maybe_untyped(&file("x", 0)));
        assert!(!maybe_untyped(&file("a.txt", 10)));
        assert!(!maybe_untyped(&Entry::new("x", EntryKind::Dir, 0, None, 0)));
        assert!(!maybe_untyped(&Entry::new(
            "x",
            EntryKind::File,
            10,
            None,
            0x40_0000
        )));

        let kinds = [
            (&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], FileKind::Image),
            (b"\xff\xd8\xff\xe0\0\x10JFIF", FileKind::Image),
            (b"GIF89a\x01\0", FileKind::Image),
            (b"RIFF\0\0\0\0WEBPVP8 ", FileKind::Image),
            (b"\0\0\0\x1cftypavif\0\0\0\0", FileKind::Image),
            (b"%PDF-1.7\n%\xe2\xe3", FileKind::Pdf),
            (b"\0\0\0\x20ftypisom\0\0\x02\0", FileKind::Video),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81", FileKind::Video),
            (b"\0\0\0\x20ftypM4A \0\0\0\0", FileKind::Audio),
            (b"ID3\x04\0\0\0\0\0\0", FileKind::Audio),
            (
                b"OggS\0\x02\0\0\0\0\0\0\0\0\x01\x1eOpusHead",
                FileKind::Audio,
            ),
            (
                b"OggS\0\x02\0\0\0\0\0\0\0\0\x01\x2a\x80theora",
                FileKind::Video,
            ),
            (b"\x7fELF\x02\x01\x01\0", FileKind::Executable),
            (b"#!/bin/sh\necho hi\n", FileKind::Code),
            (
                "Read me first.\n\t\u{4f60}\u{597d}\r\n".as_bytes(),
                FileKind::Text,
            ),
            (b"BM text that only starts like a bitmap", FileKind::Text),
            (b"\x1f\x8b\x08\0\0\0\0\0", FileKind::Other),
            (b"text\0with a NUL", FileKind::Other),
            (b"", FileKind::Other),
        ];
        for (head, kind) in kinds {
            assert_eq!(kind_of_content(head), kind, "{head:?}");
        }
    }

    /// What the content told is remembered per file as listed, for the UI thread: a file saved
    /// again is looked at again, and a file with an extension is never read.
    #[test]
    fn the_kind_content_told_is_remembered() {
        let fs = crate::fake::FakeFs::new();
        let dir = Path::new("/sniff");
        let png = dir.join("picture");
        let named = dir.join("named.txt");
        fs.set_content(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec());
        fs.set_content(&named, b"%PDF-1.7\n".to_vec());
        let entry = file("picture", 16);
        assert_eq!(known_kind(&png, &entry), FileKind::Other, "not read yet");
        assert_eq!(sniffed_kind(fs.as_ref(), &png, &entry), FileKind::Image);
        assert_eq!(known_kind(&png, &entry), FileKind::Image);

        fs.set_content(&png, b"plain words".to_vec());
        let saved = file("picture", 11);
        assert_eq!(known_kind(&png, &saved), FileKind::Other);
        assert_eq!(sniffed_kind(fs.as_ref(), &png, &saved), FileKind::Text);

        let entry = file("named.txt", 9);
        assert_eq!(sniffed_kind(fs.as_ref(), &named, &entry), FileKind::Text);
    }

    /// A type Arke has no kind for is told by its content where the preview reads it (#1037), and
    /// only there; one it knows never is.
    #[test]
    fn the_preview_looks_into_types_it_does_not_know() {
        let fs = crate::fake::FakeFs::new();
        let dir = Path::new("/unknown");
        let utf16: Vec<u8> = [0xfeff_u16]
            .into_iter()
            .chain("Dim a\r\n".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let cases: [(&str, Vec<u8>, FileKind); 5] = [
            ("keys.ahk9", b"^j::Send hi\r\n".to_vec(), FileKind::Text),
            ("macro.vb9", utf16, FileKind::Text),
            (
                "scan.dat9",
                b"\x89PNG\r\n\x1a\n\0\0".to_vec(),
                FileKind::Image,
            ),
            ("save.sav9", b"SAVE\x01\x02data".to_vec(), FileKind::Other),
            ("wide.sav9", vec![0xff, 0xfe, 3, 0, 1, 0], FileKind::Other),
        ];
        for (name, content, kind) in cases {
            let path = dir.join(name);
            let entry = file(name, content.len() as u64);
            fs.set_content(&path, content);
            assert_eq!(sniffed_kind(fs.as_ref(), &path, &entry), FileKind::Other);
            assert_eq!(known_kind(&path, &entry), FileKind::Other, "{name}");
            assert_eq!(preview_kind(fs.as_ref(), &path, &entry), kind, "{name}");
            assert_eq!(known_kind(&path, &entry), kind, "{name}");
        }
        let online_only = Entry::new("keys.ahk9", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!is_unknown_type(&online_only));
        assert!(!is_unknown_type(&file("a.txt", 10)) && !is_unknown_type(&file("a.exe", 10)));
    }

    /// `go.mod` and `go.sum` are text, whatever the program registered for `.mod` (a camcorder
    /// video format) says (#1607): by their exact names, never asking Windows for an icon.
    #[test]
    fn go_module_files_are_code() {
        for name in ["go.mod", "go.sum", "go.work", "go.work.sum", "GO.MOD"] {
            let entry = file(name, 100);
            assert_eq!(file_kind(&entry), FileKind::Code, "{name}");
            assert!(!wants_type_icon(&entry), "{name}");
            assert!(!can_handler_thumbnail(&entry), "{name}");
        }
        for name in ["video.mod", "mymod.sum", "go.mod.bak", "ego.mod"] {
            assert_ne!(file_kind(&file(name, 100)), FileKind::Code, "{name}");
        }
    }

    /// A `.mod` file other than a Go one is told by its first bytes, where they are read: the
    /// camcorder's MPEG program stream is a video, a text file is text (#1607).
    #[test]
    fn mod_files_are_told_by_their_content() {
        let fs = crate::fake::FakeFs::new();
        let dir = Path::new("/mods");
        let clip = dir.join("MOV001.MOD");
        let notes = dir.join("notes.mod");
        let other = dir.join("data.mod");
        fs.set_content(&clip, b"\0\0\x01\xba\x44\0\x04\0\x04\x01".to_vec());
        fs.set_content(&notes, b"module example.com/m\n\ngo 1.22\n".to_vec());
        fs.set_content(&other, b"\x1f\x8b\x08\0\0\0\0\0".to_vec());
        let kind = |path: &Path, size| {
            let name = path.file_name().unwrap().to_str().unwrap();
            sniffed_kind(fs.as_ref(), path, &file(name, size))
        };
        assert_eq!(kind(&clip, 10), FileKind::Video);
        assert_eq!(kind(&notes, 30), FileKind::Text);
        assert_eq!(kind(&other, 8), FileKind::Other);
        assert_eq!(
            known_kind(&clip, &file("MOV001.MOD", 10)),
            FileKind::Video,
            "remembered for the UI thread"
        );
    }

    /// OneDrive online-only files: no thumbnail and no system icon (both read the content,
    /// which triggers a download).
    #[test]
    fn cloud_placeholders_are_never_read() {
        let online_only = Entry::new("a.jpg", EntryKind::File, 1000, None, 0x40_0000);
        assert!(online_only.is_cloud_placeholder());
        assert!(!can_thumbnail(&online_only));
        let exe = Entry::new("setup.exe", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!wants_system_icon(&exe));
        // Once downloaded (no recall attribute) it is handled normally.
        let local = Entry::new("a.jpg", EntryKind::File, 1000, None, 0);
        assert!(can_thumbnail(&local));
    }

    /// Videos with content get a frame; not other files, empty ones or cloud placeholders (the
    /// frame would download the video).
    #[test]
    fn videos_get_a_frame_unless_online_only() {
        assert!(can_video_thumbnail(&file("Trip.MP4", 1000)));
        assert!(can_video_thumbnail(&file("clip.mkv", 1000)));
        assert!(!can_video_thumbnail(&file("clip.mkv", 0)));
        assert!(!can_video_thumbnail(&file("song.mp3", 1000)));
        assert!(
            !can_thumbnail(&file("clip.mp4", 1000)),
            "not decoded in Rust"
        );
        let online_only = Entry::new("clip.mp4", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_video_thumbnail(&online_only));
        let dir = Entry::new("clips.mp4", EntryKind::Dir, 0, None, 0);
        assert!(!can_video_thumbnail(&dir));
    }

    /// Audio files with content are asked for their cover art; design files for the thumbnail
    /// they carry, however large they are. Neither when online-only.
    #[test]
    fn audio_and_design_files_get_their_own_pictures() {
        assert!(can_audio_thumbnail(&file("Song.MP3", 1000)));
        assert!(can_audio_thumbnail(&file("album.flac", 1000)));
        assert!(!can_audio_thumbnail(&file("song.mp3", 0)));
        assert!(!can_audio_thumbnail(&file("clip.mp4", 1000)));
        assert!(can_design_thumbnail(&file("Poster.PSD", 1000)));
        assert!(can_design_thumbnail(&file("big.psb", 8 << 30)));
        assert!(can_design_thumbnail(&file("logo.ai", 1000)));
        assert!(!can_design_thumbnail(&file("logo.ai", 0)));
        assert!(!can_design_thumbnail(&file("logo.eps", 1000)));
        assert_eq!(design_file("psb"), Some(DesignFile::Photoshop));
        assert_eq!(design_file("ai"), Some(DesignFile::Illustrator));
        assert_eq!(design_file("epub"), Some(DesignFile::Epub));
        assert_eq!(design_file("png"), None);
        for name in ["song.mp3", "logo.ai"] {
            let online_only = Entry::new(name, EntryKind::File, 1000, None, 0x40_0000);
            assert!(!can_audio_thumbnail(&online_only));
            assert!(!can_design_thumbnail(&online_only));
        }
        let dir = Entry::new("covers.psd", EntryKind::Dir, 0, None, 0);
        assert!(!can_design_thumbnail(&dir));
    }

    /// PDFs with content get a first-page thumbnail, unless online-only or huge.
    #[test]
    fn pdfs_get_a_page_unless_online_only_or_huge() {
        assert!(can_pdf_thumbnail(&file("Report.PDF", 1000)));
        assert!(!can_pdf_thumbnail(&file("report.pdf", 0)));
        assert!(!can_pdf_thumbnail(&file(
            "report.pdf",
            MAX_PDF_THUMBNAIL_SOURCE + 1
        )));
        assert!(!can_pdf_thumbnail(&file("report.docx", 1000)));
        let online_only = Entry::new("report.pdf", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_pdf_thumbnail(&online_only));
        let dir = Entry::new("reports.pdf", EntryKind::Dir, 0, None, 0);
        assert!(!can_pdf_thumbnail(&dir));
    }

    /// #916: more than half pictures and videos, and at least five of them; folders count as
    /// items that aren't.
    #[test]
    fn mostly_media_folders() {
        let named = |names: &[&str]| -> Vec<Entry> {
            names
                .iter()
                .map(|n| {
                    if n.ends_with('/') {
                        Entry::new(n.trim_end_matches('/'), EntryKind::Dir, 0, None, 0)
                    } else {
                        file(n, 1)
                    }
                })
                .collect()
        };
        assert!(mostly_media(&named(&[
            "a.JPG",
            "b.heic",
            "c.mp4",
            "d.png",
            "e.MOV",
            "notes.txt"
        ])));
        assert!(
            !mostly_media(&named(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"])),
            "too few"
        );
        assert!(!mostly_media(&named(&[
            "a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "u.txt", "w.txt", "x.txt", "y.txt", "z/"
        ])));
        assert!(!mostly_media(&named(&[
            "a.mp3", "b.mp3", "c.mp3", "d.mp3", "e.mp3", "f.pdf"
        ])));
        assert!(!mostly_media(&[]));
        // A big folder is sampled evenly, not by its first items.
        let mut big: Vec<Entry> = (0..20_000).map(|i| file(&format!("{i}.png"), 1)).collect();
        big.extend((0..5_000).map(|i| file(&format!("{i}.txt"), 1)));
        assert!(mostly_media(&big));
        big.extend((0..30_000).map(|i| file(&format!("{i}.doc"), 1)));
        assert!(!mostly_media(&big));
    }

    #[test]
    fn classifies_by_extension_case_insensitively() {
        assert_eq!(file_kind(&file("Photo.JPG", 1)), FileKind::Image);
        assert_eq!(file_kind(&file("main.rs", 1)), FileKind::Code);
        assert_eq!(file_kind(&file("Report.docx", 1)), FileKind::Document);
        assert_eq!(file_kind(&file("README", 1)), FileKind::Other);
        assert_eq!(file_kind(&file(".gitignore", 1)), FileKind::Other);
        // #2969: notebooks, project and script files are code.
        for name in [
            "a.IPYNB",
            "a.csproj",
            "a.sln",
            "a.ahk",
            "a.vbs",
            "a.tf",
            "app.dockerfile",
            "a.editorconfig",
        ] {
            assert_eq!(file_kind(&file(name, 1)), FileKind::Code, "{name}");
        }
        assert_eq!(file_kind(&file("a.mts", 1)), FileKind::Other, "a video too");
        // Their program's icon and thumbnail still show, and Arke's picture where there is none.
        for name in ["a.csproj", "a.sln", "a.ahk"] {
            let entry = file(name, 100);
            assert!(wants_type_icon(&entry), "{name}");
            assert!(can_handler_thumbnail(&entry), "{name}");
            let look = Look::of(FileKind::Code, entry.extension());
            assert_eq!(look.art, crate::file_look::Art::Unknown, "{name}");
        }
        assert!(
            !wants_type_icon(&file("a.ipynb", 1)),
            "Arke has its picture"
        );
        assert!(!wants_type_icon(&file("a.rs", 1)));
        let dir = Entry::new("src.rs", EntryKind::Dir, 0, None, 0);
        assert_eq!(file_kind(&dir), FileKind::Folder);
    }

    #[test]
    fn system_icons_only_for_exe_lnk_ico() {
        assert!(wants_system_icon(&file("app.EXE", 1)));
        assert!(wants_system_icon(&file("Shortcut.lnk", 1)));
        assert!(wants_system_icon(&file("a.ico", 1)));
        assert!(!wants_system_icon(&file("a.dll", 1)));
        assert!(!wants_system_icon(&file("a.png", 1)));
        let dir = Entry::new("x.exe", EntryKind::Dir, 0, None, 0);
        assert!(!wants_system_icon(&dir));
    }

    /// Images and PDFs over Arke's own size limits go to Windows instead, up to a ceiling.
    #[test]
    fn oversized_images_and_pdfs_ask_windows() {
        let asks = |name: &str, size: u64| can_oversized_thumbnail(&file(name, size));
        assert!(asks("big.png", MAX_THUMBNAIL_SOURCE + 1));
        assert!(!asks("small.png", 10));
        assert!(!asks("huge.png", MAX_OVERSIZED_SOURCE + 1));
        assert!(!asks("big.svg", MAX_THUMBNAIL_SOURCE + 1));
        assert!(asks("scan.pdf", MAX_PDF_THUMBNAIL_SOURCE + 1));
        assert!(!asks("scan.pdf", MAX_THUMBNAIL_SOURCE + 1));
        assert!(!can_oversized_thumbnail(&Entry::new(
            "big.png",
            EntryKind::File,
            MAX_THUMBNAIL_SOURCE + 1,
            None,
            0x40_0000
        )));
    }

    #[test]
    fn thumbnails_have_size_limits() {
        assert!(can_thumbnail(&file("a.png", 10)));
        assert!(!can_thumbnail(&file("a.png", 0)));
        assert!(!can_thumbnail(&file("a.png", MAX_THUMBNAIL_SOURCE + 1)));
        assert!(
            can_thumbnail(&file("a.ico", 10)),
            "icons show their picture"
        );
        assert!(
            wants_system_icon(&file("a.ico", 10)),
            "and keep the icon without thumbnails"
        );
    }

    /// Archives ask for a provider's thumbnail (#1339), never the empty, huge or online-only ones.
    #[test]
    fn archives_may_ask_windows() {
        assert!(can_shell_archive_thumbnail(&file("comic.zip", 1000)));
        assert!(can_shell_archive_thumbnail(&file("Book.RAR", 1000)));
        assert!(!can_shell_archive_thumbnail(&file("a.zip", 0)));
        assert!(!can_shell_archive_thumbnail(&file(
            "a.zip",
            MAX_OVERSIZED_SOURCE + 1
        )));
        assert!(!can_shell_archive_thumbnail(&file("a.png", 1000)));
        let online_only = Entry::new("a.zip", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_shell_archive_thumbnail(&online_only));
        let offline = Entry::new("a.zip", EntryKind::File, 1000, None, 0x1000);
        assert!(!can_shell_archive_thumbnail(&offline));
        let heic_offline = Entry::new("a.heic", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_shell_image_thumbnail(&heic_offline));
    }

    /// HEIC, HEIF and AVIF are pictures Arke can't decode: Windows is asked for them (#1392), and
    /// never for the formats Arke draws itself, so those aren't slowed by a second attempt.
    #[test]
    fn undecodable_pictures_ask_windows() {
        for name in ["a.heic", "B.HEIF", "c.avif"] {
            let entry = file(name, 1000);
            assert_eq!(file_kind(&entry), FileKind::Image, "{name}");
            assert!(can_shell_image_thumbnail(&entry), "{name}");
            assert!(!can_thumbnail(&entry), "{name}: Arke has no decoder");
            assert!(!can_oversized_thumbnail(&entry), "{name}: not asked twice");
        }
        for name in [
            "a.png", "a.jpg", "a.webp", "a.svg", "a.cr2", "a.psd", "a.ico",
        ] {
            assert!(!can_shell_image_thumbnail(&file(name, 1000)), "{name}");
        }
        assert!(!can_shell_image_thumbnail(&file("empty.heic", 0)));
        assert!(!can_shell_image_thumbnail(&file(
            "huge.heic",
            MAX_OVERSIZED_SOURCE + 1
        )));
        let online_only = Entry::new("a.heic", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_shell_image_thumbnail(&online_only));
        let dir = Entry::new("a.heic", EntryKind::Dir, 0, None, 0);
        assert!(!can_shell_image_thumbnail(&dir));
    }

    /// JPEG XL is a picture Windows makes the thumbnail and preview of (when its codec is
    /// installed), as for HEIC; its size, which Windows' picture doesn't give, is read from the
    /// file's header (#1657 #1661).
    #[test]
    fn jpeg_xl_is_a_picture_with_a_size_to_read() {
        for name in ["a.jxl", "B.JXL"] {
            let entry = file(name, 1000);
            assert_eq!(file_kind(&entry), FileKind::Image, "{name}");
            assert!(can_shell_image_thumbnail(&entry), "{name}");
            assert!(can_read_photo_header(&entry), "{name}");
            assert!(!can_thumbnail(&entry), "{name}: Arke has no decoder");
            assert!(!can_oversized_thumbnail(&entry), "{name}: not asked twice");
        }
        assert!(!can_read_photo_header(&file("empty.jxl", 0)));
        let online_only = Entry::new("a.jxl", EntryKind::File, 1000, None, 0x40_0000);
        assert!(!can_read_photo_header(&online_only));
        assert!(
            !can_read_photo_header(&file("a.heic", 1000)),
            "no header reader for it"
        );
        // A file without an extension is told by the container's signature.
        let container = b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ";
        assert_eq!(kind_of_content(container), FileKind::Image);
        assert_ne!(kind_of_content(b"\xff\x0a"), FileKind::Image);
    }

    #[test]
    fn svg_and_cur_get_thumbnails() {
        assert!(can_thumbnail(&file("a.svg", 10)));
        assert!(can_thumbnail(&file("A.SVG", MAX_SVG_SOURCE)));
        assert!(!can_thumbnail(&file("a.svg", MAX_SVG_SOURCE + 1)));
        assert!(can_thumbnail(&file("arrow.cur", 4000)));
        assert_eq!(file_kind(&file("arrow.cur", 1)), FileKind::Image);
        assert!(!wants_system_icon(&file("arrow.cur", 1)));
        assert!(!wants_type_icon(&file("arrow.cur", 1)));
        // Not one Windows is asked for when too big: the picture is the file's own.
        assert!(!can_oversized_thumbnail(&file(
            "arrow.cur",
            MAX_THUMBNAIL_SOURCE + 1
        )));
    }
}
