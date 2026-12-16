//! Thumbnail and system icon cache, one per app, shared by all tabs and windows.
//!
//! - Thumbnails: up to 3 background threads read via `Fs::read` and decode with
//!   `arke_core::thumbs` (a loader's threads start with work and end after a while without any,
//!   `arke_core::loader`).
//!   Each result is also kept compressed ([`arke_core::thumb_cache`]) in memory and on disk, so
//!   seeing it again costs a 0.1–0.2 ms decode instead of reading the original.
//! - Design files (PSD, PSB, AI) get the thumbnail they carry, on the same threads
//!   (`arke_core::design`, #365); one without falls back to its type's icon.
//! - Office documents and types with a thumbnail provider registered in Windows (found out per
//!   extension in the background, [`start_handler_probe`]) get Windows' thumbnail, made in the
//!   thumbnail host like a video's frame (#777); one Windows makes none for keeps its icon.
//! - An image or PDF Arke can't make a thumbnail of itself (an unusual TIFF, one too big to
//!   decode, an encrypted PDF) gets Windows' the same way (#751, #824).
//! - Photos and videos on a phone get the small picture the phone has of them, one at a time
//!   (#1009); the files themselves aren't read.
//! - System icons: 1 background thread (COM STA), only for `.exe`, `.lnk`, `.ico`, and folders'
//!   custom icons from their `desktop.ini` (#274); the same read tells Windows' own folders
//!   (Desktop, Downloads...) apart, which get Arke's icons for them (#915).
//! - Type icons, one per extension (no file read): Windows' for types Arke has no icon for, and
//!   the default app's icon that Arke's own type icons wear in a corner (#280,
//!   [`MediaKey::app_badge`]). On the same thread as the system icons.
//! - Both only on local fixed drives (cached per drive letter, on unix per mount point; the check
//!   itself runs in the background).
//! - A big JPEG's thumbnail is often the preview its EXIF block carries, read with the file's
//!   first 128 KB alone (`arke_core::thumbs::picture_thumbnail`). On a spinning disk the thumbnail
//!   and folder picture threads read one file at a time ([`DiskTurns`]), still decoding side by
//!   side; off Windows, so do the desktop's thumbnailers of videos and PDFs.
//! - There a JPEG whose thumbnail is bigger than its EXIF preview (extra large icons and up, the
//!   photo wall) first shows that preview, drawn at the thumbnail's size, from a read of its head;
//!   every photo wanted gets its preview before any is read whole ([`MediaKind::Preview`]). A
//!   solid-state disk reads the photos at once instead.
//! - The visible tab calls [`MediaStore::want`] every frame with visible items first; requests
//!   scrolled away are dropped before work starts (`arke_core::loader`).
//! - Decoded images have a small budget: least recently used ones are freed and removed from the GPU
//!   atlas, but never the ones on screen or one page around it, in any window or pane, nor a
//!   picture of another size standing in for one (`media_budget.rs` has the rules). Scrolling back
//!   decodes them again from the compressed copy, on the UI thread while it fits in a few
//!   milliseconds.
//! - Each view says per frame what it wants: [`MediaStore::drawing`] when it renders, then
//!   [`MediaStore::want`] per list. The loaders are told when the frame ends, if that changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use arke_core::Entry;
use arke_core::filetype::{
    FileKind, MAX_THUMBNAIL_SOURCE, can_audio_thumbnail, can_design_thumbnail,
    can_device_thumbnail, can_handler_thumbnail, can_office_thumbnail, can_oversized_thumbnail,
    can_pdf_thumbnail, can_raw_thumbnail, can_shell_archive_thumbnail, can_shell_image_thumbnail,
    can_thumbnail, can_video_thumbnail, design_file, is_svg_extension, maybe_transport_stream,
    sniffed_kind, wants_system_icon, wants_type_icon, wants_url_icon,
};
use arke_core::loader::Loader;
use arke_core::thumb_cache::{ThumbCache, ThumbKey};
use arke_core::thumbs::{
    PICTURE_HEAD, SOURCE_SIZES, THUMBNAIL_SIZE, Thumbnail, decode_thumbnail, exif_preview_unscaled,
    picture_thumbnail,
};
use gpui::{
    App, AppContext, Context, DevicePixels, Entity, EntityId, Global, ImageId, RenderImage,
    Subscription, SvgRenderer, SvgSize, Task, WindowId,
};
use parking_lot::Mutex;

use crate::disk_turns::DiskTurns;
use crate::explorer::Services;
use crate::media_budget::{Decoded, Pins};
use crate::shell::KnownFolder;

mod cloud;

/// System icon pixel size (the grid shows them at 64 px, the list at 16).
pub(crate) const SYSTEM_ICON_SIZE: u32 = 64;
/// The most a system icon is asked for: the largest frame an icon holds, which Windows keeps
/// sharp (bigger tiles stretch it).
const MAX_ICON_PX: u32 = 256;
/// Path of a type icon's key: `*` can't be in a file name, so it never names a file.
const TYPE_ICON_PREFIX: &str = "*.";
/// Decoded pixel bytes kept, counting what is on screen and a page around it (which stay even past
/// it). A 192px thumbnail is about 150 KB, so roughly 100 fit; the compressed copies cover the rest.
const CACHE_BUDGET: usize = 16 * 1024 * 1024;
/// Compressed thumbnails in memory: 5–15 KB each, so several thousand.
const COMPRESSED_BUDGET: usize = 48 * 1024 * 1024;
/// The disk cache folder's cap (`%LOCALAPPDATA%\Arke\thumbs`): tens of thousands of thumbnails.
const DISK_CAP: u64 = 256 * 1024 * 1024;
/// Time per frame for decoding compressed thumbnails on the UI thread (the rest go to the loader).
const SYNC_DECODE: Duration = Duration::from_millis(3);

/// Thumbnails the background loader was asked for (tests).
#[cfg(test)]
pub(crate) static THUMBNAIL_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Folders whose listing was read for the pictures on their icon, in order (tests).
#[cfg(test)]
pub(crate) static FOLDER_PICTURE_READS: parking_lot::Mutex<Vec<PathBuf>> =
    parking_lot::Mutex::new(Vec::new());

/// Compressed thumbnails in memory and on disk, for every window. Tests keep them in memory only.
pub(crate) fn thumb_cache() -> &'static ThumbCache {
    static CACHE: OnceLock<ThumbCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        let dir = crate::paths::thumbs_dir().filter(|_| !cfg!(test));
        ThumbCache::new(COMPRESSED_BUDGET, dir.map(|d| (d, DISK_CAP)))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaKind {
    Thumbnail,
    SystemIcon,
    /// A video's thumbnail: a frame, from Windows, made in a separate process (`thumb_host.rs`);
    /// for an audio file its cover art, the same way.
    Video,
    /// A PDF's first page, rendered by Windows in process (the same renderer as the preview).
    Pdf,
    /// A folder's custom icon, named by its `desktop.ini` (#274), at `px` (up to the 256 px of
    /// an `.ico`'s largest frame), drawn at the icon size like a plain folder (#1249).
    FolderIcon,
    /// The first pictures of a folder, as two small prints on a transparent square that the
    /// icons view draws between the folder icon's back and its front (#324). Made from one read of
    /// the folder's listing and the pictures' own thumbnails.
    FolderPictures,
    /// The small picture a phone has of one of its photos or videos (#1009).
    Device,
    /// The icon of the app that opens a type by default, which Arke's own type icons wear in a
    /// corner (#280): one per extension and size, read by the system icon thread from Windows'
    /// associations only (no file of that type is read).
    AppBadge,
    /// The preview a JPEG's EXIF block carries, at its own size (about 160 px), standing in for
    /// the photo's thumbnail (`px`, bigger than it) while the photo is read whole on a disk that
    /// seeks ([`MediaKey::preview`]). Made on the thumbnail threads from the file's first bytes,
    /// never kept in the thumbnail cache, and dropped once the thumbnail is in.
    Preview,
    /// The thumbnail of an online-only cloud file (#1317), which reading would download: from
    /// Windows' thumbnail cache, or from OneDrive, which makes it from its server
    /// (`Shell::cloud_thumbnail`). On a thread of its own, in a thumbnail host (`media/cloud.rs`).
    Cloud,
}

impl MediaKind {
    /// A picture of the content (shown like a photo), not an icon.
    pub(crate) const fn is_picture(self) -> bool {
        matches!(
            self,
            Self::Thumbnail
                | Self::Video
                | Self::Pdf
                | Self::FolderPictures
                | Self::Device
                | Self::Preview
                | Self::Cloud
        )
    }
}

/// The largest thumbnail a photo's EXIF preview covers: phones and cameras make it about 160 px,
/// so a bigger thumbnail is made from the photo itself, read whole ([`picture_thumbnail`]).
const PREVIEW_COVERS: u32 = 128;

/// The images of the [`MediaKind::Preview`]s decoded now, by id: what views draw filling the tile
/// however small it is ([`is_preview`]). Empty but on a disk that seeks.
static PREVIEW_IMAGES: LazyLock<Mutex<HashSet<ImageId>>> = LazyLock::new(Mutex::default);

/// Whether `image` is a photo's EXIF preview standing in for its thumbnail ([`MediaKind::Preview`]).
/// It is smaller than the tile, sometimes as small as a program's icon, which a view draws at the
/// icon's size; a preview is drawn at the thumbnail's, like the picture that replaces it. Asked per
/// tile drawn: a lock of a set that is nearly always empty.
pub(crate) fn is_preview(image: &RenderImage) -> bool {
    let previews = PREVIEW_IMAGES.lock();
    !previews.is_empty() && previews.contains(&image.id)
}

/// File path plus mtime and size: an edited file gets a new key and never a stale thumbnail.
/// Thumbnails also carry the size they are decoded at (one of [`SOURCE_SIZES`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MediaKey {
    pub(crate) path: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
    pub(crate) kind: MediaKind,
    /// Longest side to decode a thumbnail at. For system icons the physical size they are drawn at
    /// (see [`icon_source_px`]), or 0 for the fixed [`SYSTEM_ICON_SIZE`].
    px: u32,
}

/// Per extension: whether the registered icon is the file itself (so no type icon exists), as
/// far as the background lookup ([`start_icon_probe`]) has found out; `false` until it answers.
#[derive(Default)]
struct PerFileIcons {
    known: HashMap<String, bool>,
    asked: HashSet<String>,
}

static PER_FILE_ICONS: LazyLock<Mutex<PerFileIcons>> = LazyLock::new(Mutex::default);
static PROBE: OnceLock<flume::Sender<String>> = OnceLock::new();

/// A file as listed: path, modified time and size (an edited file is another one).
type FileVersion = (PathBuf, Option<SystemTime>, u64);

/// Per extension: whether Windows has a thumbnail provider registered for it, as far as the
/// background lookup ([`start_handler_probe`]) has found out; `false` until it answers.
#[derive(Default)]
struct ThumbnailHandlers {
    known: HashMap<String, bool>,
    asked: HashSet<String>,
}

static THUMBNAIL_HANDLERS: LazyLock<Mutex<ThumbnailHandlers>> = LazyLock::new(Mutex::default);
static HANDLER_PROBE: OnceLock<flume::Sender<String>> = OnceLock::new();

/// Whether a thumbnail provider is registered for `ext`. The registry is read on the probe's
/// thread, never here (UI thread): until it has answered, the answer is no and the file keeps its
/// type icon.
fn has_thumbnail_handler(ext: &str) -> bool {
    let mut state = THUMBNAIL_HANDLERS.lock();
    if let Some(&known) = state.known.get(ext) {
        return known;
    }
    if let Some(probe) = HANDLER_PROBE.get()
        && state.asked.insert(ext.to_owned())
    {
        let _ = probe.send(ext.to_owned());
    }
    drop(state);
    false
}

/// Starts the thread that finds out for each extension asked about whether Windows has a
/// thumbnail provider for it (`source`; the registry is never read on the UI thread). `changed`
/// runs after an answer arrived, so views ask for the thumbnails.
pub(crate) fn start_handler_probe(
    source: impl Fn(&str) -> bool + Send + 'static,
    changed: impl Fn() + Send + 'static,
) {
    let (tx, rx) = flume::unbounded::<String>();
    if HANDLER_PROBE.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("thumb-handler-probe".into())
        .spawn(move || {
            while let Ok(ext) = rx.recv() {
                let has = source(&ext);
                THUMBNAIL_HANDLERS.lock().known.insert(ext, has);
                if has {
                    changed();
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("thumbnail handler probe thread: {e}");
    }
}

/// Files found to have no thumbnail (design files, and types that have a thumbnail provider
/// registered but made none for this file) this run: they get their type's icon instead, and
/// aren't read again until they change.
static NO_PREVIEW: LazyLock<Mutex<HashSet<FileVersion>>> = LazyLock::new(Mutex::default);
/// Forgotten past this many, so a long session over many folders doesn't grow it for good.
const NO_PREVIEW_MAX: usize = 4096;

fn has_no_preview(path: &Path, entry: &Entry) -> bool {
    NO_PREVIEW
        .lock()
        .contains(&(path.to_path_buf(), entry.modified, entry.size))
}

fn remember_no_preview(key: &MediaKey) {
    remember(&mut NO_PREVIEW.lock(), key);
}

fn remember(files: &mut HashSet<FileVersion>, key: &MediaKey) {
    if files.len() >= NO_PREVIEW_MAX {
        files.clear();
    }
    files.insert((key.path.clone(), key.modified, key.size));
}

/// Images and PDFs Arke couldn't make a thumbnail of this run: Windows is asked instead (#751),
/// by the loader that waits for the thumbnail host, so the others' threads don't.
static ASK_WINDOWS: LazyLock<Mutex<HashSet<FileVersion>>> = LazyLock::new(Mutex::default);

fn asks_windows(path: &Path, entry: &Entry) -> bool {
    let files = ASK_WINDOWS.lock();
    // Nearly always empty: asked for every picture in every frame, so the path isn't copied then.
    !files.is_empty() && files.contains(&(path.to_path_buf(), entry.modified, entry.size))
}

/// Side a phone's picture is kept at, whatever size it is drawn at: they are small, and another
/// icon size shouldn't ask the phone again.
const DEVICE_PX: u32 = 384;

/// The layout of the prints on a folder's icon ([`arke_core::folder_pictures`]), part of the key
/// its picture is kept under in the thumbnail cache: raised when the layout changes, so a picture
/// kept on disk by an older version isn't shown. 0 was #324's smaller prints; 1 the bigger ones
/// that videos may show in (#1001).
const FOLDER_PICTURES_LAYOUT: u64 = 1;

fn icon_is_per_file(ext: &str) -> bool {
    let mut state = PER_FILE_ICONS.lock();
    if let Some(&known) = state.known.get(ext) {
        return known;
    }
    if let Some(probe) = PROBE.get()
        && state.asked.insert(ext.to_owned())
    {
        let _ = probe.send(ext.to_owned());
    }
    drop(state);
    false
}

/// Starts the thread that reads the `DefaultIcon` registered for each extension asked about
/// (`source`; the registry is never read on the UI thread). `changed` runs after answers
/// arrived, so views ask for the right icons.
pub(crate) fn start_icon_probe(
    source: impl Fn(&str) -> Option<String> + Send + 'static,
    changed: impl Fn() + Send + 'static,
) {
    let (tx, rx) = flume::unbounded::<String>();
    if PROBE.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("icon-probe".into())
        .spawn(move || {
            while let Ok(ext) = rx.recv() {
                let per_file = source(&ext)
                    .is_some_and(|icon| arke_core::filetype::default_icon_is_the_file(&icon));
                PER_FILE_ICONS.lock().known.insert(ext, per_file);
                changed();
            }
        });
    if let Err(e) = spawned {
        log::warn!("icon probe thread: {e}");
    }
}

impl MediaKey {
    /// Whether (and which) media this item needs, with thumbnails at the default size. With
    /// `thumbnails` false (Details view) only system icons.
    pub(crate) fn for_entry(dir: &Path, entry: &Entry, thumbnails: bool) -> Option<Self> {
        Self::sized(dir, entry, thumbnails.then_some(THUMBNAIL_SIZE))
    }

    /// Like [`Self::for_entry`], with thumbnails decoded at `thumbnail_px` (`None`: no
    /// thumbnails). `entry.name` may be a nested tree row's relative path.
    pub(crate) fn sized(dir: &Path, entry: &Entry, thumbnail_px: Option<u32>) -> Option<Self> {
        Self::at(dir.join(&*entry.name), entry, thumbnail_px)
    }

    /// Key for the file at `path` (whose listing entry is `entry`).
    pub(crate) fn at(path: PathBuf, entry: &Entry, thumbnail_px: Option<u32>) -> Option<Self> {
        if entry.is_dir_like() {
            return Self::folder_icon(path, entry);
        }
        // An online-only cloud file that would have a picture of its content once downloaded:
        // asked of Windows without downloading it (#1317); with none, its type's icon below.
        if thumbnail_px.is_some()
            && entry.is_cloud_placeholder()
            && let Some(key) = Self::at(path.clone(), &entry.as_downloaded(), thumbnail_px)
            && key.kind.is_picture()
            && !cloud::has_none(&key.thumb_key())
        {
            return Some(Self {
                kind: MediaKind::Cloud,
                ..key
            });
        }
        // A design file's own thumbnail (#365), until it turns out to have none: then its type's
        // icon, below. Without thumbnails (Details) that icon at once.
        if let Some(px) = thumbnail_px
            && can_design_thumbnail(entry)
            && !has_no_preview(&path, entry)
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Thumbnail,
                px,
            });
        }
        // A camera raw file's own preview (#333), until it turns out to carry none this can show:
        // then its type's icon, below.
        if let Some(px) = thumbnail_px
            && can_raw_thumbnail(entry)
            && !has_no_preview(&path, entry)
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Thumbnail,
                px,
            });
        }
        // A type the theme has no icon for but Windows has a thumbnail provider for (a macro
        // document, a Visio drawing, a font): the thumbnail Windows makes in the thumbnail host,
        // until it turns out to have none for this file: then the type's icon, below.
        if let Some(px) = thumbnail_px
            && (can_handler_thumbnail(entry) || can_shell_archive_thumbnail(entry))
            && !has_no_preview(&path, entry)
            && has_thumbnail_handler(entry.extension())
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Video,
                px,
            });
        }
        if wants_type_icon(entry)
            && !entry.is_cloud_placeholder()
            && icon_is_per_file(entry.extension())
        {
            // The registered icon is the file's own (`%1`): ask for this file, like `.ico`. Not
            // for an online-only cloud file: reading it would download it.
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::SystemIcon,
                px: 0,
            });
        }
        if let Some(key) = Self::type_icon(entry) {
            return Some(key);
        }
        // An Internet shortcut may name an icon of its own (#1286): read from the file by the
        // icon loader, which leaves the type's icon when it names none.
        // An icon file shows the picture in it where thumbnails are (#1377), else its icon.
        let icon_file_thumbnail = thumbnail_px.is_some() && entry.extension() == "ico";
        let (kind, px) = if (wants_system_icon(entry) && !icon_file_thumbnail)
            || wants_url_icon(entry)
        {
            (MediaKind::SystemIcon, 0)
        } else if can_video_thumbnail(entry)
            || can_audio_thumbnail(entry)
            || maybe_transport_stream(entry)
            || can_office_thumbnail(entry)
            || can_oversized_thumbnail(entry)
            || can_shell_image_thumbnail(entry)
            || ((can_thumbnail(entry) || can_pdf_thumbnail(entry)) && asks_windows(&path, entry))
        {
            // Made by Windows in the thumbnail host. A `.ts` file is a video only if its first
            // bytes say so, which the loader reads (D703): TypeScript keeps its icon. An Office
            // document without a thumbnail from Windows keeps its icon too, and so does a HEIC
            // picture when no provider for it is installed (#1392).
            (MediaKind::Video, thumbnail_px?)
        } else if can_pdf_thumbnail(entry) {
            (MediaKind::Pdf, thumbnail_px?)
        } else {
            (
                MediaKind::Thumbnail,
                thumbnail_px.filter(|_| can_thumbnail(entry))?,
            )
        };
        Some(Self {
            path,
            modified: entry.modified,
            size: entry.size,
            kind,
            px,
        })
    }

    /// Key for an item whose file isn't read for a thumbnail ([`crate::explorer::Explorer`]'s
    /// `media_ok` said no): on a phone the picture the phone has of a photo or video, with
    /// `thumbnails`, until it turns out to have none; else the type's icon.
    pub(crate) fn unread(dir: &Path, entry: &Entry, thumbnails: bool) -> Option<Self> {
        if thumbnails
            && can_device_thumbnail(entry)
            && arke_core::remote::RemoteUrl::from_path(dir).is_some_and(|url| url.scheme.is_mtp())
        {
            let path = dir.join(&*entry.name);
            if !has_no_preview(&path, entry) {
                return Some(Self {
                    path,
                    modified: entry.modified,
                    size: entry.size,
                    kind: MediaKind::Device,
                    px: DEVICE_PX,
                });
            }
        }
        Self::type_icon(entry)
    }

    /// Key for a folder's custom icon: only folders Windows would read a `desktop.ini` for (the
    /// read-only or system attribute, `localized::may_have_name`), so most folders ask nothing; a
    /// folder whose `desktop.ini` names no icon keeps the theme's. With thumbnails (the icons
    /// view) it is still asked at the icon's size ([`Self::with_icon_px`]), not the thumbnail's: it
    /// is drawn in the same box as the plain folders beside it (#1249).
    fn folder_icon(path: PathBuf, entry: &Entry) -> Option<Self> {
        (crate::localized::may_have_name(entry.attributes) && !entry.is_cloud_placeholder())
            .then_some(Self {
                path,
                modified: entry.modified,
                size: 0,
                kind: MediaKind::FolderIcon,
                px: 0,
            })
    }

    /// Whether the icons view shows the pictures a folder holds on its icon (#324): a plain
    /// folder, not one with a custom icon of its own ([`Self::folder_icon`]), a link (it may lead
    /// anywhere, a network share included) or an online-only cloud folder (listing it downloads).
    pub(crate) fn shows_pictures(entry: &Entry) -> bool {
        entry.kind == arke_core::EntryKind::Dir
            && !entry.is_cloud_placeholder()
            && !crate::localized::may_have_name(entry.attributes)
    }

    /// Key for the pictures on the icon of the folder `entry` in `dir`, at `px` (the tile's
    /// thumbnail size). `None` for a folder that shows none ([`Self::shows_pictures`]) or that was
    /// found to hold none. The folder's modified time is part of the key, so adding or removing
    /// a file makes a new one.
    pub(crate) fn folder_pictures(dir: &Path, entry: &Entry, px: u32) -> Option<Self> {
        if !Self::shows_pictures(entry) {
            return None;
        }
        let path = dir.join(&*entry.name);
        let pictures = !has_no_preview(&path, entry);
        pictures.then_some(Self {
            path,
            modified: entry.modified,
            size: 0,
            kind: MediaKind::FolderPictures,
            px,
        })
    }

    /// Key for the custom icon of the folder at `path`, as a favorite shows it (`px`: the
    /// physical size it is drawn at). Not knowing the folder's attributes, the loader checks them.
    pub(crate) fn favorite_icon(path: PathBuf, px: u32) -> Self {
        Self {
            path,
            modified: None,
            size: 0,
            kind: MediaKind::FolderIcon,
            px,
        }
    }

    /// Key for the icon Windows has for `entry`'s type ([`wants_type_icon`]): one per
    /// extension, shared by every file of that type. Reads no file, so also for folders where
    /// thumbnails and file icons aren't loaded (network shares).
    pub(crate) fn type_icon(entry: &Entry) -> Option<Self> {
        (wants_type_icon(entry)
            && (entry.is_cloud_placeholder() || !icon_is_per_file(entry.extension())))
        .then(|| Self::of_type(entry.extension(), MediaKind::SystemIcon, 0))
    }

    /// A key shared by every file with extension `ext` (no file is read for it).
    fn of_type(ext: &str, kind: MediaKind, px: u32) -> Self {
        Self {
            path: PathBuf::from(format!("{TYPE_ICON_PREFIX}{ext}")),
            modified: None,
            size: 0,
            kind,
            px,
        }
    }

    /// Key for the icon of the app that opens files of `entry`'s type, as Arke's own type icon
    /// wears it in a corner (#280), `px` physical pixels wide: one per extension and size, shared
    /// by every file of that type, and read from Windows' associations alone, so also on network
    /// shares. `None` for a file whose icon isn't Arke's own (folders, types Arke has no icon for,
    /// which show Windows' icon and with it the app's already), for programs (they open
    /// themselves) and files that show their own icon, and without an extension.
    pub(crate) fn app_badge(entry: &Entry, px: u32) -> Option<Self> {
        let kind = arke_core::filetype::file_kind(entry);
        let arke_icon =
            !matches!(kind, FileKind::Folder | FileKind::Executable) && !wants_type_icon(entry);
        (arke_icon && !wants_system_icon(entry) && !entry.extension().is_empty())
            .then(|| Self::of_type(entry.extension(), MediaKind::AppBadge, px))
    }

    /// A system icon key that wants its icon at `px` physical pixels (see [`icon_source_px`]), so
    /// it is drawn 1:1 instead of being shrunk by the GPU. Other kinds are returned as they are.
    pub(crate) fn with_icon_px(mut self, px: u32) -> Self {
        // A favorite's folder icon already has its size ([`Self::favorite_icon`]).
        if self.kind == MediaKind::SystemIcon
            || (self.kind == MediaKind::FolderIcon && self.px == 0)
        {
            self.px = px;
        }
        self
    }

    /// For a JPEG's thumbnail bigger than its EXIF preview can be ([`PREVIEW_COVERS`]): the key of
    /// that preview, which stands in for it while the photo is read whole ([`MediaKind::Preview`]).
    /// `None` for anything else, a file small enough to be read whole at once included.
    pub(crate) fn preview(&self) -> Option<Self> {
        let jpeg = self
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["jpg", "jpeg", "jfif"]
                    .iter()
                    .any(|jpeg| ext.eq_ignore_ascii_case(jpeg))
            });
        (self.kind == MediaKind::Thumbnail
            && self.px > PREVIEW_COVERS
            && self.size > PICTURE_HEAD
            && jpeg)
            .then(|| Self {
                kind: MediaKind::Preview,
                ..self.clone()
            })
    }

    /// The thumbnail a [`MediaKind::Preview`] key stands in for.
    fn photo(&self) -> Self {
        Self {
            kind: MediaKind::Thumbnail,
            ..self.clone()
        }
    }

    /// The extension of a [`Self::type_icon`] key.
    fn type_icon_extension(&self) -> Option<&str> {
        self.path.to_str()?.strip_prefix(TYPE_ICON_PREFIX)
    }

    fn thumb_key(&self) -> ThumbKey {
        ThumbKey {
            path: self.path.clone(),
            modified: self.modified,
            // A folder's pictures are kept by the layout of their prints too, so a new one
            // doesn't show a picture kept on disk in the old one.
            size: if self.kind == MediaKind::FolderPictures {
                FOLDER_PICTURES_LAYOUT
            } else {
                self.size
            },
            px: self.px,
        }
    }
}

enum MediaEvent {
    Loaded(MediaKey, Option<Thumbnail>),
    /// A folder's `desktop.ini` says it is one of Windows' own folders (#915): it has no picture,
    /// and the list draws Arke's icon for that folder.
    Known(MediaKey, KnownFolder),
    /// The thumbnail host couldn't be asked: nothing is kept, so the item is asked again the next
    /// time it's wanted (by then the host may start).
    Unavailable(MediaKey),
    /// A cloud thumbnail is on its way: asked for again after this long, if still wanted.
    Later(MediaKey, Duration),
    LocalDisk(PathBuf, bool),
    /// Unix: the mount points, as read now.
    #[cfg(not(windows))]
    Mounts(Vec<PathBuf>),
}

struct GlobalMedia(Entity<MediaStore>);

impl Global for GlobalMedia {}

pub(crate) struct MediaStore {
    services: Services,
    /// Decoded images; a `None` means loading failed (not retried until the file changes).
    decoded: Decoded<MediaKey, Arc<RenderImage>>,
    /// What each view on screen wants, by view and window.
    pins: Pins<MediaKey, EntityId, WindowId>,
    thumbs: Loader<MediaKey>,
    icons: Loader<MediaKey>,
    videos: Loader<MediaKey>,
    /// Online-only files' cloud thumbnails ([`MediaKind::Cloud`]).
    clouds: Loader<MediaKey>,
    pdfs: Loader<MediaKey>,
    folder_pictures: Loader<MediaKey>,
    devices: Loader<MediaKey>,
    /// Compressed thumbnails were decoded on the UI thread this frame (eviction is due after it).
    decoded_in_frame: bool,
    /// The loaders are told what is wanted at the end of the next frame even if it didn't change
    /// (the thumbnail host couldn't be asked, and may start now).
    resend: bool,
    /// Whether each volume (by [`MediaStore::volume_of`]'s root) is a local disk.
    local_disk: HashMap<PathBuf, bool>,
    local_pending: HashSet<PathBuf>,
    /// Reads for thumbnails and folder pictures take turns on a spinning disk, per volume; there
    /// photos' EXIF previews stand in first ([`MediaKind::Preview`]).
    turns: Arc<DiskTurns>,
    /// Unix: the mount points, the volumes thumbnails go by; `None` until they are first read
    /// (in the background), the old list kept while they are read again.
    #[cfg(not(windows))]
    mount_points: Option<Vec<PathBuf>>,
    /// Unix: the mount points are being read.
    #[cfg(not(windows))]
    mounts_pending: bool,
    /// Folders whose `desktop.ini` says they are one of Windows' own (#915), by path, as the
    /// latest read of it found. Only folders Windows made hold such a file, six per profile, so
    /// it stays small; it goes with the decoded images ([`MediaStore::drop_decoded`]).
    known: HashMap<PathBuf, KnownFolder>,
    tx: flume::Sender<MediaEvent>,
    _task: Task<()>,
    _window_closed: Subscription,
}

/// Drive root (`C:\`, the letter in capitals, so `c:\` and `\\?\C:\` share one probe); `None` for
/// UNC or relative paths (never thumbnailed unless they are a network location,
/// [`arke_core::path::is_unc`]).
#[cfg(windows)]
pub(crate) fn drive_root(path: &Path) -> Option<PathBuf> {
    match path.components().next()? {
        std::path::Component::Prefix(p) => match p.kind() {
            std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter) => Some(
                PathBuf::from(format!("{}:\\", char::from(letter.to_ascii_uppercase()))),
            ),
            _ => None,
        },
        _ => None,
    }
}

/// The mount point of `path` among `points`, the part a drive root is on Windows: the longest
/// that contains it, a whole name at a time (`/mnt/hddx` isn't under `/mnt/hdd`). Path work only,
/// so the UI thread may ask: `path` isn't resolved, so a link to another disk counts as on the
/// link's. `None` for a relative path (never thumbnailed).
#[cfg(not(windows))]
pub(crate) fn mount_root(points: &[PathBuf], path: &Path) -> Option<PathBuf> {
    points
        .iter()
        .filter(|point| path.starts_with(point))
        .max_by_key(|point| point.as_os_str().len())
        .cloned()
}

/// Whether the disk of the volume at `root` seeks, for [`DiskTurns`]. Tests read side by side:
/// their files are in memory.
fn drive_seeks(root: &Path) -> bool {
    !cfg!(test) && crate::platform::sys::drive_seeks(root)
}

/// Whether `dir`, on the volume `volume` (its drive root or mount point), is on a network
/// location: a UNC path, or a volume the probe found not to be a local disk (a mapped network
/// drive: `GetDriveTypeW` says remote; a mounted share). A volume not probed yet is not known to be
/// one.
fn is_network_location(
    volume: Option<&Path>,
    dir: &Path,
    local_disk: &HashMap<PathBuf, bool>,
) -> bool {
    match volume {
        Some(root) => local_disk.get(root) == Some(&false),
        // `\\server\share` or `\\?\UNC\server\share`: always one, no probe needed.
        None => arke_core::path::is_unc(dir),
    }
}

/// Physical side a system icon drawn `logical` pixels wide on a display scaled by `scale` is
/// extracted at: the size it covers on screen, never above [`MAX_ICON_PX`] (the largest frame
/// Windows keeps) and never below 16. At 150% a 64 px tile icon is asked for at 96 px, not at 64
/// and stretched (#748).
pub(crate) fn icon_source_px(logical: f32, scale: f32) -> u32 {
    let physical = (logical * scale.max(1.)).round().clamp(16., 256.);
    // In 16..=256 after the clamp.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped"
    )]
    let px = physical as u32;
    px.min(MAX_ICON_PX)
}

/// What a folder's `desktop.ini` makes its icon.
enum FolderLook {
    /// The icon it names (#274).
    Icon(Thumbnail),
    /// It is one of the folders Windows makes (Desktop, Downloads...), by the icon or name
    /// Windows wrote for it: drawn with Arke's own icon for that folder (#915).
    Known(KnownFolder),
}

/// The look of the folder `dir`, its icon at `px`, as its `desktop.ini` says (#274, #915);
/// `None` when it says nothing the list shows, the folder isn't one Windows reads a
/// `desktop.ini` for, or it names an icon Windows gives a folder of its own that Arke has no icon
/// for (those keep the plain folder). Reads the disk: background thread. Nothing is ever written.
fn folder_look(
    fs: &dyn arke_core::Fs,
    shell: &dyn crate::shell::Shell,
    dir: &Path,
    px: u32,
) -> Option<FolderLook> {
    if !fs
        .stat(dir)
        .is_ok_and(|e| crate::localized::may_have_name(e.attributes))
    {
        return None;
    }
    let (spec, name) = crate::localized::read_look(fs, dir)?;
    let expand = |text: &str| shell.expand_env(text);
    let windows = PathBuf::from(shell.expand_env("%SystemRoot%"));
    let Some(spec) = spec else {
        // No icon named: the name Windows gives one of its folders, if it is one.
        return name
            .and_then(|name| crate::localized::known_by_name(&name, expand, &windows))
            .map(FolderLook::Known);
    };
    let file = crate::localized::icon_file(dir, &spec.file, expand);
    if crate::localized::is_windows_default(&file, spec.index, &windows) {
        return crate::localized::known_by_icon(&file, spec.index).map(FolderLook::Known);
    }
    shell
        .icon_resource(&file, spec.index, px)
        .or_else(|| {
            // Some tools write the file as `@name.ico`.
            let bare = spec.file.strip_prefix('@')?;
            shell.icon_resource(
                &crate::localized::icon_file(dir, bare, expand),
                spec.index,
                px,
            )
        })
        .map(FolderLook::Icon)
}

/// A `.url` file is a few lines; anything far larger isn't one.
const MAX_URL_FILE: u64 = 64 * 1024;

/// Whether `path` is an Internet shortcut (`.url`, any case).
fn is_url_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("url"))
}

/// The icon the Internet shortcut at `path` names (`IconFile` and `IconIndex`, #1286), `px` wide:
/// environment variables expanded, a relative file taken from the shortcut's folder, and read as
/// data as a folder's custom icon is. `None` when it names none or the icon can't be read: the
/// shortcut keeps its type's icon. Reads the disk: background thread.
fn url_look(
    fs: &dyn arke_core::Fs,
    shell: &dyn crate::shell::Shell,
    path: &Path,
    px: u32,
) -> Option<Thumbnail> {
    let bytes = fs.read(path, MAX_URL_FILE).ok()?;
    let spec = arke_core::url_shortcut::icon_of(&bytes, &|b| shell.decode_ansi(b))?;
    let dir = path.parent()?;
    let file = crate::localized::icon_file(dir, &spec.file, |text| shell.expand_env(text));
    let icon = shell.icon_resource(&file, spec.index, px);
    if icon.is_none() && URL_ICONS_LOGGED.first("unusable") {
        log::info!(
            "{}: IconFile {} (index {}) can't be used, the type's default icon is shown instead",
            path.display(),
            file.display(),
            spec.index
        );
    }
    icon
}

/// Cases of [`url_look`]'s log line already logged in this run: the grid asks for every shortcut
/// in a folder.
static URL_ICONS_LOGGED: arke_core::once::Seen = arke_core::once::Seen::new();

/// The pictures on the icon of the folder `dir`, at `px`: one read of its listing, then the
/// thumbnails of its first pictures, or of its videos (#1001; a frame Windows makes in the
/// thumbnail host, as for the grid). Those the grid made for the same size are taken from the
/// cache, the others made and kept for it, reading as the grid does (`picture_thumbnail`, taking
/// turns on a spinning disk); laid out by [`arke_core::folder_pictures::compose`].
/// `None` when it holds no picture. Reads the disk: background thread. Nothing is ever written
/// but the thumbnail cache.
fn folder_pictures(
    fs: &dyn arke_core::Fs,
    shell: &dyn crate::shell::Shell,
    turns: &DiskTurns,
    dir: &Path,
    px: u32,
) -> Option<Thumbnail> {
    #[cfg(test)]
    FOLDER_PICTURE_READS.lock().push(dir.to_path_buf());
    let listing = fs.read_dir(dir).ok()?;
    let mut photos = Vec::new();
    for entry in arke_core::folder_pictures::pick(listing) {
        if photos.len() == arke_core::folder_pictures::MAX_PICTURES {
            break;
        }
        let path = dir.join(&*entry.name);
        let key = ThumbKey {
            path: path.clone(),
            modified: entry.modified,
            size: entry.size,
            px,
        };
        let photo = thumb_cache().load(&key, || {
            if arke_core::folder_pictures::is_video(&entry) {
                // None when the host can't be asked or Windows has no frame: the next one is
                // taken instead.
                return shell.video_thumbnail(&path, px.max(1)).ok().flatten();
            }
            let turn = turns.turn(&path);
            picture_thumbnail(fs, &path, px.max(1), turn.as_deref())
                .ok()?
                .ok()
        });
        photos.extend(photo);
    }
    arke_core::folder_pictures::compose(&photos, px)
}

/// The default apps' icons read this run, by extension and the size asked (#280), for the system
/// icon loader alone: a badge evicted with the decoded pictures and wanted again is taken from
/// here instead of asking Windows again. Forgotten past [`APP_ICONS_MAX`].
#[derive(Default)]
struct AppIcons(Mutex<HashMap<(String, u32), Option<Thumbnail>>>);

/// Badges [`AppIcons`] keeps: one per type and size seen, so a few hundred at most in practice.
const APP_ICONS_MAX: usize = 512;

impl AppIcons {
    /// The icon for `ext` at `px`, read with `read` the first time.
    fn get(
        &self,
        ext: &str,
        px: u32,
        read: impl FnOnce() -> Option<Thumbnail>,
    ) -> Option<Thumbnail> {
        let key = (ext.to_owned(), px);
        if let Some(icon) = self.0.lock().get(&key) {
            return icon.clone();
        }
        let icon = read();
        let mut icons = self.0.lock();
        if icons.len() >= APP_ICONS_MAX {
            icons.clear();
        }
        icons.insert(key, icon.clone());
        icon
    }
}

/// Loads what stands in for the thumbnail of the photo `preview` (a [`MediaKind::Preview`] key)
/// while it is read whole, and sends it: the thumbnail itself when it was made before (sent as the
/// photo's; then there is no preview), else the preview the photo's EXIF block carries, at its own
/// size, from a read of the file's first bytes in its disk's turn. Nothing is stored in the
/// thumbnail cache: the photo's thumbnail is, once it is read. The full read later finds the head
/// in the page cache. Background thread.
fn load_preview(
    fs: &dyn arke_core::Fs,
    turns: &DiskTurns,
    preview: &MediaKey,
    tx: &flume::Sender<MediaEvent>,
) {
    let photo = preview.photo();
    // In memory or in the cache folder: no need to touch the photo.
    if let Some(thumb) = thumb_cache().load(&photo.thumb_key(), || None) {
        let _ = tx.send(MediaEvent::Loaded(photo, Some(thumb)));
        let _ = tx.send(MediaEvent::Loaded(preview.clone(), None));
        return;
    }
    // Only where reads take turns: elsewhere the photo itself comes as soon.
    let shown = turns.turn(&preview.path).and_then(|turn| {
        let head = {
            let _turn = turn.lock();
            fs.read_head(&preview.path, PICTURE_HEAD).ok()?
        };
        exif_preview_unscaled(&head)
    });
    let _ = tx.send(MediaEvent::Loaded(preview.clone(), shown));
}

/// Side to ask Windows for a system icon of a key with `px` (0: the fixed size).
const fn icon_request_px(px: u32) -> u32 {
    if px == 0 {
        SYSTEM_ICON_SIZE
    } else if px > MAX_ICON_PX {
        MAX_ICON_PX
    } else {
        px
    }
}

/// Brings an icon bigger than `px` down to `px` on its longest side by averaging the pixels each
/// new pixel covers (so a line one new pixel wide stays fully opaque), working
/// on premultiplied colour so transparent pixels don't darken the edge. `px` 0 or an icon not
/// bigger than `px` is returned as it is (never enlarged). `None` for a malformed bitmap.
pub(crate) fn fit_icon(icon: Thumbnail, px: u32) -> Option<Thumbnail> {
    let longest = icon.width.max(icon.height);
    if px == 0 || longest <= px {
        return Some(icon);
    }
    if icon.width == 0
        || icon.height == 0
        || icon.rgba.len() != icon.width as usize * icon.height as usize * 4
    {
        return None;
    }
    let width = (icon.width * px / longest).max(1);
    let height = (icon.height * px / longest).max(1);
    let mut rgba = icon.rgba;
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    let mut rgba = box_shrink(&rgba, (icon.width, icon.height), (width, height));
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Thumbnail {
        width,
        height,
        rgba,
    })
}

/// Area average of premultiplied RGBA `src` (`from` pixels) down to `to` pixels: each output pixel
/// is the mean of the source area it covers, partial source pixels weighted by their overlap.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel arithmetic on bounded sizes"
)]
fn box_shrink(src: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let (sw, sh) = (from.0 as usize, from.1 as usize);
    let (dw, dh) = (to.0 as usize, to.1 as usize);
    let (xs, ys) = (sw as f32 / dw as f32, sh as f32 / dh as f32);
    // Source pixels a span covers, with their overlap.
    let span = |start: f32, len: f32, max: usize| {
        let end = start + len;
        (start.floor() as usize..(end.ceil() as usize).min(max)).map(move |i| {
            let w = (end.min(i as f32 + 1.) - start.max(i as f32)).max(0.);
            (i, w)
        })
    };
    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        for dx in 0..dw {
            let (mut sum, mut total) = ([0f32; 4], 0f32);
            for (y, wy) in span(dy as f32 * ys, ys, sh) {
                for (x, wx) in span(dx as f32 * xs, xs, sw) {
                    let w = wx * wy;
                    let p = &src[(y * sw + x) * 4..(y * sw + x) * 4 + 4];
                    for (s, &c) in sum.iter_mut().zip(p) {
                        *s += f32::from(c) * w;
                    }
                    total += w;
                }
            }
            let o = &mut out[(dy * dw + dx) * 4..(dy * dw + dx) * 4 + 4];
            for (o, s) in o.iter_mut().zip(sum) {
                *o = (s / total.max(f32::EPSILON) + 0.5).min(255.) as u8;
            }
        }
    }
    out
}

pub(crate) fn to_render_image(t: Thumbnail) -> Option<Arc<RenderImage>> {
    let mut bgra = t.rgba;
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(t.width, t.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// An SVG drawn as vectors to fit within `px`, with the renderer GPUI draws SVG pictures with. Drawn
/// to the width first (the renderer keeps the aspect ratio), and again to the height when that
/// came out taller than `px`. `None` when the file isn't a drawable SVG.
pub(crate) fn render_svg_thumbnail(
    renderer: &SvgRenderer,
    bytes: &[u8],
    px: u32,
) -> Option<Thumbnail> {
    let side = i32::try_from(px).ok()?;
    let svg = renderer.parse_svg(bytes).ok()?;
    let mut image = renderer
        .render_parsed(
            &svg,
            SvgSize::Size(gpui::size(DevicePixels(side), DevicePixels(side))),
        )
        .ok()?;
    let drawn = image.size(0);
    if drawn.height.0 > side {
        let scaled = i64::from(drawn.width.0) * i64::from(side) / i64::from(drawn.height.0);
        let width = i32::try_from(scaled).ok()?.max(1);
        image = renderer
            .render_parsed(
                &svg,
                SvgSize::ExactSize(gpui::size(DevicePixels(width), DevicePixels(side))),
            )
            .ok()?;
    }
    let out = image.size(0);
    // BGRA with straight alpha (the renderer undoes the premultiplication); the cache wants RGBA.
    let mut rgba = image.as_bytes(0)?.to_vec();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Thumbnail {
        width: u32::try_from(out.width.0).ok()?,
        height: u32::try_from(out.height.0).ok()?,
        rgba,
    })
}

/// Pixels with less alpha than this are ignored when judging an icon (rounding noise).
const FAINT_ALPHA: u8 = 16;
/// Brightest channel a "dark" glyph pixel may have.
const DARK_MAX: u8 = 96;
/// Widest spread between a pixel's channels for it to count as gray.
const GRAY_SPREAD: u8 = 24;

/// Whether BGRA `pixels` are a monochrome dark glyph: every visible pixel is a dark, near-gray
/// color. Windows hands out these for the light theme, and they vanish on a dark menu.
pub(crate) fn is_dark_mono(pixels: &[u8]) -> bool {
    let mut seen = false;
    for p in pixels.as_chunks::<4>().0 {
        if p[3] < FAINT_ALPHA {
            continue;
        }
        let hi = p[0].max(p[1]).max(p[2]);
        let lo = p[0].min(p[1]).min(p[2]);
        if hi > DARK_MAX || hi - lo > GRAY_SPREAD {
            return false;
        }
        seen = true;
    }
    seen
}

/// A Windows menu icon, with a copy drawn in the dark theme's text color when the icon is a dark
/// monochrome glyph. Made once, where the icon is decoded, not per frame.
#[derive(Clone)]
pub(crate) struct MenuIcon {
    image: Arc<RenderImage>,
    light_on_dark: Option<Arc<RenderImage>>,
}

impl MenuIcon {
    pub(crate) fn new(image: Arc<RenderImage>) -> Self {
        let light_on_dark = recolored(&image);
        Self {
            image,
            light_on_dark,
        }
    }

    /// The image to draw in the current theme.
    pub(crate) fn shown(&self) -> Arc<RenderImage> {
        match &self.light_on_dark {
            Some(twin) if crate::theme::is_dark() => Arc::clone(twin),
            _ => Arc::clone(&self.image),
        }
    }

    /// The icon as Windows gave it.
    pub(crate) const fn original(&self) -> &Arc<RenderImage> {
        &self.image
    }
}

/// `image` redrawn in the dark theme's text color, keeping each pixel's alpha, if it is a dark
/// monochrome glyph.
fn recolored(image: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let (w, h) = (
        u32::try_from(size.width.0).ok()?,
        u32::try_from(size.height.0).ok()?,
    );
    let bytes = image.as_bytes(0).filter(|b| is_dark_mono(b))?;
    let ink = crate::theme::dark_text();
    let [b, g, r] = [ink.b, ink.g, ink.r].map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
    let mut pixels = bytes.to_vec();
    for p in pixels.as_chunks_mut::<4>().0 {
        p[..3].copy_from_slice(&[b, g, r]);
    }
    let buffer = image::RgbaImage::from_raw(w, h, pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// The loader of pictures the system's thumbnail providers make in the thumbnail host: videos'
/// frames and audio's covers ([`MediaKind::Video`]). One at a time: the host makes them one by one
/// anyway.
fn video_loader(
    services: &Services,
    tx: &flume::Sender<MediaEvent>,
    turns: &Arc<DiskTurns>,
) -> Loader<MediaKey> {
    let shell = Arc::clone(&services.shell);
    let fs = Arc::clone(&services.fs);
    #[cfg(not(windows))]
    let turns = Arc::clone(turns);
    #[cfg(windows)]
    let _ = turns;
    let tx = tx.clone();
    // Files Windows had no thumbnail for: not asked again this run (each try can take seconds,
    // and a broken file stays broken). A changed file has a new key. Not when the host couldn't
    // be asked at all: that's not the file's doing.
    let failed: Arc<parking_lot::Mutex<HashSet<ThumbKey>>> = Arc::default();
    Loader::new("video-thumbnail", 1, move |key: &MediaKey| {
        let thumb_key = key.thumb_key();
        let thumb = if failed.lock().contains(&thumb_key) {
            None
        } else if (is_ts_path(&key.path) || is_mod_path(&key.path))
            && !is_ts_stream(fs.as_ref(), &key.path, key.modified, key.size)
        {
            // TypeScript, not a recording, or a `.mod` that isn't a video (a Go module file, any
            // text): Windows isn't asked.
            failed.lock().insert(thumb_key);
            None
        } else {
            let mut unavailable = false;
            let made = thumb_cache().load(&thumb_key, || {
                // Elsewhere a thumbnailer of the desktop's reads the file here: on a disk that
                // seeks, in its turn, as the pictures are read.
                #[cfg(not(windows))]
                let turn = turns.turn(&key.path);
                #[cfg(not(windows))]
                let _turn = turn.as_ref().map(|turn| turn.lock());
                shell
                    .video_thumbnail(&key.path, key.px.max(1))
                    .unwrap_or_else(|_| {
                        unavailable = true;
                        None
                    })
            });
            if unavailable {
                let _ = tx.send(MediaEvent::Unavailable(key.clone()));
                return;
            }
            if made.is_none() {
                failed.lock().insert(thumb_key);
                // A type with a registered provider that made none for this file goes back to its
                // type icon.
                remember_no_preview(key);
            }
            made
        };
        let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
    })
}

impl MediaStore {
    /// The global media cache, if a view has made it already (a page that has no services of its
    /// own, such as the Recycle Bin's, takes what is there).
    pub(crate) fn existing(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalMedia>().map(|g| g.0.clone())
    }

    /// Get the global media cache, creating it on first use.
    pub(crate) fn global(services: &Services, cx: &mut App) -> Entity<Self> {
        if let Some(g) = cx.try_global::<GlobalMedia>() {
            return g.0.clone();
        }
        let services = services.clone();
        let store = cx.new(|cx| Self::new(services, cx));
        cx.set_global(GlobalMedia(store.clone()));
        store
    }

    #[expect(clippy::too_many_lines, reason = "one short loader per kind of media")]
    fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = flume::unbounded::<MediaEvent>();
        let turns = Arc::new(DiskTurns::new(drive_seeks));
        let thumbs = {
            let fs = Arc::clone(&services.fs);
            let turns = Arc::clone(&turns);
            let tx = tx.clone();
            // The renderer GPUI draws SVG pictures with, so a thumbnail looks as the file does.
            let svg_renderer = cx.svg_renderer();
            Loader::new("thumbnail", 3, move |key: &MediaKey| {
                if key.kind == MediaKind::Preview {
                    load_preview(fs.as_ref(), &turns, key, &tx);
                    return;
                }
                #[cfg(test)]
                THUMBNAIL_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let ext = key
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map_or_else(String::new, str::to_ascii_lowercase);
                let design = design_file(&ext);
                let raw = arke_core::raw::is_raw_extension(&ext);
                let thumb = thumb_cache().load(&key.thumb_key(), || match design {
                    // Only the part that holds the picture is read, however big the file is.
                    Some(design) => arke_core::thumbs::design_thumbnail(
                        fs.as_ref(),
                        &key.path,
                        design,
                        key.px.max(1),
                    ),
                    // A camera raw file: the preview it carries (#333), the same way.
                    None if raw => {
                        arke_core::thumbs::raw_thumbnail(fs.as_ref(), &key.path, key.px.max(1))
                    }
                    // An SVG is drawn as vectors at the size asked for, in this same thread.
                    None if is_svg_extension(&ext) => {
                        let bytes = fs.read(&key.path, MAX_THUMBNAIL_SOURCE).ok()?;
                        let thumb = render_svg_thumbnail(&svg_renderer, &bytes, key.px.max(1));
                        if thumb.is_none() {
                            // Not one the renderer can draw: asked of Windows from now on.
                            remember(&mut ASK_WINDOWS.lock(), key);
                        }
                        thumb
                    }
                    // A picture: a big JPEG's EXIF preview when it is big enough, read alone;
                    // otherwise the whole file. Reads of a spinning disk take turns.
                    None => {
                        let turn = turns.turn(&key.path);
                        let thumb = picture_thumbnail(
                            fs.as_ref(),
                            &key.path,
                            key.px.max(1),
                            turn.as_deref(),
                        )
                        .ok()?
                        .ok();
                        if thumb.is_none() {
                            // Too big to decode here (#824), or a kind of file the decoder doesn't
                            // know (#751): asked of Windows from now on.
                            remember(&mut ASK_WINDOWS.lock(), key);
                        }
                        thumb
                    }
                });
                if (design.is_some() || raw) && thumb.is_none() {
                    remember_no_preview(key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let icons = {
            let shell = Arc::clone(&services.shell);
            let fs = Arc::clone(&services.fs);
            let tx = tx.clone();
            let app_icons = AppIcons::default();
            Loader::new("system-icon", 1, move |key: &MediaKey| {
                // Asked at the size it is drawn at (Windows then returns its hand-made small
                // frame), and brought down to exactly that: drawn from a bigger bitmap the GPU
                // samples every few source pixels and drops one-pixel lines.
                let icon = match key.kind {
                    MediaKind::FolderIcon => {
                        let px = if key.px == 0 {
                            SYSTEM_ICON_SIZE
                        } else {
                            key.px
                        };
                        match folder_look(fs.as_ref(), shell.as_ref(), &key.path, px) {
                            Some(FolderLook::Known(kind)) => {
                                let _ = tx.send(MediaEvent::Known(key.clone(), kind));
                                return;
                            }
                            Some(FolderLook::Icon(icon)) => Some(icon),
                            None => None,
                        }
                    }
                    MediaKind::AppBadge => key.type_icon_extension().and_then(|ext| {
                        let px = icon_request_px(key.px);
                        app_icons.get(ext, key.px, || shell.app_icon(ext, px))
                    }),
                    _ => match key.type_icon_extension() {
                        Some(ext) => shell.type_icon(ext, key.px),
                        None if is_url_path(&key.path) => url_look(
                            fs.as_ref(),
                            shell.as_ref(),
                            &key.path,
                            icon_request_px(key.px),
                        ),
                        None => shell.file_icon(&key.path, icon_request_px(key.px)),
                    },
                }
                .and_then(|icon| fit_icon(icon, key.px));
                let _ = tx.send(MediaEvent::Loaded(key.clone(), icon));
            })
        };
        let videos = video_loader(&services, &tx, &turns);
        let clouds = cloud::loader(&services, &tx);
        let pdfs = {
            let shell = Arc::clone(&services.shell);
            #[cfg(not(windows))]
            let turns = Arc::clone(&turns);
            let tx = tx.clone();
            // Rendered in the thumbnail host, like videos: a damaged file can stall or crash the
            // renderer, and the host is ended after a timeout. A failed or unsupported file
            // (encrypted, damaged) stays a type icon: the store remembers the `None`. A host that
            // can't be asked at all says nothing about the file, so nothing is remembered.
            Loader::new("pdf-thumbnail", 2, move |key: &MediaKey| {
                let mut unavailable = false;
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    // As a video's: a thumbnailer or poppler reads the file, in its disk's turn.
                    #[cfg(not(windows))]
                    let turn = turns.turn(&key.path);
                    #[cfg(not(windows))]
                    let _turn = turn.as_ref().map(|turn| turn.lock());
                    shell
                        .pdf_thumbnail(&key.path, key.px.max(1))
                        .unwrap_or_else(|_| {
                            unavailable = true;
                            None
                        })
                });
                if unavailable {
                    let _ = tx.send(MediaEvent::Unavailable(key.clone()));
                    return;
                }
                if thumb.is_none() {
                    // The renderer can't open it; a PDF program's thumbnail provider may (#751).
                    remember(&mut ASK_WINDOWS.lock(), key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let devices = {
            let shell = Arc::clone(&services.shell);
            let tx = tx.clone();
            // One at a time, as a phone answers; what scrolled away is forgotten, so opening
            // another folder waits for one picture at most.
            Loader::new("device-thumbnail", 1, move |key: &MediaKey| {
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    let picture = shell
                        .device_thumbnail(&key.path)
                        .inspect_err(|e| log::info!("no picture from the device: {e}"))
                        .ok()?;
                    let thumb = picture.and_then(|bytes| decode_thumbnail(&bytes, key.px).ok());
                    if thumb.is_none() {
                        remember_no_preview(key);
                    }
                    thumb
                });
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let folder_pictures = {
            let fs = Arc::clone(&services.fs);
            let shell = Arc::clone(&services.shell);
            let turns = Arc::clone(&turns);
            let tx = tx.clone();
            // Two at a time, and only the folders on screen and a page around them: the queue
            // forgets the rest when a view scrolls on, so a folder of thousands of subfolders is
            // never read all at once. One that holds no picture is remembered (until it changes)
            // and keeps the plain folder icon, which is what it shows until then.
            Loader::new("folder-pictures", 2, move |key: &MediaKey| {
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    folder_pictures(fs.as_ref(), shell.as_ref(), &turns, &key.path, key.px)
                });
                if thumb.is_none() {
                    remember_no_preview(key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        thumb_cache().count_in_background();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv_async().await {
                if this.update(cx, |this, cx| this.handle(event, cx)).is_err() {
                    break;
                }
            }
        });
        // A closed window's views pin nothing anymore.
        let this = cx.weak_entity();
        let window_closed = cx.on_window_closed(move |cx, window| {
            let _ = this.update(cx, |this, cx| {
                if this.pins.forget_window(window) {
                    this.apply_wanted();
                    this.evict(cx);
                }
            });
        });
        Self {
            services,
            decoded: Decoded::new(CACHE_BUDGET),
            pins: Pins::default(),
            thumbs,
            icons,
            videos,
            clouds,
            pdfs,
            folder_pictures,
            devices,
            decoded_in_frame: false,
            resend: false,
            local_disk: HashMap::new(),
            local_pending: HashSet::new(),
            turns,
            #[cfg(not(windows))]
            mount_points: None,
            #[cfg(not(windows))]
            mounts_pending: false,
            known: HashMap::new(),
            tx,
            _task: task,
            _window_closed: window_closed,
        }
    }

    fn handle(&mut self, event: MediaEvent, cx: &mut Context<Self>) {
        match event {
            MediaEvent::Loaded(key, thumb) => {
                // Tell the queue the result was taken (it's redone only if evicted and requested
                // again).
                match key.kind {
                    MediaKind::Thumbnail | MediaKind::Preview => self.thumbs.acknowledge(&key),
                    MediaKind::SystemIcon | MediaKind::FolderIcon | MediaKind::AppBadge => {
                        self.icons.acknowledge(&key);
                    }
                    MediaKind::Video => self.videos.acknowledge(&key),
                    MediaKind::Cloud => self.clouds.acknowledge(&key),
                    MediaKind::Pdf => self.pdfs.acknowledge(&key),
                    MediaKind::FolderPictures => self.folder_pictures.acknowledge(&key),
                    MediaKind::Device => self.devices.acknowledge(&key),
                }
                if key.kind == MediaKind::FolderIcon {
                    // Its desktop.ini was read again and says otherwise now.
                    self.known.remove(&key.path);
                }
                // A preview made while its photo's thumbnail came (from the cache) is no use.
                let late = key.kind == MediaKind::Preview && self.decoded.contains(&key.photo());
                // A cloud file without one is only set aside for a while (`media/cloud.rs`).
                let aside = key.kind == MediaKind::Cloud && thumb.is_none();
                if !late && !aside {
                    self.drop_preview(&key, cx);
                    self.insert(key, thumb);
                    self.evict(cx);
                }
            }
            MediaEvent::Known(key, kind) => {
                self.icons.acknowledge(&key);
                self.known.insert(key.path.clone(), kind);
                // No picture: not asked again until evicted, like a folder with no custom icon.
                self.insert(key, None);
                self.evict(cx);
            }
            MediaEvent::Unavailable(key) => {
                match key.kind {
                    MediaKind::Pdf => self.pdfs.acknowledge(&key),
                    MediaKind::Cloud => self.clouds.acknowledge(&key),
                    _ => self.videos.acknowledge(&key),
                }
                // Asked again when the next frame ends.
                self.resend = true;
            }
            MediaEvent::Later(key, wait) => {
                // Not acknowledged until then, so the loader leaves it alone.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        this.handle(MediaEvent::Unavailable(key), cx);
                    });
                })
                .detach();
                return;
            }
            MediaEvent::LocalDisk(root, local) => {
                self.local_pending.remove(&root);
                self.local_disk.insert(root, local);
            }
            #[cfg(not(windows))]
            MediaEvent::Mounts(points) => {
                self.mounts_pending = false;
                // A point no longer mounted is checked again if something is mounted there.
                self.local_disk.retain(|root, _| points.contains(root));
                self.turns.set_mount_points(points.clone());
                self.mount_points = Some(points);
            }
        }
        cx.notify();
    }

    fn insert(&mut self, key: MediaKey, thumb: Option<Thumbnail>) {
        let image = thumb.and_then(to_render_image);
        let pixels = image.as_deref().map_or(0, image_bytes);
        let preview = key.kind == MediaKind::Preview;
        if preview && let Some(image) = &image {
            PREVIEW_IMAGES.lock().insert(image.id);
        }
        // A copy made while one was already here (decoded in the frame while the loader made it
        // too) was never drawn: dropping it is enough.
        if let Some(unused) = self.decoded.insert(key, image, pixels)
            && preview
        {
            PREVIEW_IMAGES.lock().remove(&unused.id);
        }
    }

    /// Once the thumbnail `key` is in (or found not to load), the preview that stood in for it
    /// goes ([`MediaKind::Preview`]).
    fn drop_preview(&mut self, key: &MediaKey, cx: &mut App) {
        if key.kind != MediaKind::Thumbnail {
            return;
        }
        let preview = MediaKey {
            kind: MediaKind::Preview,
            ..key.clone()
        };
        if let Some(image) = self.decoded.remove(&preview) {
            free_image(image, cx);
        }
    }

    /// Frees the least recently used decoded images over the budget, except the ones a view wants
    /// and the other-size pictures standing in for those still loading.
    fn evict(&mut self, cx: &mut App) {
        if !self.decoded.over_budget() {
            return;
        }
        let stand_ins: HashSet<MediaKey> = self
            .pins
            .pinned()
            .filter(|key| !self.decoded.contains(key))
            .filter_map(|key| self.stand_in(key))
            .collect();
        let pins = &self.pins;
        for image in self
            .decoded
            .evict(|key| pins.is_pinned(key) || stand_ins.contains(key))
        {
            free_image(image, cx);
        }
    }

    /// Loaded thumbnails and icons (for the benchmark report).
    pub(crate) fn loaded_count(&self) -> usize {
        self.decoded.image_count()
    }

    /// Loaded entries (tests).
    #[cfg(test)]
    pub(crate) fn loaded(&self) -> Vec<(PathBuf, MediaKind)> {
        let mut v: Vec<_> = self
            .decoded
            .iter()
            .filter(|(_, img)| img.is_some())
            .map(|(k, _)| (k.path.clone(), k.kind))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Frees every decoded image and forgets what was wanted, like scrolling far away and back.
    /// Used when the last window closes, and by tests.
    pub(crate) fn drop_decoded(&mut self, cx: &mut App) {
        for image in self.decoded.drain() {
            free_image(image, cx);
        }
        self.known.clear();
        self.pins.clear();
        self.decoded_in_frame = false;
    }

    /// How many items the views want at once (tests).
    #[cfg(test)]
    pub(crate) fn wanted_count(&self) -> usize {
        self.pins.wanted().len()
    }

    /// Decoded bytes held (tests).
    #[cfg(test)]
    pub(crate) const fn decoded_bytes(&self) -> usize {
        self.decoded.bytes()
    }

    /// Takes a picture as if a loader had made it (tests).
    #[cfg(test)]
    pub(crate) fn deliver(
        &mut self,
        key: MediaKey,
        thumb: Option<Thumbnail>,
        cx: &mut Context<Self>,
    ) {
        self.handle(MediaEvent::Loaded(key, thumb), cx);
    }

    /// With no window open: frees decoded images and the in-memory compressed thumbnails. The
    /// disk cache stays, so the next window gets its thumbnails back without decoding again.
    pub(crate) fn release_all(cx: &mut App) {
        if let Some(store) = cx.try_global::<GlobalMedia>().map(|g| g.0.clone()) {
            store.update(cx, |store, cx| store.drop_decoded(cx));
        }
        thumb_cache().release_memory();
    }

    /// Which of Windows' own folders the folder at `path` is, as its `desktop.ini` says (#915),
    /// once its custom icon was looked for ([`MediaKind::FolderIcon`]).
    pub(crate) fn known_folder(&self, path: &Path) -> Option<KnownFolder> {
        self.known.get(path).copied()
    }

    /// Whether any folder was found to be one of Windows' own by its `desktop.ini`: until then
    /// rows don't look ([`Self::known_folder`]).
    pub(crate) fn knows_folders(&self) -> bool {
        !self.known.is_empty()
    }

    /// Loaded image (`None` if failed or not loaded yet).
    pub(crate) fn get(&self, key: &MediaKey) -> Option<Arc<RenderImage>> {
        self.decoded.image(key).cloned()
    }

    /// Like [`Self::get`], but while a thumbnail isn't loaded at this size yet, the same file's
    /// thumbnail at the closest other size (after an icon size change the grid keeps its pictures
    /// instead of blinking to type icons).
    pub(crate) fn get_or_nearby(&self, key: &MediaKey) -> Option<Arc<RenderImage>> {
        if self.decoded.contains(key) {
            return self.get(key);
        }
        self.stand_in(key).and_then(|other| self.get(&other))
    }

    /// For a picture not loaded at its own size: the key of the same file's picture at the closest
    /// other size that is loaded, else of its EXIF preview ([`MediaKind::Preview`]).
    fn stand_in(&self, key: &MediaKey) -> Option<MediaKey> {
        if !key.kind.is_picture() {
            return None;
        }
        let mut others: Vec<u32> = SOURCE_SIZES.into_iter().filter(|&s| s != key.px).collect();
        others.sort_by_key(|&s| s.abs_diff(key.px));
        let mut probe = key.clone();
        others
            .into_iter()
            .find_map(|px| {
                probe.px = px;
                self.decoded.image(&probe).is_some().then(|| probe.clone())
            })
            .or_else(|| {
                let preview = key.preview()?;
                self.decoded.image(&preview).is_some().then_some(preview)
            })
    }

    /// Whether the photo of `preview` (a [`MediaKind::Preview`] key, on a disk that seeks) has
    /// nothing to show until it is read whole: its preview not tried yet, no other size of it
    /// decoded, and no compressed copy of its thumbnail in memory (which a frame decodes at once).
    fn wants_preview(&self, preview: &MediaKey) -> bool {
        let photo = preview.photo();
        !self.decoded.contains(preview)
            && self.stand_in(&photo).is_none()
            && thumb_cache().in_memory(&photo.thumb_key()).is_none()
    }

    /// The volume `dir` is on, which thumbnails are allowed by: its drive root on Windows
    /// ([`drive_root`]); elsewhere its mount point ([`mount_root`]) once the mount points are
    /// read, `None` until then (they are read in the background, a redraw following). No system
    /// call: the UI thread asks every frame.
    #[cfg_attr(
        windows,
        expect(clippy::unused_self, reason = "the mount points are kept on unix only")
    )]
    fn volume_of(&mut self, dir: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            drive_root(dir)
        }
        #[cfg(not(windows))]
        {
            if self.mount_points.is_none() && !self.mounts_pending {
                self.read_mount_points();
            }
            mount_root(self.mount_points.as_deref()?, dir)
        }
    }

    /// Unix: reads the mount points again, in the background; they replace the old ones when
    /// read (`MediaEvent::Mounts`).
    #[cfg(not(windows))]
    fn read_mount_points(&mut self) {
        self.mounts_pending = true;
        let tx = self.tx.clone();
        crate::platform::spawn_thread("mount-points", move || {
            let _ = tx.send(MediaEvent::Mounts(crate::platform::sys::mount_points()));
        });
    }

    /// Unix: the mount table changed (a disk or share mounted or unmounted): the mount points
    /// are read again, so folders there get their thumbnails.
    #[cfg(not(windows))]
    pub(crate) fn mounts_changed(cx: &mut App) {
        if let Some(store) = Self::existing(cx) {
            store.update(cx, |store, _| store.read_mount_points());
        }
    }

    /// Windows: drives came or went. What each drive letter seen so far is gets asked again,
    /// since the letter may be another disk now: a USB disk plugged in where there was none, or
    /// one still mounting when first asked, had no thumbnails until Arke restarted (#1380). Each
    /// keeps what it had until the answer comes, so nothing shown blinks.
    #[cfg(windows)]
    pub(crate) fn drives_changed(cx: &mut App) {
        if let Some(store) = Self::existing(cx) {
            store.update(cx, |store, _| store.recheck_drives());
        }
    }

    #[cfg(windows)]
    fn recheck_drives(&mut self) {
        let roots: Vec<PathBuf> = (self.local_disk.keys())
            .filter(|root| !self.local_pending.contains(*root))
            .cloned()
            .collect();
        if roots.is_empty() {
            return;
        }
        self.local_pending.extend(roots.iter().cloned());
        let shell = Arc::clone(&self.services.shell);
        let turns = Arc::clone(&self.turns);
        let tx = self.tx.clone();
        crate::platform::spawn_thread("local-disk", move || {
            for root in roots {
                let local = shell.is_local_disk(&root);
                if local {
                    drop(turns.turn(&root));
                }
                let _ = tx.send(MediaEvent::LocalDisk(root, local));
            }
        });
    }

    /// Whether this folder can get thumbnails and system icons. The first time a drive is seen this
    /// returns false, and a redraw follows once the background check finishes (drives are never
    /// probed on the UI thread).
    pub(crate) fn media_allowed(&mut self, dir: &Path) -> bool {
        let Some(root) = self.volume_of(dir) else {
            return false;
        };
        if let Some(&local) = self.local_disk.get(&root) {
            return local;
        }
        if self.local_pending.insert(root.clone()) {
            let shell = Arc::clone(&self.services.shell);
            let turns = Arc::clone(&self.turns);
            let tx = self.tx.clone();
            let spawned = std::thread::Builder::new()
                .name("local-disk".into())
                .spawn(move || {
                    let local = shell.is_local_disk(&root);
                    if local {
                        // Whether its disk seeks is known before its first thumbnail is asked
                        // for, so photos' previews come first there (`apply_wanted`).
                        drop(turns.turn(&root));
                    }
                    let _ = tx.send(MediaEvent::LocalDisk(root, local));
                });
            if let Err(err) = spawned {
                log::error!("cannot spawn thread: {err}");
            }
        }
        false
    }

    /// Already probed and known to be a network location (thumbnails there load only with "Show
    /// thumbnails on network locations" on). Still-probing locations count as not remote (redraws
    /// when done).
    pub(crate) fn known_remote(&mut self, dir: &Path) -> bool {
        let volume = self.volume_of(dir);
        is_network_location(volume.as_deref(), dir, &self.local_disk)
    }

    /// `view` (an explorer pane) starts drawing in `window`. What it asks for until the frame ends
    /// replaces what it wanted before, so asking for nothing lets its pictures go; views of this
    /// window that don't draw now (a tab switched away) stop holding theirs.
    pub(crate) fn drawing(&mut self, window: WindowId, view: EntityId, cx: &mut Context<Self>) {
        self.open_frame(cx);
        self.pins.drawing(window, view);
    }

    /// Items `view`'s main list needs now (in priority order); it may ask several times per frame
    /// (one list per group). Already cached ones are skipped; ones with a compressed copy in memory
    /// are decoded right away while that stays within a few milliseconds, so scrolling back shows
    /// them in the same frame.
    pub(crate) fn want(&mut self, view: EntityId, keys: Vec<MediaKey>, cx: &mut Context<Self>) {
        self.open_frame(cx);
        let start = Instant::now();
        for key in &keys {
            if start.elapsed() > SYNC_DECODE {
                break;
            }
            if !key.kind.is_picture() || self.decoded.contains(key) {
                continue;
            }
            if let Some(thumb) = thumb_cache()
                .in_memory(&key.thumb_key())
                .and_then(|bytes| arke_core::thumb_cache::decode(&bytes))
            {
                self.drop_preview(key, cx);
                self.insert(key.clone(), Some(thumb));
                self.decoded_in_frame = true;
            }
        }
        self.pins.want(view, false, keys);
    }

    /// Items for `view`'s side column: queued after every main list and never cancel them.
    pub(crate) fn want_side(
        &mut self,
        view: EntityId,
        keys: Vec<MediaKey>,
        cx: &mut Context<Self>,
    ) {
        self.open_frame(cx);
        self.pins.want(view, true, keys);
    }

    /// Ends the frame once the update under way is done. Not now: this runs while a window draws,
    /// and `drop_image` skips the window being updated, so its GPU atlas would keep every freed
    /// thumbnail.
    fn open_frame(&mut self, cx: &mut Context<Self>) {
        if self.pins.frame_open() {
            return;
        }
        let this = cx.entity();
        cx.defer(move |cx| this.update(cx, Self::end_frame));
    }

    /// What the views asked for this frame takes effect: the loaders hear of it (only if it
    /// changed) and what no view holds anymore may be evicted.
    fn end_frame(&mut self, cx: &mut Context<Self>) {
        let changed = self.pins.end_frame();
        let resend = std::mem::take(&mut self.resend);
        let decoded = std::mem::take(&mut self.decoded_in_frame);
        if changed || resend {
            self.apply_wanted();
        }
        if changed || decoded {
            self.evict(cx);
        }
    }

    fn apply_wanted(&mut self) {
        let keys = self.pins.wanted();
        let (mut thumbs, mut icons, mut videos) = (Vec::new(), Vec::new(), Vec::new());
        let mut clouds = Vec::new();
        let (mut pdfs, mut folders, mut devices) = (Vec::new(), Vec::new(), Vec::new());
        for key in &keys {
            if self.decoded.contains(key) {
                continue;
            }
            match key.kind {
                MediaKind::Thumbnail | MediaKind::Preview => thumbs.push(key.clone()),
                MediaKind::SystemIcon | MediaKind::FolderIcon | MediaKind::AppBadge => {
                    icons.push(key.clone());
                }
                MediaKind::Video => videos.push(key.clone()),
                MediaKind::Cloud => clouds.push(key.clone()),
                MediaKind::Pdf => pdfs.push(key.clone()),
                MediaKind::FolderPictures => folders.push(key.clone()),
                MediaKind::Device => devices.push(key.clone()),
            }
        }
        // On a disk that seeks, by folder (nearly always one for the whole list).
        let mut seeks_in: Option<(PathBuf, bool)> = None;
        let thumbs = with_previews(thumbs, |preview| {
            let dir = preview.path.parent().unwrap_or(&preview.path);
            let cached = seeks_in
                .as_ref()
                .filter(|(known, _)| known == dir)
                .map(|(_, seeks)| *seeks);
            let seeks = if let Some(seeks) = cached {
                seeks
            } else {
                let seeks = self.turns.seeks(&preview.path) == Some(true);
                seeks_in = Some((dir.to_path_buf(), seeks));
                seeks
            };
            seeks && self.wants_preview(preview)
        });
        self.thumbs.set_wanted(thumbs);
        self.icons.set_wanted(icons);
        self.videos.set_wanted(videos);
        self.clouds.set_wanted(clouds);
        self.pdfs.set_wanted(pdfs);
        self.folder_pictures.set_wanted(folders);
        self.devices.set_wanted(devices);
        // Wanted ones become the most recently used, the first (on screen) last: once no view
        // holds them, they are the last to go.
        for key in keys.iter().rev() {
            self.decoded.touch(key);
        }
    }
}

/// The thumbnail loader's queue for the thumbnails `wanted` (in priority order, visible ones
/// first): the previews of the JPEGs among them bigger than their EXIF preview
/// ([`MediaKey::preview`]) that `stand_in` says should have one, in the same order, then the
/// thumbnails themselves. So on a disk that seeks every photo wanted shows its preview, from a short
/// read each, before any is read whole.
fn with_previews(
    wanted: Vec<MediaKey>,
    mut stand_in: impl FnMut(&MediaKey) -> bool,
) -> Vec<MediaKey> {
    let mut previews = Vec::new();
    for preview in wanted.iter().filter_map(MediaKey::preview) {
        if stand_in(&preview) {
            previews.push(preview);
        }
    }
    if previews.is_empty() {
        return wanted;
    }
    previews.into_iter().chain(wanted).collect()
}

/// Whether `path` ends in `.ts` (any case): a video only if its content says so.
fn is_ts_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ts"))
}

/// Whether `path` ends in `.mod` (any case): a video only if its content says so (#1607).
fn is_mod_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mod"))
}

/// Whether the `.ts` or `.mod` file at `path` (as listed: `modified`, `size`) is a recording, read
/// and remembered by [`sniffed_kind`] so the preview and Quick Look know it too. Background
/// thread.
fn is_ts_stream(
    fs: &dyn arke_core::Fs,
    path: &Path,
    modified: Option<SystemTime>,
    size: u64,
) -> bool {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let entry = Entry::new(name, arke_core::EntryKind::File, size, modified, 0);
    sniffed_kind(fs, path, &entry) == FileKind::Video
}

fn image_bytes(image: &RenderImage) -> usize {
    let size = image.size(0);
    (size.width.0 as usize) * (size.height.0 as usize) * 4
}

/// Frees `image` from every window's GPU atlas once the update under way is done. GPUI leaves out
/// the window it is updating, and nearly everything runs inside one (rendering, key and mouse
/// handlers), so dropping it right away kept that window's copy in video memory: the preview pane
/// kept every picture it had shown, about 7 MB each.
pub(crate) fn drop_image_later(image: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(image, None));
}

/// Frees an image the media store let go ([`drop_image_later`]); a preview stops being one.
fn free_image(image: Arc<RenderImage>, cx: &mut App) {
    PREVIEW_IMAGES.lock().remove(&image.id);
    // Remove from every window's GPU atlas; dropping the reference alone leaves the texture in
    // video memory.
    drop_image_later(image, cx);
}

#[cfg(test)]
mod dark_mono_tests {
    use super::{MenuIcon, is_dark_mono};
    use gpui::RenderImage;
    use std::sync::Arc;

    /// BGRA pixels from (b, g, r, a) tuples.
    fn px(list: &[[u8; 4]]) -> Vec<u8> {
        list.concat()
    }

    #[test]
    fn dark_gray_glyph_is_mono() {
        assert!(is_dark_mono(&px(&[
            [20, 20, 20, 255],
            [30, 30, 30, 255],
            [0, 0, 0, 0]
        ])));
    }

    #[test]
    fn colored_icon_is_not_mono() {
        assert!(!is_dark_mono(&px(&[
            [200, 120, 30, 255],
            [20, 20, 20, 255]
        ])));
        assert!(!is_dark_mono(&px(&[[30, 30, 90, 255]])));
    }

    #[test]
    fn gray_antialiased_edges_stay_mono() {
        assert!(is_dark_mono(&px(&[
            [10, 10, 10, 255],
            [60, 60, 60, 128],
            [90, 90, 90, 40],
            [0, 0, 0, 0],
        ])));
    }

    #[test]
    fn empty_or_transparent_is_not_mono() {
        assert!(!is_dark_mono(&[]));
        assert!(!is_dark_mono(&px(&[[0, 0, 0, 0], [5, 5, 5, 0]])));
    }

    #[test]
    fn light_gray_glyph_is_not_mono() {
        assert!(!is_dark_mono(&px(&[[220, 220, 220, 255]])));
    }

    #[test]
    fn twin_keeps_alpha_and_changes_color() {
        let buffer =
            image::RgbaImage::from_raw(2, 1, px(&[[10, 10, 10, 255], [0, 0, 0, 0]])).unwrap();
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let icon = MenuIcon::new(image);
        let twin = icon.light_on_dark.as_ref().expect("dark glyph gets a twin");
        let bytes = twin.as_bytes(0).unwrap();
        assert_eq!([bytes[3], bytes[7]], [255, 0]);
        assert!(bytes[0] > 100);
        // The original is untouched.
        assert_eq!(icon.original().as_bytes(0).unwrap()[0], 10);
    }
}

#[cfg(test)]
mod icon_fit_tests {
    use super::{MediaKey, MediaKind, fit_icon, icon_request_px, icon_source_px};
    use arke_core::thumbs::Thumbnail;
    use std::path::PathBuf;

    /// `side` x `side`, opaque `ink` in the first `stripe` columns, transparent elsewhere.
    fn left_stripe(side: u32, stripe: u32, ink: [u8; 4]) -> Thumbnail {
        let mut rgba = Vec::new();
        for _ in 0..side {
            for x in 0..side {
                rgba.extend_from_slice(if x < stripe { &ink } else { &[0, 0, 0, 0] });
            }
        }
        Thumbnail {
            width: side,
            height: side,
            rgba,
        }
    }

    #[test]
    fn an_icon_at_its_size_is_untouched() {
        let icon = left_stripe(16, 1, [10, 120, 10, 255]);
        assert_eq!(fit_icon(icon.clone(), 16), Some(icon.clone()));
        assert_eq!(fit_icon(icon.clone(), 0), Some(icon.clone()));
        // Never enlarged.
        assert_eq!(fit_icon(icon.clone(), 64), Some(icon));
    }

    #[test]
    fn an_opaque_left_column_survives_the_shrink() {
        // Content touching the left edge: a stripe 4 px wide in 64 is one column in 16.
        let small = fit_icon(left_stripe(64, 4, [10, 120, 10, 255]), 16).unwrap();
        assert_eq!((small.width, small.height), (16, 16));
        for y in 0..16usize {
            let p = &small.rgba[y * 16 * 4..y * 16 * 4 + 4];
            assert!(p[3] >= 250, "row {y} left column faded: {p:?}");
            assert!(p[0].abs_diff(10) <= 12 && p[1].abs_diff(120) <= 12, "{p:?}");
        }
        // The right half stays empty.
        assert_eq!(small.rgba[15 * 4 + 3], 0);
    }

    #[test]
    fn transparent_pixels_do_not_darken_the_edge() {
        // White on the left half, transparent black on the right.
        let icon = left_stripe(64, 32, [255, 255, 255, 255]);
        let small = fit_icon(icon, 16).unwrap();
        for p in small.rgba.as_chunks::<4>().0 {
            if p[3] >= 128 {
                assert!(p[..3].iter().all(|&c| c >= 240), "dark fringe: {p:?}");
            }
        }
    }

    #[test]
    fn the_longest_side_is_fitted_and_the_ratio_kept() {
        let wide = Thumbnail {
            width: 64,
            height: 32,
            rgba: vec![255; 64 * 32 * 4],
        };
        let small = fit_icon(wide, 16).unwrap();
        assert_eq!((small.width, small.height), (16, 8));
        let broken = Thumbnail {
            width: 64,
            height: 64,
            rgba: vec![0; 10],
        };
        assert!(fit_icon(broken, 16).is_none());
    }

    #[test]
    fn icons_are_asked_at_the_physical_size_they_are_drawn() {
        assert_eq!(icon_source_px(16., 1.), 16);
        assert_eq!(icon_source_px(16., 1.25), 20);
        assert_eq!(icon_source_px(16., 1.5), 24);
        assert_eq!(icon_source_px(16., 2.), 32);
        // Tile icons are asked at their drawn size too, scale included (#748).
        assert_eq!(icon_source_px(48., 2.), 96);
        assert_eq!(icon_source_px(64., 1.5), 96);
        assert_eq!(icon_source_px(128., 1.), 128);
        assert_eq!(icon_source_px(160., 1.5), 240);
        // The largest frame is the limit; a scale below 1 doesn't shrink it.
        assert_eq!(icon_source_px(160., 2.), 256);
        assert_eq!(icon_source_px(16., 0.5), 16);
        assert_eq!(icon_request_px(0), 64);
        assert_eq!(icon_request_px(20), 20);
        assert_eq!(icon_request_px(96), 96);
        assert_eq!(icon_request_px(300), 256);
    }

    #[test]
    fn only_system_icon_keys_take_a_size() {
        let key = |kind| MediaKey {
            path: PathBuf::from(r"C:\a.exe"),
            modified: None,
            size: 1,
            kind,
            px: 0,
        };
        assert_eq!(key(MediaKind::SystemIcon).with_icon_px(20).px, 20);
        assert_eq!(key(MediaKind::Thumbnail).with_icon_px(20).px, 0);
        assert_ne!(
            key(MediaKind::SystemIcon).with_icon_px(16),
            key(MediaKind::SystemIcon).with_icon_px(20),
            "each size is its own picture"
        );
    }
}

#[cfg(test)]
mod app_badge_tests {
    use super::{MediaKey, MediaKind};
    use arke_core::{Entry, EntryKind};
    use std::path::PathBuf;

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 10, None, 0)
    }

    /// The default app's badge is one per type and size, for Arke's own type icons only (#280).
    #[test]
    fn only_arke_type_icons_get_the_apps_badge() {
        let badge = |name: &str| MediaKey::app_badge(&file(name), 20);
        let txt = badge("notes.txt").expect("a text file's app");
        assert_eq!(txt.kind, MediaKind::AppBadge);
        assert_eq!(txt.path, PathBuf::from("*.txt"));
        assert_eq!(txt.px, 20);
        assert_eq!(badge("other.TXT"), Some(txt), "one per type");
        assert!(badge("photo.jpg").is_some());
        assert!(
            badge("plan.dwg").is_none(),
            "Windows' icon shows the app already"
        );
        assert!(badge("setup.exe").is_none(), "a program opens itself");
        assert!(badge("Steam.lnk").is_none(), "its own icon");
        assert!(badge("README").is_none());
        let folder = Entry::new("notes.txt", EntryKind::Dir, 0, None, 0x10);
        assert!(MediaKey::app_badge(&folder, 20).is_none());
    }
}

#[cfg(test)]
mod folder_picture_tests {
    use super::{MediaKey, MediaKind, remember_no_preview};
    use arke_core::{Entry, EntryKind};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    fn folder(kind: EntryKind, attributes: u32, secs: u64) -> Entry {
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        Entry::new("Trip", kind, 0, Some(modified), attributes)
    }

    #[test]
    fn only_plain_local_folders_get_their_pictures() {
        let dir = Path::new(r"C:\album");
        let key = |entry: &Entry| MediaKey::folder_pictures(dir, entry, 192);
        let plain = key(&folder(EntryKind::Dir, 0x10, 1)).expect("a plain folder");
        assert_eq!(plain.kind, MediaKind::FolderPictures);
        assert_eq!(
            plain.path,
            [r"C:\album", "Trip"].iter().collect::<PathBuf>()
        );
        assert_eq!(plain.px, 192);
        // A custom icon of its own (read-only or system: Windows reads its desktop.ini).
        assert!(key(&folder(EntryKind::Dir, 0x11, 1)).is_none());
        assert!(key(&folder(EntryKind::Dir, 0x14, 1)).is_none());
        // Online-only cloud folder: listing it downloads.
        assert!(key(&folder(EntryKind::Dir, 0x40_0010, 1)).is_none());
        // A link may lead to a network share.
        assert!(key(&folder(EntryKind::Link { is_dir: true }, 0x400, 1)).is_none());
        assert!(key(&folder(EntryKind::File, 0, 1)).is_none());
    }

    #[test]
    fn a_changed_folder_is_asked_again_and_an_empty_one_is_remembered_until_then() {
        let dir = Path::new(r"C:\album-key");
        let at = |secs, px| MediaKey::folder_pictures(dir, &folder(EntryKind::Dir, 0x10, secs), px);
        let before = at(1, 96).expect("a key");
        assert_ne!(
            before,
            at(2, 96).expect("a key"),
            "a new modified time is another picture"
        );
        assert_ne!(before, at(1, 192).expect("a key"), "and so is another size");

        remember_no_preview(&before);
        assert!(at(1, 96).is_none(), "found to hold none: not read again");
        assert!(at(2, 96).is_some(), "until it changes");
    }
}

#[cfg(all(test, windows))]
mod network_location_tests {
    use super::drive_root;
    use arke_core::path::is_unc;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    /// [`super::is_network_location`] with the volume a Windows path is on.
    fn is_network_location(dir: &Path, probed: &HashMap<PathBuf, bool>) -> bool {
        super::is_network_location(drive_root(dir).as_deref(), dir, probed)
    }

    #[test]
    fn every_spelling_of_a_drive_shares_one_root() {
        let root = Some(PathBuf::from(r"Z:\"));
        assert_eq!(drive_root(Path::new(r"Z:\photos\a.jpg")), root);
        assert_eq!(drive_root(Path::new(r"z:\photos")), root);
        assert_eq!(drive_root(Path::new(r"\\?\Z:\photos")), root);
        assert_eq!(drive_root(Path::new(r"\\server\share\a.jpg")), None);
        assert_eq!(drive_root(Path::new(r"\\?\UNC\server\share")), None);
        assert_eq!(drive_root(Path::new(r"relative\a.jpg")), None);
    }

    #[test]
    fn unc_paths_are_network_locations_in_both_spellings() {
        assert!(is_unc(Path::new(r"\\server\share\a.jpg")));
        assert!(is_unc(Path::new(r"\\192.168.2.4\photos")));
        assert!(is_unc(Path::new(r"\\?\UNC\server\share\a.jpg")));
        assert!(!is_unc(Path::new(r"Z:\a.jpg")));
        assert!(!is_unc(Path::new(r"\\?\Z:\a.jpg")));
        assert!(!is_unc(Path::new(r"relative\a.jpg")));
    }

    #[test]
    fn a_mapped_drive_is_a_network_location_once_probed() {
        let mut probed: HashMap<PathBuf, bool> = HashMap::new();
        let mapped = Path::new(r"Z:\photos\a.jpg");
        // Not probed yet: not known to be one (the probe's answer redraws the view).
        assert!(!is_network_location(mapped, &probed));
        probed.insert(PathBuf::from(r"Z:\"), false);
        assert!(is_network_location(mapped, &probed));
        assert!(is_network_location(Path::new(r"z:\other"), &probed));
        assert!(is_network_location(Path::new(r"\\?\Z:\other"), &probed));
        // A local disk is not, and a UNC path needs no probe.
        probed.insert(PathBuf::from(r"C:\"), true);
        assert!(!is_network_location(Path::new(r"C:\pics"), &probed));
        assert!(is_network_location(
            Path::new(r"\\nas\photos"),
            &HashMap::new()
        ));
        assert!(is_network_location(
            Path::new(r"\\?\UNC\nas\photos"),
            &HashMap::new()
        ));
    }
}

#[cfg(test)]
mod svg_thumbnail_tests {
    use super::render_svg_thumbnail;
    use gpui::SvgRenderer;
    use std::sync::Arc;

    fn render(svg: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        render_svg_thumbnail(&SvgRenderer::new(Arc::new(())), svg.as_bytes(), px)
    }

    #[test]
    fn a_wide_svg_is_drawn_to_the_width() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"><rect width="24" height="12" fill="#ff0000"/></svg>"##;
        let t = render(svg, 96).expect("a thumbnail");
        assert_eq!((t.width, t.height), (96, 48));
        assert_eq!(t.rgba.len(), 96 * 48 * 4);
        // Straight RGBA: opaque red in the middle.
        let middle = (24 * 96 + 48) * 4;
        assert_eq!(t.rgba[middle..middle + 4], [255, 0, 0, 255]);
    }

    #[test]
    fn a_tall_svg_fits_the_height() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="40"><rect width="10" height="40"/></svg>"#;
        let t = render(svg, 192).expect("a thumbnail");
        assert_eq!((t.width, t.height), (48, 192));
    }

    #[test]
    fn something_that_is_not_an_svg_gives_none() {
        assert!(render("not an svg", 96).is_none());
    }
}

#[cfg(test)]
mod preview_tests {
    use super::{MediaKey, MediaKind, with_previews};
    use arke_core::{Entry, EntryKind};
    use std::path::Path;

    /// The thumbnail key of the file `name` of `size` bytes, at `px`.
    fn key(name: &str, size: u64, px: u32) -> MediaKey {
        let entry = Entry::new(name, EntryKind::File, size, None, 0);
        MediaKey::sized(Path::new(r"C:\hdd"), &entry, Some(px)).expect("a key")
    }

    /// A phone photo's size.
    const PHOTO: u64 = 7_000_000;

    /// Only a big JPEG's thumbnail bigger than its EXIF preview has the preview stand in; at the
    /// sizes the preview covers it is the thumbnail itself, from one short read.
    #[test]
    fn only_big_jpegs_wanted_bigger_than_their_preview_have_one() {
        let photo = key("IMG_0001.JPG", PHOTO, 384);
        assert_eq!(photo.kind, MediaKind::Thumbnail);
        let preview = photo.preview().expect("a preview");
        assert_eq!(preview.kind, MediaKind::Preview);
        assert_eq!((&preview.path, preview.px), (&photo.path, 384));
        assert_ne!(preview, photo, "a picture of its own");
        assert_eq!(preview.photo(), photo);
        assert_eq!(preview.preview(), None);
        for px in [192, 256, 384, 512] {
            assert!(key("a.jpg", PHOTO, px).preview().is_some(), "{px}");
        }
        for px in [96, 128] {
            assert_eq!(key("a.jpg", PHOTO, px).preview(), None, "{px}: covered");
        }
        for name in ["b.jpeg", "c.JFIF"] {
            assert!(key(name, PHOTO, 384).preview().is_some(), "{name}");
        }
        assert_eq!(key("d.png", PHOTO, 384).preview(), None, "no EXIF preview");
        assert_eq!(
            key("e.jpg", 100_000, 384).preview(),
            None,
            "read whole at once anyway"
        );
        // Too big to decode here: Windows makes its thumbnail.
        let huge = key("f.jpg", 100 * 1024 * 1024, 384);
        assert_eq!(huge.kind, MediaKind::Video);
        assert_eq!(huge.preview(), None);
    }

    /// Where previews are wanted (a disk that seeks), all of them come before any photo, in the
    /// photos' order; elsewhere the queue is the thumbnails alone, as it was.
    #[test]
    fn previews_come_before_every_photo_only_where_wanted() {
        let a = key("a.jpg", PHOTO, 384);
        let png = key("b.png", PHOTO, 384);
        let c = key("c.jpg", PHOTO, 384);
        let wanted = vec![a.clone(), png.clone(), c.clone()];
        let mut asked = Vec::new();
        let ssd = with_previews(wanted.clone(), |preview| {
            asked.push(preview.clone());
            false
        });
        assert_eq!(ssd, wanted, "a solid-state disk: unchanged");
        assert_eq!(asked, [a.preview().unwrap(), c.preview().unwrap()]);
        let hdd = with_previews(wanted.clone(), |_| true);
        assert_eq!(
            hdd,
            [
                a.preview().unwrap(),
                c.preview().unwrap(),
                a.clone(),
                png.clone(),
                c.clone()
            ]
        );
        // One that has something to show already gets no preview.
        let some = with_previews(wanted, |preview| preview.path != c.path);
        assert_eq!(some, [a.preview().unwrap(), a, png, c]);
    }
}

#[cfg(all(test, not(windows)))]
mod mount_root_tests {
    use super::mount_root;
    use std::path::{Path, PathBuf};

    /// A folder is on the deepest mount point containing it, whole names only.
    #[test]
    fn a_folder_is_on_the_longest_mount_point_holding_it() {
        let points: Vec<PathBuf> = ["/", "/mnt/hdd", "/mnt/hdd/inner", "/proc"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let root = |path: &str| mount_root(&points, Path::new(path));
        assert_eq!(root("/mnt/hdd/a"), Some(PathBuf::from("/mnt/hdd")));
        assert_eq!(root("/mnt/hdd"), Some(PathBuf::from("/mnt/hdd")));
        assert_eq!(root("/mnt/hdd/"), Some(PathBuf::from("/mnt/hdd")));
        assert_eq!(root("/mnt/hddx"), Some(PathBuf::from("/")));
        assert_eq!(
            root("/mnt/hdd/inner/b"),
            Some(PathBuf::from("/mnt/hdd/inner"))
        );
        assert_eq!(root("/home/me"), Some(PathBuf::from("/")));
        // Not a local path: none, so nothing is thumbnailed there.
        assert_eq!(root(r"C:\photos"), None);
        assert_eq!(root("sftp://host/dir"), None);
        assert_eq!(mount_root(&[], Path::new("/home")), None);
    }
}

/// Which loader a picture type goes to: Arke's own decoders where it has them, Windows' thumbnail
/// providers (in the thumbnail host) for what it can't decode (#1392, #1339).
#[cfg(test)]
mod shell_fallback_tests {
    use super::{MediaKey, MediaKind};
    use arke_core::{Entry, EntryKind};
    use std::path::Path;

    const ONLINE_ONLY: u32 = 0x40_0000;

    fn route(name: &str, size: u64, attributes: u32, thumbnails: bool) -> Option<MediaKind> {
        let entry = Entry::new(name, EntryKind::File, size, None, attributes);
        MediaKey::for_entry(Path::new(r"C:\pics"), &entry, thumbnails).map(|key| key.kind)
    }

    #[test]
    fn pictures_arke_cant_decode_ask_windows() {
        for name in ["a.heic", "b.HEIF", "c.avif"] {
            assert_eq!(route(name, 1000, 0, true), Some(MediaKind::Video), "{name}");
            assert_eq!(route(name, 1000, 0, false), None, "{name}: no thumbnails");
        }
    }

    /// Online-only files are never handed to the providers that read them (that downloads
    /// them): only asked for their cloud thumbnail, which reads nothing (#1317).
    #[test]
    fn online_only_files_ask_only_for_a_cloud_thumbnail() {
        for attributes in [ONLINE_ONLY, 0x1000] {
            assert_eq!(
                route("a.heic", 1000, attributes, true),
                Some(MediaKind::Cloud)
            );
            assert_eq!(route("a.heic", 1000, attributes, false), None);
        }
    }

    #[test]
    fn what_arke_decodes_keeps_its_own_path() {
        for name in ["a.png", "b.jpg", "c.webp", "d.svg"] {
            assert_eq!(
                route(name, 1000, 0, true),
                Some(MediaKind::Thumbnail),
                "{name}"
            );
        }
    }

    #[test]
    fn an_icon_file_shows_its_picture_only_where_there_are_thumbnails() {
        assert_eq!(route("a.ico", 1000, 0, true), Some(MediaKind::Thumbnail));
        assert_eq!(route("a.ico", 1000, 0, false), Some(MediaKind::SystemIcon));
    }

    #[test]
    fn an_archive_waits_for_a_registered_provider() {
        // No lookup has answered yet in a test, so no provider is known.
        assert_eq!(route("comic.zip", 1000, 0, true), None);
    }
}
