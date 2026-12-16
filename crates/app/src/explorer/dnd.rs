//! File drag and drop.
//!
//! Drag sources are list rows and grid cells; dragging an unselected item drags only that item.
//! Shelf items drag out too. Files dragged in from Explorer or the desktop arrive as
//! `ExternalPaths`.
//!
//! What a drop does is the drop policy's (`drop_policy.rs`) to say, for every place alike. Every
//! place that takes file drags does so through [`TakesDrops::drop_target`]: it describes itself
//! ([`DropPlace`]), and this module asks [`policy::decide`] on each move and at the drop, and
//! does what the answer says: whether the place takes the drag, its highlight, the drag card's
//! line, the cursor shown for a drag from another program, the spring-loaded countdown, and the
//! drop itself ([`apply`]). The transfer itself runs through IFileOperation on a background
//! thread. For files dragged in from another program, the keys come from the drag (that program
//! has the keyboard meanwhile), and what the program allows is kept to (#609).
//!
//! Dragging with the right button works like Explorer's: the drop asks whether to move, copy or
//! create shortcuts. GPUI only starts drags for the left button, so once the right button has moved
//! far enough the press is replayed to GPUI as a left press and move (see
//! [`Explorer::right_press_moved`]); from there it is the same drag, with the same targets, card and
//! spring-loaded folders. The real right-button release drops it (GPUI's drop handlers don't look at
//! which button was released), and [`RightDrag`] tells the drop to ask. A right drag from another
//! program asks the same way: Windows reports its button with the drag (#667). One that leaves the
//! window goes on in Windows' drag loop with the right button held, so the program it is let go on
//! asks with its own menu, as File Explorer does.
//!
//! The image shown when dragging into other apps is built in the background as soon as the drag
//! starts. If it isn't ready when the cursor leaves the window, the drag proceeds without it.

use crate::assets::Icon;
use std::any::{Any, TypeId};
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::filetype::{FileKind, MAX_THUMBNAIL_SOURCE, can_thumbnail, wants_system_icon};
use arke_core::thumbs::{THUMBNAIL_SIZE, Thumbnail, decode_thumbnail};
use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, DragMoveEvent, Entity, ExternalPaths,
    InteractiveElement, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, PlatformInput, Point, Render, RenderImage, SharedString,
    StyleRefinement, Styled, WeakEntity, Window, canvas, div,
};
use rust_i18n::t;

use super::drop_policy::{
    self as policy, Allowed, Button, Choice, Dest, DestKind, DragDefault, DropDecision, DropInput,
    Folders, Highlight, Insert, Keys, Label, Offers, Op, Payload, Source, SpringAction, Target,
    Transfer, Zone,
};
use super::{Explorer, spawn_thread, typed_icon};

mod hold;
mod writable;
use crate::media::MediaKey;
use crate::recycle_bin::RecycleBin;
use crate::shell::{DragImage, DragImageRequest, RecycledItem};
use crate::theme::{self, UiFont as _};
pub(crate) use hold::{hold_temp_drop, in_temp_folder, new_drop_folder, settle};
pub(crate) use writable::Writable;

/// Longest edge when decoding the drag image ourselves.
const DRAG_THUMBNAIL: u32 = 96;

/// Files being dragged. What a list drag carries is read from its list when the drag starts
/// ([`ListDragStart`]): a spring-loaded folder can open another folder in that same list on the
/// way (#596).
#[derive(Clone)]
pub(crate) struct DraggedFiles {
    pub(crate) source: WeakEntity<Explorer>,
    /// Index of the item the drag started on.
    pub(crate) ix: usize,
    /// Dragged from the shelf: these paths, with `source` (the active tab) running the drop.
    pub(crate) shelf: Option<ShelfDrag>,
    /// Dragged from the column view's parent column (#525): `ix` is its row there, and the drag
    /// carries that one item.
    pub(crate) parent_column: bool,
    /// Dragged out of the Recycle Bin page (#739): `ix` is its row there. `source` (the tab the
    /// page is in) runs nothing for it; the page restores the items where they are let go.
    pub(crate) recycled: Option<RecycledDrag>,
}

/// A drag of Recycle Bin items: the page and the row it started on. What it carries is read from
/// the page when the drag starts ([`RecycledDragStart`]).
#[derive(Clone)]
pub(crate) struct RecycledDrag {
    pub(crate) page: WeakEntity<RecycleBin>,
    pub(crate) ix: usize,
}

/// The items of a Recycle Bin drag and the page they are in.
#[derive(Clone)]
pub(crate) struct RecycledItems {
    pub(crate) page: WeakEntity<RecycleBin>,
    pub(crate) items: Arc<Vec<RecycledItem>>,
}

/// What the Recycle Bin drag in progress carries, read from the page as it started: the selection
/// if the row dragged is in it, else that row alone. Ends with the drag ([`end_list_drag`]).
pub(crate) struct RecycledDragStart {
    page: gpui::EntityId,
    ix: usize,
    items: Arc<Vec<RecycledItem>>,
}

impl gpui::Global for RecycledDragStart {}

/// Shelf items being dragged.
#[derive(Clone)]
pub(crate) struct ShelfDrag {
    pub(crate) paths: Arc<Vec<PathBuf>>,
    /// Icon for the drag card
    pub(crate) kind: FileKind,
}

impl DraggedFiles {
    /// A drag from the list of `source`, starting on item `ix`.
    pub(crate) const fn from_list(source: WeakEntity<Explorer>, ix: usize) -> Self {
        Self {
            source,
            ix,
            shelf: None,
            parent_column: false,
            recycled: None,
        }
    }

    /// A drag from row `ix` of the column view's parent column in `source` (#525).
    pub(crate) const fn from_parent_column(source: WeakEntity<Explorer>, ix: usize) -> Self {
        Self {
            source,
            ix,
            shelf: None,
            parent_column: true,
            recycled: None,
        }
    }

    /// The shelf's `items` dragged, with `source` (the active tab) running the drop.
    pub(crate) const fn from_shelf(source: WeakEntity<Explorer>, items: ShelfDrag) -> Self {
        Self {
            source,
            ix: 0,
            shelf: Some(items),
            parent_column: false,
            recycled: None,
        }
    }

    /// Items dragged out of the Recycle Bin page, which is in the tab `source`.
    pub(crate) const fn from_recycled(source: WeakEntity<Explorer>, drag: RecycledDrag) -> Self {
        Self {
            source,
            ix: drag.ix,
            shelf: None,
            parent_column: false,
            recycled: Some(drag),
        }
    }

    /// The Recycle Bin items this drag carries (what the page said when it started), if it is
    /// one.
    pub(crate) fn recycled_items(&self, cx: &App) -> Option<RecycledItems> {
        let drag = self.recycled.as_ref()?;
        let items = match cx
            .try_global::<RecycledDragStart>()
            .filter(|s| s.page == drag.page.entity_id() && s.ix == drag.ix)
        {
            Some(start) => Arc::clone(&start.items),
            None => Arc::new(drag.page.upgrade()?.read(cx).drag_items(drag.ix)),
        };
        Some(RecycledItems {
            page: drag.page.clone(),
            items,
        })
    }

    /// The dragged paths.
    pub(crate) fn paths(&self, cx: &App) -> Vec<PathBuf> {
        if self.recycled.is_some() {
            // Where the items are in the bin: not where they will go.
            return self.recycled_items(cx).map_or_default(|r| {
                r.items
                    .iter()
                    .map(|item| PathBuf::from(&item.now))
                    .collect()
            });
        }
        if let Some(shelf) = &self.shelf {
            return shelf.paths.as_ref().clone();
        }
        if let Some(start) = self.start(cx) {
            return start.paths.as_ref().clone();
        }
        self.source
            .upgrade()
            .map_or_default(|e| e.read(cx).dragged(self.ix, self.parent_column).paths)
    }

    /// The dragged paths if they are all folders (they can go on the sidebar), else `None`.
    pub(crate) fn folders(&self, cx: &App) -> Option<Vec<PathBuf>> {
        if self.shelf.is_some() || self.recycled.is_some() {
            return None;
        }
        if let Some(start) = self.start(cx) {
            return start.folders.clone();
        }
        let list = self.source.upgrade()?;
        list.read(cx).dragged(self.ix, self.parent_column).folders
    }

    /// The dragged paths, each with whether it is a folder (for the shelf).
    pub(crate) fn items(&self, cx: &App) -> Vec<(PathBuf, bool)> {
        if self.recycled.is_some() {
            return self.recycled_items(cx).map_or_default(|r| {
                r.items
                    .iter()
                    .map(|item| (PathBuf::from(&item.now), item.is_dir))
                    .collect()
            });
        }
        if let Some(start) = self.start(cx) {
            return start.items.clone();
        }
        self.source
            .upgrade()
            .map_or_default(|e| e.read(cx).dragged(self.ix, self.parent_column).items)
    }

    /// What this list drag carried when it started, if it is the drag in progress.
    fn start<'a>(&self, cx: &'a App) -> Option<&'a ListDragStart> {
        if self.shelf.is_some() || self.recycled.is_some() {
            return None;
        }
        cx.try_global::<ListDragStart>().filter(|start| {
            start.source == self.source.entity_id()
                && start.ix == self.ix
                && start.parent_column == self.parent_column
        })
    }
}

/// What a drag from a list carries, read from the list.
#[derive(Default)]
pub(crate) struct Dragged {
    pub(crate) paths: Vec<PathBuf>,
    /// The paths if they are all folders.
    pub(crate) folders: Option<Vec<PathBuf>>,
    /// The paths with whether each is a folder.
    pub(crate) items: Vec<(PathBuf, bool)>,
}

/// Files in the current drag, kept so they can be handed to Windows if the cursor leaves the
/// window.
pub(crate) struct PendingDragOut {
    pub(crate) paths: Vec<PathBuf>,
    /// Remote items, handed over as virtual files (#529), listed already.
    pub(crate) remote: Option<Arc<crate::remote_shell::RemoteItems>>,
    /// Image that follows the cursor, once the background job finishes.
    pub(crate) image: Option<DragImage>,
    /// Dragged from the shelf, which only holds its items: they go out as copies or shortcuts,
    /// and as a move only with Shift ([`Op::HandOut`]).
    pub(crate) shelf: bool,
    /// Recycle Bin items, handed over as the shell's own items (`paths` is empty then).
    pub(crate) recycled: Option<RecycledOut>,
    /// Drag generation; a finished image is only applied to the drag it was made for.
    id: u64,
}

/// Recycle Bin items being dragged, for the hand-off to Windows (#739).
#[derive(Clone)]
pub(crate) struct RecycledOut {
    /// The page, which lists the bin again once the items have gone.
    pub(crate) page: WeakEntity<RecycleBin>,
    /// Tests: the items carried.
    #[cfg(test)]
    pub(crate) items: Arc<Vec<RecycledItem>>,
    /// The shell's IDs of the items, read in the background once the drag has started
    /// ([`DragPreview::start`]); the drag can leave the window once they are there.
    pub(crate) ids: Option<Arc<crate::shell::RecycleIds>>,
}

impl PendingDragOut {
    /// What the program the drag ends in may do with the files: the drop policy's answer for a
    /// drag leaving the window with `modifiers` held.
    pub(crate) fn offers(&self, modifiers: Modifiers) -> Option<Allowed> {
        let source = if self.recycled.is_some() {
            Source::Recycled
        } else if self.shelf {
            Source::Shelf
        } else {
            Source::Files
        };
        let decision = policy::decide(&DropInput {
            source,
            payload: Payload {
                folders: Folders::NotAll,
                in_temp: false,
                volume: None,
            },
            allowed: Allowed::ALL,
            target: Target::Outside,
            zone: Zone::Middle,
            dest: None,
            keys: Keys::from(modifiers),
            button: Button::Left,
            drag_default: DragDefault::Explorer,
        });
        match decision.op {
            Op::HandOut { offers } => Some(offers),
            _ => None,
        }
    }
}

impl gpui::Global for PendingDragOut {}

/// What the list drag in progress carries, read from the list as it started (#596). Hovering the
/// path bar, Back or a sidebar folder opens another folder in that same list on the way, so
/// reading it again at the drop would take whatever is at the item's place in the new folder.
/// Ends with the drag ([`end_list_drag`]).
pub(crate) struct ListDragStart {
    /// The list the drag started in.
    source: gpui::EntityId,
    /// The item it started on.
    ix: usize,
    /// It started in the column view's parent column ([`DraggedFiles::parent_column`]).
    parent_column: bool,
    paths: Arc<Vec<PathBuf>>,
    /// The volume they are all on, if one ([`common_volume`]).
    volume: Option<String>,
    /// The paths if they are all folders.
    folders: Option<Vec<PathBuf>>,
    /// The paths with whether each is a folder.
    items: Vec<(PathBuf, bool)>,
}

impl gpui::Global for ListDragStart {}

impl ListDragStart {
    /// Reads what a drag from `dragged`'s list carries, as it starts.
    fn record(dragged: &DraggedFiles, cx: &mut App) {
        let Some(list) = dragged.source.upgrade() else {
            return;
        };
        let Dragged {
            paths,
            folders,
            items,
        } = list.read(cx).dragged(dragged.ix, dragged.parent_column);
        let start = Self {
            source: dragged.source.entity_id(),
            ix: dragged.ix,
            parent_column: dragged.parent_column,
            volume: common_volume(&paths),
            paths: Arc::new(paths),
            folders,
            items,
        };
        cx.set_global(start);
    }
}

/// The drag is over (dropped or not): what it carried is forgotten.
pub(crate) fn end_list_drag(cx: &mut App) {
    if cx.has_global::<ListDragStart>() {
        cx.remove_global::<ListDragStart>();
    }
    if cx.has_global::<RecycledDragStart>() {
        cx.remove_global::<RecycledDragStart>();
    }
}

/// Whether a list drag that is over still has what it carried recorded.
pub(crate) fn list_drag_ended(cx: &App) -> bool {
    !cx.has_active_drag()
        && (cx.has_global::<ListDragStart>() || cx.has_global::<RecycledDragStart>())
}

/// The drag has left the window and Windows OLE drag is running, so the in-app drag card is hidden.
pub(crate) struct DraggingOutside;

// Not observed: set and removed with a `window.refresh()` (`Workspace`'s hand-off to Windows),
// which redraws the drag card that reads it.
impl gpui::Global for DraggingOutside {}

static DRAG_ID: AtomicU64 = AtomicU64::new(0);

/// The current drag was started with the right button: dropping asks what to do.
pub(crate) struct RightDrag;

// Not observed: read by the drag card and the drop, while a drag is active, and GPUI refreshes
// the window on every mouse move then.
impl gpui::Global for RightDrag {}

/// Right button pressed on an item at `at`, not yet moved far enough to count as a drag.
/// Released in place, it opens the context menu (on release, like Explorer, so it can still
/// turn into a drag).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RightPress {
    pub(crate) at: Point<Pixels>,
}

/// Inputs for the drag image, gathered on the UI thread without touching disk.
struct DragImageJob {
    request: DragImageRequest,
    /// Thumbnail or icon the list already loaded.
    ready: Option<Thumbnail>,
    /// No cached image, but the file is a decodable image on a local disk.
    decode: bool,
}

/// Converts a loaded image back to pixels (BGRA to RGBA).
fn thumbnail_of(image: &RenderImage) -> Option<Thumbnail> {
    let size = image.size(0);
    let mut rgba = image.as_bytes(0)?.to_vec();
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Thumbnail {
        width: u32::try_from(size.width.0).ok()?,
        height: u32::try_from(size.height.0).ok()?,
        rgba,
    })
}

/// Small card that follows the cursor during a drag.
pub(crate) struct DragPreview {
    label: SharedString,
    count: usize,
    kind: FileKind,
    /// The first item's extension, in lowercase, for its icon.
    ext: String,
    /// Offset of the press from the row's top-left. GPUI draws the drag view at cursor minus this
    /// offset, so without compensating, grabbing a wide row in the middle puts the card far away.
    grab: gpui::Point<gpui::Pixels>,
}

impl DragPreview {
    /// Builds the drag card and records the dragged paths for a possible OLE drag-out.
    pub(crate) fn start(
        dragged: &DraggedFiles,
        grab: gpui::Point<gpui::Pixels>,
        cx: &mut App,
    ) -> Self {
        if dragged.recycled.is_some() {
            return Self::start_recycled(dragged, grab, cx);
        }
        if dragged.shelf.is_none() {
            ListDragStart::record(dragged, cx);
        } else {
            end_list_drag(cx);
        }
        let preview = Self {
            grab,
            ..Self::new(dragged, cx)
        };
        let paths = dragged.paths(cx);
        // An Esc from before this drag doesn't count (`render_drag_out`).
        if let Some(source) = dragged.source.upgrade() {
            source.read(cx).services.shell.escape_pressed();
        }
        let id = DRAG_ID.fetch_add(1, Ordering::Relaxed) + 1;
        let count = paths.len();
        let first = paths.first().cloned();
        let shelf = dragged.shelf.is_some();
        if paths.iter().any(|p| arke_core::remote::is_remote(p)) {
            if let Some(source) = dragged.source.upgrade() {
                Self::stage_remote(paths, id, shelf, &source.read(cx).services.clone(), cx);
            }
        } else {
            cx.set_global(PendingDragOut {
                paths,
                remote: None,
                image: None,
                shelf,
                recycled: None,
                id,
            });
        }
        if dragged.shelf.is_some() || dragged.parent_column {
            // Shelf items and a parent column's row: Windows' own icon for the first one, nothing
            // read from disk here.
            if let (Some(path), Some(source)) = (first, dragged.source.upgrade()) {
                let is_dir = preview.kind == FileKind::Folder;
                let job = shelf_image_job(path, is_dir, count);
                Self::prepare_image(job, id, &source.read(cx).services.clone(), cx);
            }
        } else if let Some(source) = dragged.source.upgrade() {
            let job = source.update(cx, |e, cx| e.drag_image_job(dragged.ix, count, cx));
            if let Some(job) = job {
                Self::prepare_image(job, id, &source.read(cx).services.clone(), cx);
            }
        }
        preview
    }

    /// The card of a drag out of the Recycle Bin page (#739), and what the drag needs: the items
    /// (read from the page now), the way out of the window (the shell's IDs, read in the
    /// background) and Windows' icon for the first one.
    fn start_recycled(
        dragged: &DraggedFiles,
        grab: gpui::Point<gpui::Pixels>,
        cx: &mut App,
    ) -> Self {
        end_list_drag(cx);
        let Some(drag) = dragged.recycled.as_ref() else {
            return Self::new(dragged, cx);
        };
        let items: Arc<Vec<RecycledItem>> = drag
            .page
            .upgrade()
            .map_or_default(|page| Arc::new(page.read(cx).drag_items(drag.ix)));
        cx.set_global(RecycledDragStart {
            page: drag.page.entity_id(),
            ix: drag.ix,
            items: Arc::clone(&items),
        });
        let preview = Self {
            grab,
            ..Self::new(dragged, cx)
        };
        let id = DRAG_ID.fetch_add(1, Ordering::Relaxed) + 1;
        cx.set_global(PendingDragOut {
            paths: Vec::new(),
            remote: None,
            image: None,
            shelf: false,
            recycled: Some(RecycledOut {
                page: drag.page.clone(),
                #[cfg(test)]
                items: Arc::clone(&items),
                ids: None,
            }),
            id,
        });
        if let (Some(first), Some(source)) = (items.first(), dragged.source.upgrade()) {
            let services = source.read(cx).services.clone();
            // The icon of the `$R` item, which has the original name's extension.
            let job = shelf_image_job(PathBuf::from(&first.now), first.is_dir, items.len());
            Self::prepare_image(job, id, &services, cx);
            Self::stage_recycled(items, id, &services, cx);
        }
        preview
    }

    /// Reads the shell's IDs of the dragged Recycle Bin items in the background, which dragging
    /// them out of the window needs; the drag leaves the window once they are there (the data
    /// object, on the UI thread, never waits on the bin's listing).
    fn stage_recycled(
        items: Arc<Vec<RecycledItem>>,
        id: u64,
        services: &super::Services,
        cx: &mut App,
    ) {
        let (tx, rx) = flume::bounded(1);
        let shell = Arc::clone(&services.shell);
        spawn_thread("drag-recycled-ids", move || {
            let _ = tx.send(shell.recycle_drag_ids(&items));
        });
        cx.spawn(async move |cx| {
            let Ok(read) = rx.recv_async().await else {
                return;
            };
            cx.update(|cx| match read {
                Ok(ids) if cx.has_active_drag() && DRAG_ID.load(Ordering::Relaxed) == id => {
                    if cx
                        .try_global::<PendingDragOut>()
                        .is_some_and(|p| p.id == id)
                        && let Some(recycled) = cx.global_mut::<PendingDragOut>().recycled.as_mut()
                    {
                        recycled.ids = Some(Arc::new(ids));
                    }
                }
                Ok(_) => {}
                Err(err) => log::info!("recycle bin items not read for drag out: {err}"),
            });
        })
        .detach();
    }

    /// Other programs get remote items as virtual files, read from the server as they take
    /// them (#529). Their names and sizes are listed first, in the background, and the drag can
    /// leave the window once they are (the drag's data object, on the UI thread, never waits on
    /// the server). Nothing is downloaded. Drops inside Arke don't wait for this; they transfer
    /// from the server directly.
    fn stage_remote(
        paths: Vec<PathBuf>,
        id: u64,
        shelf: bool,
        services: &super::Services,
        cx: &mut App,
    ) {
        if !paths.iter().all(|p| arke_core::remote::is_remote(p)) {
            // Local and remote items in one drag: only Arke takes them.
            return;
        }
        let (tx, rx) = flume::bounded(1);
        let items = crate::remote_shell::RemoteItems::new(
            Arc::clone(&services.remotes),
            paths.clone(),
            false,
        );
        let listed = Arc::clone(&items);
        spawn_thread("drag-list", move || {
            let _ = tx.send(listed.listing().map(|_| ()));
        });
        cx.spawn(async move |cx| {
            let listed = rx.recv_async().await;
            cx.update(|cx| match listed {
                Ok(Ok(())) if cx.has_active_drag() && DRAG_ID.load(Ordering::Relaxed) == id => {
                    cx.set_global(PendingDragOut {
                        paths,
                        remote: Some(items),
                        image: None,
                        shelf,
                        recycled: None,
                        id,
                    });
                }
                Ok(Err(err)) => log::info!("remote items not listed for drag out: {err}"),
                _ => {}
            });
        })
        .detach();
    }

    /// Builds the drag image in the background and stores it if the same drag is still active.
    fn prepare_image(job: DragImageJob, id: u64, services: &super::Services, cx: &mut App) {
        let (tx, rx) = flume::bounded::<Option<DragImage>>(1);
        let fs = Arc::clone(&services.fs);
        let shell = Arc::clone(&services.shell);
        spawn_thread("drag-image", move || {
            let base = job.ready.or_else(|| {
                job.decode
                    .then(|| fs.read(&job.request.path, MAX_THUMBNAIL_SOURCE).ok())
                    .flatten()
                    .and_then(|bytes| decode_thumbnail(&bytes, DRAG_THUMBNAIL).ok())
            });
            let _ = tx.send(shell.drag_image(base, &job.request));
        });
        cx.spawn(async move |cx| {
            let Ok(Some(image)) = rx.recv_async().await else {
                return;
            };
            cx.update(|cx| {
                if cx
                    .try_global::<PendingDragOut>()
                    .is_some_and(|p| p.id == id)
                {
                    cx.global_mut::<PendingDragOut>().image = Some(image);
                }
            });
        })
        .detach();
    }

    pub(crate) fn new(dragged: &DraggedFiles, cx: &App) -> Self {
        let recycled = dragged.recycled_items(cx);
        let (paths, kind) = match (&recycled, &dragged.shelf) {
            // The card names the items as they were called, not where they sit in the bin.
            (Some(recycled), _) => (
                recycled
                    .items
                    .iter()
                    .map(|item| PathBuf::from(&item.name))
                    .collect(),
                match recycled.items.as_slice() {
                    [one] => crate::recycle_bin::kind_of(one),
                    _ => FileKind::Other,
                },
            ),
            (None, Some(shelf)) => (shelf.paths.as_ref().clone(), shelf.kind),
            (None, None) => dragged.source.upgrade().map_or_else(
                || (Vec::new(), FileKind::Other),
                |e| {
                    let e = e.read(cx);
                    if dragged.parent_column {
                        let kind = e.parent_column_kind(dragged.ix);
                        (e.dragged(dragged.ix, true).paths, kind)
                    } else {
                        (e.drag_paths(dragged.ix), e.drag_kind(dragged.ix))
                    }
                },
            ),
        };
        let label = match paths.as_slice() {
            [one] => one
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned()),
            many => tn!("dnd.items", many.len()).into_owned(),
        };
        let ext = paths
            .first()
            .and_then(|path| path.extension())
            .map_or_default(|ext| ext.to_string_lossy().to_lowercase());
        Self {
            label: label.into(),
            count: paths.len(),
            kind,
            ext,
            grab: gpui::Point::default(),
        }
    }
}

/// Drag image for shelf items: the shell's icon for the first one.
fn shelf_image_job(path: PathBuf, is_dir: bool, count: usize) -> DragImageJob {
    let signal = theme::signal();
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    DragImageJob {
        request: DragImageRequest {
            path,
            is_dir,
            own_icon: false,
            count,
            badge: [channel(signal.r), channel(signal.g), channel(signal.b)],
        },
        ready: None,
        decode: false,
    }
}

impl DragPreview {
    /// The card's lines under the name: what letting go where the pointer is would do (the drop
    /// policy's answer for the place under it, naming its folder), and the keys that change that,
    /// where they do. Over no place that answered, it says to drag onto a folder.
    fn action_lines(window: &Window, cx: &App) -> (gpui::Div, Option<gpui::Div>) {
        let place = hovered_at(window.mouse_position(), cx);
        let decision = place.map(|p| p.decision);
        let dest = place.and_then(|p| p.dest.as_deref());
        let label = decision.and_then(|d| d.label).unwrap_or(Label::NoTarget);
        let strong = decision.is_some_and(|d| d.accepts);
        let icon = decision.map_or(Icon::Folder, |d| op_icon(d.op));
        let key = label.key();
        let text = if label.takes_dest() {
            let name = dest.map_or_default(|dest| {
                if label == Label::OpenWith {
                    return program_name(dest);
                }
                dest.file_name().map_or_else(
                    || dest.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                )
            });
            t!(key, dest = name).into_owned()
        } else {
            t!(key).into_owned()
        };
        let color = if strong {
            theme::text()
        } else {
            theme::text_subtle()
        };
        let line = div()
            .flex()
            .items_center()
            .gap(theme::s_6())
            .text_size(theme::fs_12())
            .text_color(color)
            .child(
                gpui::svg()
                    .path(icon.path())
                    .size(theme::icon_sm())
                    .text_color(color),
            )
            .child(text);
        let keys = decision.and_then(|d| d.keys_hint()).map(|hint| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!(hint).into_owned())
        });
        (line, keys)
    }
}

/// The drag card's icon for what a drop does.
const fn op_icon(op: Op) -> Icon {
    match op {
        Op::Transfer(transfer) | Op::Shell(transfer) => match transfer {
            Transfer::Move => Icon::Cut,
            Transfer::Copy => Icon::Copy,
            Transfer::Link => Icon::External,
        },
        Op::Ask { .. } => Icon::Menu,
        Op::Recycle | Op::DeletePermanently => Icon::Trash,
        Op::AddToShelf => Icon::Shelf,
        Op::OpenWith => Icon::OpenWith,
        Op::AddFavorite | Op::MoveFavorite => Icon::Pin,
        Op::Nothing | Op::KeepFavorite | Op::RemoveFavorite | Op::HandOut { .. } => Icon::Folder,
    }
}

/// The place under the pointer, as the smallest place that answered on the last move reported
/// it: what the drag card and the cursor speak for, and which part of it a drop there goes to.
#[derive(Clone, Default)]
pub(crate) struct DropHover {
    /// Cursor position of this report, refreshed on every mouse move.
    at: Point<Pixels>,
    place: Option<HoveredPlace>,
}

/// A place that answered a drag over it, and its answer.
#[derive(Clone)]
pub(crate) struct HoveredPlace {
    area: f32,
    /// The place's [`DropPlace::key`].
    pub(crate) key: SharedString,
    /// The place's [`DropPlace::item`].
    pub(crate) item: Option<(u32, usize)>,
    pub(crate) zone: Zone,
    /// The folder it shows.
    pub(crate) dest: Option<PathBuf>,
    pub(crate) decision: DropDecision,
}

// Not observed: rewritten on every move of a drag, and GPUI already refreshes the window on every
// mouse move while a drag is active, which redraws the card and the highlighted place. Observers
// would add work per move and show nothing new.
impl gpui::Global for DropHover {}

/// The drag is over, however it ended: forgets the place its card last named.
pub(crate) fn clear_drop_hover(cx: &mut App) {
    if cx.has_global::<DropHover>() {
        cx.remove_global::<DropHover>();
    }
}

/// The place that reported itself at `at` on the last move (within a pixel or two). `None` over
/// no place that takes drops, or once the pointer has moved on.
pub(crate) fn hovered_at(at: Point<Pixels>, cx: &App) -> Option<&HoveredPlace> {
    cx.try_global::<DropHover>()
        .filter(|h| near(h.at, at))
        .and_then(|h| h.place.as_ref())
}

fn near(a: Point<Pixels>, b: Point<Pixels>) -> bool {
    (a.x - b.x).abs() < gpui::px(2.) && (a.y - b.y).abs() < gpui::px(2.)
}

/// Whether a favorite dragged out of the sidebar and let go at `at` leaves the favorites: only
/// where no place takes it ([`Op::RemoveFavorite`]); every place that takes drops reports itself
/// for a dragged favorite too.
pub(crate) fn favorite_leaves_at(at: Point<Pixels>, cx: &App) -> bool {
    hovered_at(at, cx).is_none_or(|p| p.decision.op == Op::RemoveFavorite)
}

/// Tests: a drop target is still named for the card.
#[cfg(test)]
pub(crate) fn drop_hover_for_test(cx: &App) -> bool {
    cx.has_global::<DropHover>()
}

/// Records `place`'s answer for the move of `e`, if the pointer is in it and it is the smallest
/// place so far. For a drag from another program, the cursor shows what the smallest place under
/// the pointer answered (none: nothing takes the drop there).
fn report<T: 'static>(
    place: &DropPlace,
    answer: Option<(Zone, DropDecision)>,
    e: &DragMoveEvent<T>,
    cx: &mut App,
) {
    let pos = e.event.position;
    let shows_effect = shows_ole_effect(
        TypeId::of::<T>() == TypeId::of::<ExternalPaths>(),
        cx.has_global::<DraggingOutside>(),
    );
    let hover = cx.default_global::<DropHover>();
    if hover.at != pos {
        *hover = DropHover {
            at: pos,
            place: None,
        };
    }
    if let Some((zone, decision)) = answer
        && e.bounds.contains(&pos)
    {
        let area = f32::from(e.bounds.size.width) * f32::from(e.bounds.size.height);
        // The same place answering again at the same spot replaces its answer: a drag held still
        // (Windows repeats DragOver) must see what changed since, such as the folder check
        // landing, or the favorites never offer to add the folders until the mouse moves.
        if hover
            .place
            .as_ref()
            .is_none_or(|p| area < p.area || p.key == place.key)
        {
            hover.place = Some(HoveredPlace {
                area,
                key: place.key.clone(),
                item: place.item,
                zone,
                dest: place.dest.as_deref().map(Path::to_path_buf),
                decision,
            });
        }
    }
    if shows_effect {
        let effect = hover.place.as_ref().and_then(|p| p.decision.ole_effect);
        crate::platform::sys::show_drop_effect(effect);
    }
}

/// Whether the cursor of Windows' drag shows the drop's effect on this move: for a drag from
/// another program, and for one of Arke's own files that Arke handed to Windows ([`DraggingOutside`])
/// and that is now over another Arke window of this process (#1259). There Windows' drop target
/// finds Arke's own drag still running, so the window sees the files as `DraggedFiles` and not as
/// `ExternalPaths`; without this the cursor stayed a copy, whatever the drop did and the keys held.
const fn shows_ole_effect(external_paths: bool, own_drag_outside: bool) -> bool {
    external_paths || own_drag_outside
}

impl Render for DragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Hidden while Windows draws its own drag image outside the window; otherwise it sticks to
        // the edge.
        if cx.has_global::<DraggingOutside>() {
            return div();
        }
        let (action, keys) = Self::action_lines(window, cx);
        // Place the card just below-right of the cursor like Explorer, regardless of where the row
        // was grabbed.
        let card = div()
            .debug_selector(|| "drag-card".to_owned())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .px(theme::s_12())
            .py(theme::s_6())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(if self.count > 1 {
                        typed_icon(FileKind::Other, "", theme::icon())
                    } else {
                        typed_icon(self.kind, &self.ext, theme::icon())
                    })
                    .child(self.label.clone()),
            )
            .child(action)
            .children(keys);
        div()
            .pl(self.grab.x + theme::s_12())
            .pt(self.grab.y + theme::s_12())
            .child(card)
    }
}

/// Volume or share root: the first path component, lowercased. Each server and each phone is a
/// volume of its own (its origin). Without drive letters, the mount point the path is on.
pub(crate) fn volume(path: &Path) -> Option<String> {
    if let Some(url) = arke_core::remote::RemoteUrl::from_path(path) {
        return Some(url.origin());
    }
    match path.components().next()? {
        Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
        #[cfg(not(windows))]
        Component::RootDir => crate::platform::sys::mount_point_of(path)
            .map(|point| point.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// The volume all of `paths` are on; `None` when they are on several, or it isn't known.
pub(crate) fn common_volume(paths: &[PathBuf]) -> Option<String> {
    let (first, rest) = paths.split_first()?;
    let shared = volume(first)?;
    rest.iter()
        .all(|p| volume(p).as_deref() == Some(shared.as_str()))
        .then_some(shared)
}

/// What kind of place the folder at `path` is, for the drop policy.
pub(crate) fn dest_kind(path: &Path) -> DestKind {
    if let Some(url) = arke_core::remote::RemoteUrl::from_path(path) {
        return if url.scheme.is_mtp() {
            DestKind::Phone
        } else {
            DestKind::Remote
        };
    }
    match path.components().next() {
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)) =>
        {
            DestKind::Unc
        }
        _ => DestKind::Local,
    }
}

/// Whether dropping `sources` into `dest` would do anything: not into the folder they are all in
/// already, nor into one of them or a folder inside one.
pub(crate) fn useful_drop(sources: &[PathBuf], dest: &Path) -> bool {
    !sources.is_empty() && !already_in(sources, dest) && !into_itself(sources, dest)
}

/// Whether `sources` are all in `dest` already: a move there does nothing, but a copy or
/// shortcuts there do, as the drop menu offers them (#667).
pub(crate) fn already_in(sources: &[PathBuf], dest: &Path) -> bool {
    !sources.is_empty() && sources.iter().all(|p| p.parent() == Some(dest))
}

/// Whether `dest` is one of `sources` or inside one: nothing can go there.
fn into_itself(sources: &[PathBuf], dest: &Path) -> bool {
    sources.iter().any(|p| dest.starts_with(p))
}

/// Whether an item named `name` (not a folder) opens files dropped on it, as File Explorer has
/// a program, a batch script or a shortcut do (#458): the drop policy's [`Target::Program`]. Not
/// a PowerShell script, which File Explorer doesn't run on a drop either.
pub(crate) fn runs_dropped_files(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            ["exe", "bat", "cmd", "lnk"]
                .iter()
                .any(|p| e.eq_ignore_ascii_case(p))
        })
}

/// The name the drag card gives the program at `path`: a shortcut's without `.lnk`, as File
/// Explorer shows it.
fn program_name(path: &Path) -> String {
    let shortcut = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    let name = if shortcut {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// What drags `source`: the right button for a right drag ([`RightDrag`], or one another program
/// reports, #667), a finger for a touch drag.
fn drag_button(source: Source, cx: &App) -> Button {
    let from_another_program = matches!(source, Source::External | Source::Virtual | Source::Shell);
    if cx.has_global::<RightDrag>()
        || (from_another_program && crate::platform::sys::dropped_with_right_button())
    {
        Button::Right
    } else if cx.has_global::<crate::touch_hold::TouchPress>() {
        Button::Touch
    } else {
        Button::Left
    }
}

/// What a drag with no key does: the setting (`drag_default`), File Explorer's rule before the
/// settings are there.
fn drag_default(cx: &App) -> DragDefault {
    crate::settings::SettingsStore::try_global(cx).map_or(DragDefault::Explorer, |store| {
        store.read(cx).settings.drag_default
    })
}

/// What a file drag carries, read for the drop policy each time it is asked (shared, not
/// copied: every place under the pointer asks on every move and frame).
pub(crate) struct FileDrag {
    pub(crate) source: Source,
    pub(crate) paths: Arc<Vec<PathBuf>>,
    folders: Folders,
    in_temp: bool,
    volume: Option<String>,
    allowed: Allowed,
    /// The items, when they are dragged out of the Recycle Bin (`paths` are where they sit in
    /// it).
    recycled: Option<RecycledItems>,
}

impl FileDrag {
    /// The file drag `value` is (files from a list or the shelf, or from another program), if it
    /// is one.
    pub(crate) fn of(value: &dyn Any, cx: &App) -> Option<Self> {
        if let Some(dragged) = value.downcast_ref::<DraggedFiles>() {
            return Self::files(dragged, cx);
        }
        value
            .downcast_ref::<ExternalPaths>()
            .map(|paths| Self::external(paths, cx))
    }

    /// Files dragged from a list or the shelf: what the list drag carried as it started. `None`
    /// once the tab they came from is gone.
    pub(crate) fn files(dragged: &DraggedFiles, cx: &App) -> Option<Self> {
        dragged.source.upgrade()?;
        if let Some(recycled) = dragged.recycled_items(cx) {
            let paths = recycled
                .items
                .iter()
                .map(|item| PathBuf::from(&item.now))
                .collect();
            return Some(Self {
                source: Source::Recycled,
                paths: Arc::new(paths),
                volume: None,
                folders: Folders::NotAll,
                in_temp: false,
                allowed: Allowed::ALL,
                recycled: Some(recycled),
            });
        }
        let folders = |all: bool| if all { Folders::All } else { Folders::NotAll };
        let (source, paths, volume, folders) = if let Some(shelf) = &dragged.shelf {
            // The shelf doesn't say which of its items are folders: they aren't added to the
            // favorites from it.
            let paths = Arc::clone(&shelf.paths);
            let volume = common_volume(&paths);
            (Source::Shelf, paths, volume, Folders::NotAll)
        } else if let Some(start) = dragged.start(cx) {
            let all = start.folders.is_some();
            let paths = Arc::clone(&start.paths);
            (Source::Files, paths, start.volume.clone(), folders(all))
        } else {
            let paths = Arc::new(dragged.paths(cx));
            let volume = common_volume(&paths);
            let all = dragged.folders(cx).is_some();
            (Source::Files, paths, volume, folders(all))
        };
        Some(Self {
            source,
            paths,
            volume,
            folders,
            in_temp: false,
            allowed: Allowed::ALL,
            recycled: None,
        })
    }

    /// Files another program drags in: on disk, virtual, or for the shell. Which are folders is
    /// known once the favorites' background check has answered for them.
    pub(crate) fn external(paths: &ExternalPaths, cx: &App) -> Self {
        use crate::platform::{DropEffect, sys};
        let list = paths.paths();
        let source = if sys::is_virtual_drop(list) {
            Source::Virtual
        } else if sys::is_shell_drop(list) {
            Source::Shell
        } else {
            Source::External
        };
        let on_disk = source == Source::External;
        Self {
            source,
            folders: if on_disk {
                crate::workspace::pindrop::external_folders(list, cx)
            } else {
                Folders::NotAll
            },
            in_temp: on_disk && in_temp_folder(list),
            volume: if on_disk { common_volume(list) } else { None },
            allowed: Allowed {
                copy: sys::drop_allows(DropEffect::Copy),
                moves: sys::drop_allows(DropEffect::Move),
                links: sys::drop_allows(DropEffect::Link),
            },
            paths: Arc::new(list.to_vec()),
            recycled: None,
        }
    }

    /// What letting go over `target` (in `zone` of it, showing the folder `dest`) would do, with
    /// the keys and the button of the drag.
    pub(crate) fn decide(
        &self,
        target: Target,
        zone: Zone,
        dest: Option<&Path>,
        window: &Window,
        cx: &App,
    ) -> DropDecision {
        let dest_volume = dest.and_then(volume);
        let dest = dest.map(|path| {
            let (useful, here) = self.useful(target, path);
            Dest {
                kind: dest_kind(path),
                volume: dest_volume.as_deref(),
                useful,
                here,
            }
        });
        policy::decide(&DropInput {
            source: self.source,
            payload: Payload {
                folders: self.folders,
                in_temp: self.in_temp,
                volume: self.volume.as_deref(),
            },
            allowed: self.allowed,
            target,
            zone,
            dest,
            keys: Keys::from(window.modifiers()),
            button: drag_button(self.source, cx),
            drag_default: drag_default(cx),
        })
    }

    /// Whether the favorites can add what is dragged, as the drop policy says for a place that
    /// only adds to them.
    pub(crate) fn adds_favorites(&self) -> bool {
        let decision = policy::decide(&DropInput {
            source: self.source,
            payload: Payload {
                folders: self.folders,
                in_temp: self.in_temp,
                volume: self.volume.as_deref(),
            },
            allowed: self.allowed,
            target: Target::FavoritesGap,
            zone: Zone::Middle,
            dest: None,
            keys: Keys::default(),
            button: Button::Left,
            drag_default: DragDefault::Explorer,
        });
        decision.op == Op::AddFavorite
    }

    /// Whether a drop on `target`, showing `dest`, would do anything ([`Dest::useful`]), and
    /// whether the dragged items are all in `dest` already ([`Dest::here`]).
    fn useful(&self, target: Target, dest: &Path) -> (bool, bool) {
        if target == Target::Program {
            // A program opens files on disk, and not itself.
            let useful = !self.paths.is_empty()
                && !self.paths.iter().any(|p| arke_core::remote::is_remote(p))
                && !into_itself(&self.paths, dest);
            return (useful, false);
        }
        // Virtual files and a drop for the shell aren't anywhere yet: any folder takes them.
        if matches!(self.source, Source::Virtual | Source::Shell) {
            return (true, false);
        }
        if self.paths.is_empty() {
            return (false, false);
        }
        let here = already_in(&self.paths, dest);
        (!here && !into_itself(&self.paths, dest), here)
    }
}

/// What letting go of a drag that carries no files (a favorite, a tab) over `target` does.
pub(crate) fn decide_other(source: Source, target: Target, zone: Zone) -> DropDecision {
    policy::decide(&DropInput {
        source,
        payload: Payload {
            folders: Folders::NotAll,
            in_temp: false,
            volume: None,
        },
        allowed: Allowed::ALL,
        target,
        zone,
        dest: None,
        keys: Keys::default(),
        button: Button::Left,
        drag_default: DragDefault::Explorer,
    })
}

/// How a place shows that letting go over it would drop there.
#[derive(Clone)]
pub(crate) enum Look {
    /// The place itself takes the highlight the policy asks for.
    Itself,
    /// Another element draws it ([`told_highlight`]): told on each frame whether to.
    Told(Rc<std::cell::Cell<bool>>),
    /// Nothing: the place marks itself (an insertion mark), or is never highlighted.
    Not,
}

/// Which edges of a place are its [`Zone::EdgeBefore`] and [`Zone::EdgeAfter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edges {
    /// Left and right (a tile).
    LeftRight,
    /// Top and bottom (a row).
    TopBottom,
}

/// How thick the bands at a favorite's edges are that add to the favorites, in unscaled pixels.
const EDGE_BAND: f32 = 6.;

/// What a place adds to a collection it owns, which only it can do: dropped files to the shelf,
/// dragged folders to the favorites.
pub(crate) enum Added {
    /// The paths, each with whether it is a folder (when known).
    Shelf(Vec<(PathBuf, bool)>),
    /// Where the insertion mark shows.
    Favorites { folders: Vec<PathBuf>, at: Insert },
}

type AddFn = Rc<dyn Fn(Added, &mut Window, &mut App)>;

/// A place that takes file drags, as it describes itself to [`TakesDrops::drop_target`].
#[derive(Clone)]
pub(crate) struct DropPlace {
    target: Target,
    /// The folder it shows, or the program it is.
    dest: Option<Rc<Path>>,
    /// The tab that runs drops from other programs, and the one its countdown acts on. `None`
    /// for an area that only says nothing takes the drop there.
    tab: Option<crate::spring::Target>,
    look: Look,
    edges: Option<Edges>,
    /// Names the place: its countdown, and the edge the pointer is at.
    key: SharedString,
    /// Which item of which of its owner's lists it is, for the owner's insertion marks.
    item: Option<(u32, usize)>,
    /// What [`SpringAction::Levels`] lists.
    levels: Option<Rc<Vec<(String, PathBuf)>>>,
    /// The tab [`SpringAction::Activate`] brings forward.
    tab_id: Option<u64>,
    /// A tree row under a favorite (not under This PC): the tree [`SpringAction::Expand`] opens.
    favorites_tree: bool,
    /// A favorite dragged out of the sidebar over it is over a place that takes drops (and
    /// stays a favorite). Not over a list's blank space: see [`Self::not_for_favorites`].
    for_favorites: bool,
    on_add: Option<AddFn>,
}

impl DropPlace {
    /// A place showing the folder `dest`, as `role`; drops from other programs, and its
    /// countdown, run in `tab`.
    pub(crate) fn folder(
        dest: impl Into<Rc<Path>>,
        role: policy::Role,
        tab: crate::spring::Target,
    ) -> Self {
        let dest: Rc<Path> = dest.into();
        let key = format!("{role:?}:{}", dest.display()).into();
        Self {
            dest: Some(dest),
            key,
            ..Self::new(Target::Folder(role), tab)
        }
    }

    /// A program, batch script or shortcut at `program` in a list, which opens files dropped on
    /// it ([`Target::Program`], #458); the drops run in `tab`.
    pub(crate) fn program(program: impl Into<Rc<Path>>, tab: crate::spring::Target) -> Self {
        let program: Rc<Path> = program.into();
        let key = format!("Program:{}", program.display()).into();
        Self {
            dest: Some(program),
            key,
            ..Self::new(Target::Program, tab)
        }
    }

    /// A place that is `target` (not a folder), acting in `tab`.
    pub(crate) fn new(target: Target, tab: crate::spring::Target) -> Self {
        Self {
            target,
            dest: None,
            tab: Some(tab),
            look: Look::Itself,
            edges: None,
            key: format!("{target:?}").into(),
            item: None,
            levels: None,
            tab_id: None,
            favorites_tree: false,
            for_favorites: true,
            on_add: None,
        }
    }

    /// An area where nothing under the pointer takes a drop: the window, the sidebar.
    fn nothing(target: Target) -> Self {
        Self {
            target,
            dest: None,
            tab: None,
            look: Look::Not,
            edges: None,
            key: format!("{target:?}").into(),
            item: None,
            levels: None,
            tab_id: None,
            favorites_tree: false,
            for_favorites: false,
            on_add: None,
        }
    }

    pub(crate) fn look(mut self, look: Look) -> Self {
        self.look = look;
        self
    }

    /// Its `edges` add the dragged folders to the favorites ([`Zone`]).
    pub(crate) fn edges(mut self, edges: Edges) -> Self {
        self.edges = Some(edges);
        self
    }

    /// Names it (instead of its target and folder): for its countdown bar, and to tell it from a
    /// place showing the same folder the same way.
    pub(crate) fn key(mut self, key: impl Into<SharedString>) -> Self {
        self.key = key.into();
        self
    }

    /// It is item `ix` of its owner's list `list` (for the owner's insertion marks).
    pub(crate) fn item(mut self, list: u32, ix: usize) -> Self {
        self.item = Some((list, ix));
        self
    }

    pub(crate) fn levels(mut self, levels: Vec<(String, PathBuf)>) -> Self {
        self.levels = Some(Rc::new(levels));
        self
    }

    pub(crate) fn tab_id(mut self, id: u64) -> Self {
        self.tab_id = Some(id);
        self
    }

    /// A list's blank space (the file list's, the column view's): a favorite let go there leaves
    /// the favorites. The list fills the window, so counting it as a place that takes the
    /// favorite would leave nowhere to drag one off but out of the window.
    pub(crate) fn not_for_favorites(mut self) -> Self {
        self.for_favorites = false;
        self
    }

    /// A tree row in the favorites' tree (`true`) or under This PC.
    pub(crate) fn favorites_tree(mut self, favorites: bool) -> Self {
        self.favorites_tree = favorites;
        self
    }

    /// Adds to the shelf or the favorites, when the policy says the drop does.
    pub(crate) fn on_add(mut self, add: impl Fn(Added, &mut Window, &mut App) + 'static) -> Self {
        self.on_add = Some(Rc::new(add));
        self
    }

    /// The bar filling under it while its countdown runs (place inside its `relative()`).
    pub(crate) fn spring_bar(&self, cx: &App) -> Option<AnyElement> {
        crate::spring::bar(&self.key, cx)
    }

    /// The part of it at `pos`, for a place drawn at `bounds`.
    fn zone_at(&self, bounds: Bounds<Pixels>, pos: Point<Pixels>) -> Zone {
        let Some(edges) = self.edges else {
            return Zone::Middle;
        };
        let (start, end, at) = match edges {
            Edges::LeftRight => (bounds.left(), bounds.right(), pos.x),
            Edges::TopBottom => (bounds.top(), bounds.bottom(), pos.y),
        };
        edge_zone(
            f32::from(start),
            f32::from(end),
            f32::from(at),
            f32::from(crate::theme::scaled_px(EDGE_BAND)),
        )
    }

    /// The part of it the last move found the pointer in: where a drop now goes.
    fn zone(&self, window: &Window, cx: &App) -> Zone {
        if self.edges.is_none() {
            return Zone::Middle;
        }
        hovered_at(window.mouse_position(), cx)
            .filter(|p| p.key == self.key)
            .map_or(Zone::Middle, |p| p.zone)
    }

    /// The policy's answer for `drag` over this place, now.
    fn decide(&self, drag: &FileDrag, window: &Window, cx: &App) -> DropDecision {
        drag.decide(
            self.target,
            self.zone(window, cx),
            self.dest.as_deref(),
            window,
            cx,
        )
    }

    /// What its countdown does when the policy's `action` ends it.
    fn spring_action(&self, action: SpringAction) -> Option<crate::spring::Action> {
        use crate::spring::Action as A;
        Some(match action {
            SpringAction::Open => A::Open(self.dest.as_deref()?.to_path_buf()),
            SpringAction::Expand => {
                A::Expand(self.dest.as_deref()?.to_path_buf(), self.favorites_tree)
            }
            SpringAction::Activate => A::Activate(self.tab_id?),
            SpringAction::Back => A::Back,
            SpringAction::Levels => A::Levels(self.levels.as_deref()?.clone()),
        })
    }

    /// Whether it may add the dragged folders to the favorites, which needs to know which of
    /// another program's paths are folders.
    fn adds_favorites(&self) -> bool {
        self.edges.is_some() || self.target == Target::FavoritesGap
    }
}

/// The zone of a place from `start` to `end` along its axis for the pointer at `at`, with
/// `band`-thick edges. A place too small for two bands and a middle is all middle.
fn edge_zone(start: f32, end: f32, at: f32, band: f32) -> Zone {
    if end - start < band * 3. {
        Zone::Middle
    } else if at - start < band {
        Zone::EdgeBefore
    } else if end - at < band {
        Zone::EdgeAfter
    } else {
        Zone::Middle
    }
}

/// The highlight a place takes for the policy's `highlight`.
fn highlight_style(s: StyleRefinement, highlight: Highlight) -> StyleRefinement {
    match highlight {
        Highlight::Into => into_style(s),
        Highlight::AddTo => s.bg(theme::signal_wash()),
        Highlight::Off | Highlight::Insert(_) => s,
    }
}

/// A drop into it: wash and border.
fn into_style(s: StyleRefinement) -> StyleRefinement {
    s.bg(theme::signal_wash())
        .border_color(theme::signal_line())
}

/// The highlight another element draws for a place with [`Look::Told`] (a list row's wash, under
/// the row's content), following the drag over the place through the place's `group`.
pub(crate) fn told_highlight<E: InteractiveElement>(
    d: E,
    group: SharedString,
    told: Rc<std::cell::Cell<bool>>,
) -> E {
    d.can_drop(move |_, _, _| told.get())
        .group_drag_over::<DraggedFiles>(group.clone(), into_style)
        .group_drag_over::<ExternalPaths>(group, into_style)
}

/// Every place that takes file drags takes them through this, so every one does what the drop
/// policy says and nothing else (a source check keeps it so).
pub(crate) trait TakesDrops: InteractiveElement + Sized {
    /// Takes the file drags (from a list, the shelf or another program) the policy lets `place`
    /// take: whether it takes them, its highlight, the drag card's line and the cursor over it,
    /// its countdown, and the drop. Also tells a dragged favorite that it is over a place that
    /// takes drops, where it stays a favorite.
    fn drop_target(self, place: DropPlace) -> Self {
        let place = Rc::new(place);
        let asked = Rc::clone(&place);
        // GPUI asks this for every drop on the element: drags that carry no files (a favorite, a
        // tab) are for the element's own drops to take or not.
        let d = self.can_drop(move |value, window, cx| {
            let decision = FileDrag::of(value, cx).map(|drag| asked.decide(&drag, window, cx));
            if let Look::Told(told) = &asked.look {
                told.set(decision.is_some_and(|d| d.highlight == Highlight::Into));
            }
            decision.is_none_or(|d| d.accepts)
        });
        let d = if matches!(place.look, Look::Itself) {
            let (files, external) = (Rc::clone(&place), Rc::clone(&place));
            d.drag_over::<DraggedFiles>(move |s, dragged, window, cx| {
                match FileDrag::files(dragged, cx) {
                    Some(drag) => highlight_style(s, files.decide(&drag, window, cx).highlight),
                    None => s,
                }
            })
            .drag_over::<ExternalPaths>(move |s, paths, window, cx| {
                let drag = FileDrag::external(paths, cx);
                highlight_style(s, external.decide(&drag, window, cx).highlight)
            })
        } else {
            d
        };
        let (files, external, pin) = (Rc::clone(&place), Rc::clone(&place), Rc::clone(&place));
        let (dropped_files, dropped_external) = (Rc::clone(&place), place);
        d.on_drag_move(move |e: &DragMoveEvent<DraggedFiles>, window, cx| {
            if !passed(&files, e, window, cx) {
                let drag = FileDrag::files(e.drag(cx), cx);
                moved(&files, drag, e, window, cx);
            }
        })
        .on_drag_move(move |e: &DragMoveEvent<ExternalPaths>, window, cx| {
            if passed(&external, e, window, cx) {
                return;
            }
            let drag = FileDrag::external(e.drag(cx), cx);
            if external.adds_favorites()
                && drag.source == Source::External
                && let Some(view) = external.tab.as_ref().and_then(|t| t.view(cx))
            {
                let fs = Arc::clone(&view.read(cx).services.fs);
                crate::workspace::pindrop::check_folders(drag.paths.to_vec(), fs, cx);
            }
            moved(&external, Some(drag), e, window, cx);
        })
        .on_drag_move(
            move |e: &DragMoveEvent<crate::workspace::DraggedPin>, _, cx| {
                if !pin.for_favorites {
                    return;
                }
                let zone = pin.zone_at(e.bounds, e.event.position);
                let decision = decide_other(Source::Favorite, pin.target, zone);
                report(&pin, Some((zone, decision)), e, cx);
            },
        )
        .on_drop(move |dragged: &DraggedFiles, window, cx| {
            let Some(drag) = FileDrag::files(dragged, cx) else {
                return;
            };
            let runner = dragged.source.upgrade();
            let items = dragged.clone();
            dropped(
                &dropped_files,
                drag,
                runner,
                Box::new(move |cx: &App| items.items(cx)),
                window,
                cx,
            );
        })
        .on_drop(move |paths: &ExternalPaths, window, cx| {
            let drag = FileDrag::external(paths, cx);
            let runner = dropped_external.tab.as_ref().and_then(|t| t.view(cx));
            let list = paths.paths().to_vec();
            dropped(
                &dropped_external,
                drag,
                runner,
                Box::new(move |_: &App| {
                    // Windows doesn't say which are folders; the shelf finds out. Files a
                    // program extracted to the temp folder for this drop are gone once it
                    // returns: Arke holds them.
                    let (paths, _) = hold_temp_drop(list);
                    paths.into_iter().map(|p| (p, false)).collect()
                }),
                window,
                cx,
            );
        })
    }
}

impl<E: InteractiveElement> TakesDrops for E {}

/// An area where nothing under the pointer takes a drop (the window, the sidebar's empty space):
/// says so to the drag card and to the cursor of a drag from another program, unless a place
/// inside it answers on the same move.
pub(crate) fn report_nothing<E: InteractiveElement>(d: E, target: Target) -> E {
    let files = Rc::new(DropPlace::nothing(target));
    let external = Rc::clone(&files);
    d.on_drag_move(move |e: &DragMoveEvent<DraggedFiles>, window, cx| {
        if !passed(&files, e, window, cx) {
            let drag = FileDrag::files(e.drag(cx), cx);
            moved(&files, drag, e, window, cx);
        }
    })
    .on_drag_move(move |e: &DragMoveEvent<ExternalPaths>, window, cx| {
        if !passed(&external, e, window, cx) {
            let drag = FileDrag::external(e.drag(cx), cx);
            moved(&external, Some(drag), e, window, cx);
        }
    })
}

/// A file drag moved over the window, outside `place`: every place hears every move, and only
/// the places under the pointer read what is dragged. Outside, it says nothing for the move,
/// and its countdown, if one runs, stops. Returns whether the pointer is outside it.
fn passed<T: 'static>(
    place: &DropPlace,
    e: &DragMoveEvent<T>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if e.bounds.contains(&e.event.position) {
        return false;
    }
    report(place, None, e, cx);
    crate::spring::leave(&place.key, window, cx);
    true
}

/// A file drag moved over the window: `place` answers for it, and its countdown runs while the
/// policy says the place springs.
fn moved<T: 'static>(
    place: &DropPlace,
    drag: Option<FileDrag>,
    e: &DragMoveEvent<T>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(drag) = drag else {
        return;
    };
    let pos = e.event.position;
    let zone = place.zone_at(e.bounds, pos);
    let decision = drag.decide(place.target, zone, place.dest.as_deref(), window, cx);
    report(place, Some((zone, decision)), e, cx);
    let Some(tab) = &place.tab else {
        return;
    };
    if let Some(spring) = decision.spring {
        debug_assert_eq!(spring.delay, crate::spring::SPRING_DELAY, "one delay");
    }
    match decision.spring.and_then(|s| place.spring_action(s.action)) {
        Some(action) => crate::spring::hover_at(
            place.key.to_string(),
            action,
            tab.clone(),
            e.bounds.contains(&pos),
            pos,
            window,
            cx,
        ),
        None => crate::spring::leave(&place.key, window, cx),
    }
}

/// A file drag let go on `place`: asks the policy once more, with the keys held now, and does
/// what it says. `runner` is the tab whose list carries out file operations; `shelf_items` what
/// joins the shelf, read only if the drop adds to it.
fn dropped(
    place: &DropPlace,
    drag: FileDrag,
    runner: Option<Entity<Explorer>>,
    shelf_items: ShelfItems,
    window: &mut Window,
    cx: &mut App,
) {
    let decision = place.decide(&drag, window, cx);
    match (decision.op, place.on_add.as_ref()) {
        (Op::AddToShelf, Some(add)) => {
            finish_drop(cx);
            let items = shelf_items(cx);
            add.as_ref()(Added::Shelf(items), window, cx);
        }
        (Op::AddFavorite, Some(add)) => {
            finish_drop(cx);
            let at = match decision.highlight {
                Highlight::Insert(at) => at,
                Highlight::Off | Highlight::Into | Highlight::AddTo => Insert::Here,
            };
            add.as_ref()(
                Added::Favorites {
                    folders: Arc::unwrap_or_clone(drag.paths),
                    at,
                },
                window,
                cx,
            );
        }
        (Op::AddToShelf | Op::AddFavorite, None) => {}
        _ => {
            if let Some(runner) = runner {
                let dest = place.dest.as_deref().map(Path::to_path_buf);
                let shown = place.tab.as_ref().and_then(|tab| tab.shown(cx));
                apply(drag, decision, dest, &runner, shown.as_ref(), window, cx);
            }
        }
    }
}

/// A drop is done: the spring-loaded folders stay open, and a right drag is over.
fn finish_drop(cx: &mut App) {
    crate::spring::note_drop(cx);
    if cx.has_global::<RightDrag>() {
        cx.remove_global::<RightDrag>();
    }
}

/// How deep the band along a scrolling area's edge is where a drag scrolls it, in unscaled
/// pixels.
const SCROLL_BAND: f32 = 28.;
/// How far a drag at the very edge scrolls each tick, in unscaled pixels; less further in.
const SCROLL_STEP: f32 = 14.;
/// How often a drag resting in the band scrolls.
const SCROLL_TICK: std::time::Duration = std::time::Duration::from_millis(16);

/// Which way an area scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollAxis {
    Vertical,
    Horizontal,
}

/// A drag resting near an edge is scrolling an area: one at a time, app-wide.
struct EdgeScrolling;

impl gpui::Global for EdgeScrolling {}

/// While anything is dragged (files, a favorite, a tab), an area scrolled by `scroll` scrolls
/// when the pointer rests in the band along its start or end edge, faster nearer the edge, as
/// File Explorer and Total Commander do: places out of view can be reached without letting go.
/// Placed in the area's element (it draws nothing).
pub(crate) fn edge_scroller(
    scroll: gpui::ScrollHandle,
    axis: ScrollAxis,
    cx: &App,
) -> Option<AnyElement> {
    if !cx.has_active_drag() {
        return None;
    }
    Some(
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || !cx.has_active_drag()
                        || edge_step(&scroll, axis, e.position) == 0.
                    {
                        return;
                    }
                    start_edge_scroll(scroll.clone(), axis, window, cx);
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element(),
    )
}

/// How far `scroll` moves this tick for the pointer at `at`: toward the start (negative) or the
/// end, or not at all outside the bands.
fn edge_step(scroll: &gpui::ScrollHandle, axis: ScrollAxis, at: Point<Pixels>) -> f32 {
    let view = scroll.bounds();
    let (start, end, along, across, from, to) = match axis {
        ScrollAxis::Vertical => (
            view.top(),
            view.bottom(),
            at.y,
            at.x,
            view.left(),
            view.right(),
        ),
        ScrollAxis::Horizontal => (
            view.left(),
            view.right(),
            at.x,
            at.y,
            view.top(),
            view.bottom(),
        ),
    };
    if across < from || across > to || along < start || along > end {
        return 0.;
    }
    let band = f32::from(crate::theme::scaled_px(SCROLL_BAND));
    let step = f32::from(crate::theme::scaled_px(SCROLL_STEP));
    let (into_start, into_end) = (f32::from(along - start), f32::from(end - along));
    if f32::from(end - start) < band * 3. {
        0.
    } else if into_start < band {
        -step * (band - into_start) / band
    } else if into_end < band {
        step * (band - into_end) / band
    } else {
        0.
    }
}

/// Starts scrolling `scroll` while the drag rests in one of its bands, unless a drag is
/// scrolling an area already.
fn start_edge_scroll(
    scroll: gpui::ScrollHandle,
    axis: ScrollAxis,
    window: &mut Window,
    cx: &mut App,
) {
    if cx.has_global::<EdgeScrolling>() {
        return;
    }
    cx.set_global(EdgeScrolling);
    window
        .spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                let going = cx
                    .update(|window, cx| {
                        let step = edge_step(&scroll, axis, window.mouse_position());
                        if !cx.has_active_drag() || step == 0. {
                            return false;
                        }
                        let (offset, max) = (scroll.offset(), scroll.max_offset());
                        // Offsets run from zero (the start) down to minus the most it scrolls.
                        let next = match axis {
                            ScrollAxis::Vertical => gpui::point(
                                offset.x,
                                (offset.y - gpui::px(step)).min(gpui::px(0.)).max(-max.y),
                            ),
                            ScrollAxis::Horizontal => gpui::point(
                                (offset.x - gpui::px(step)).min(gpui::px(0.)).max(-max.x),
                                offset.y,
                            ),
                        };
                        if next != offset {
                            scroll.set_offset(next);
                            window.refresh();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            }
            let _ = cx.update(|_, cx| {
                if cx.has_global::<EdgeScrolling>() {
                    cx.remove_global::<EdgeScrolling>();
                }
            });
        })
        .detach();
}

/// Ends a right-button drag that was released where nothing takes a drop (or outside the window).
fn end_right_drag(window: &mut Window, cx: &mut App) {
    if cx.has_global::<RightDrag>() {
        cx.remove_global::<RightDrag>();
        cx.stop_active_drag(window);
    }
}

/// Ends the drag without a drop (Esc, or Windows' drag ended it), with what a right drag left:
/// a [`RightDrag`] left behind would make the next left drag ask instead of moving.
pub(crate) fn stop_drag(window: &mut Window, cx: &mut App) {
    if cx.has_global::<RightDrag>() {
        cx.remove_global::<RightDrag>();
    }
    cx.stop_active_drag(window);
}

impl Explorer {
    /// Right button pressed on an item: remember it; the menu opens on release, or it becomes a
    /// drag once the mouse moves.
    pub(crate) fn note_right_press(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.right_press = Some(RightPress { at });
        cx.notify();
    }

    /// Right button released without dragging: the context menu, where it was released.
    pub(crate) fn right_press_released(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_press.take().is_some() {
            self.open_context_menu(at, window, cx);
        }
    }

    /// The mouse moved with the right button down: past the threshold, start the drag by replaying
    /// the press to GPUI as a left press and move, after this event (GPUI's mouse handlers aren't
    /// available while it is dispatching one).
    pub(crate) fn right_press_moved(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.right_press else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Right) {
            // Released somewhere we didn't hear about.
            self.right_press = None;
            self.cancel_early_menu();
            cx.notify();
            return;
        }
        // The same distance as every other drag (the system's drag rectangle).
        let moved = event.position - press.at;
        let threshold = cx.drag_threshold();
        if moved.x.abs() <= threshold.width && moved.y.abs() <= threshold.height {
            return;
        }
        self.right_press = None;
        self.cancel_early_menu();
        let (from, to, modifiers) = (press.at, event.position, event.modifiers);
        cx.set_global(RightDrag);
        window.defer(cx, move |window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: from,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: to,
                    pressed_button: Some(MouseButton::Left),
                    modifiers,
                }),
                cx,
            );
            // The item didn't start a drag (it is being renamed, say): nothing to drop, and the
            // replayed left press must not stay armed for a later click or drag.
            if !cx.has_active_drag() && cx.has_global::<RightDrag>() {
                cx.remove_global::<RightDrag>();
                crate::press_guard::cancel_press(MouseButton::Left, window, cx);
                let _ = window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: to,
                        pressed_button: Some(MouseButton::Right),
                        modifiers,
                    }),
                    cx,
                );
            }
            window.refresh();
        });
        cx.notify();
    }

    /// Window-wide mouse listeners while the right button is down on an item or a right drag runs:
    /// item rows only hear events over themselves.
    pub(crate) fn render_right_drag_listener(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.right_press.is_none() && !cx.has_global::<RightDrag>() {
            return None;
        }
        let this = cx.entity().downgrade();
        Some(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let on_move = this.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        if cx.has_global::<RightDrag>() {
                            // No button down any more: released where no event reached us. (The
                            // replayed left move that starts the drag has a button.)
                            if e.pressed_button.is_none() && cx.has_active_drag() {
                                end_right_drag(window, cx);
                            }
                            return;
                        }
                        let _ =
                            on_move.update(cx, |this, cx| this.right_press_moved(e, window, cx));
                    });
                    let on_up = this;
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || e.button != MouseButton::Right {
                            return;
                        }
                        if cx.has_global::<RightDrag>() {
                            // A drop target may still take this release (it runs in the same
                            // dispatch and clears the flag itself); otherwise the drag just ends.
                            window.defer(cx, end_right_drag);
                            return;
                        }
                        if crate::press_guard::is_cancel(e) {
                            // The real release went elsewhere: no menu.
                            let _ = on_up.update(cx, |this, cx| {
                                this.right_press = None;
                                cx.notify();
                            });
                            return;
                        }
                        let _ = on_up.update(cx, |this, cx| {
                            this.right_press_released(e.position, window, cx);
                        });
                    });
                },
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }
}

/// Reads the dragged Shelf items (path, is a folder) when a drop needs them.
type ShelfItems = Box<dyn FnOnce(&App) -> Vec<(PathBuf, bool)>>;

/// A drop waiting for its menu's answer (Alt, or a right drag).
pub(crate) struct PendingDrop {
    pub(crate) sources: Vec<PathBuf>,
    /// The folder it goes into; `None` on the Recycle Bin.
    pub(crate) dest: Option<PathBuf>,
    /// The sources are files Arke holds for a program that extracted them to the temp folder
    /// ([`hold_temp_drop`]): its own copies, moved in whatever is chosen.
    pub(crate) held: bool,
    /// Virtual files, read from their program while the drop was handled.
    pub(crate) virtual_files: Option<crate::platform::VirtualDrop>,
}

impl PendingDrop {
    /// Files on disk, let go on `dest`.
    pub(crate) fn paths(sources: Vec<PathBuf>, dest: Option<PathBuf>) -> Self {
        Self {
            sources,
            dest,
            held: false,
            virtual_files: None,
        }
    }
}

/// Does what `decision` says with the files of `drag`, let go on `dest` (`None`: the Recycle Bin),
/// with `runner` the tab whose list carries it out. A menu that asks first opens in `shown`, the
/// tab showing the place it was let go on, when known: the drag may have come from a tab hidden
/// behind it, or from another window, where the menu wouldn't be seen (#667). What a place adds
/// to the shelf or the favorites is that place's own business ([`DropPlace::on_add`]).
pub(crate) fn apply(
    drag: FileDrag,
    decision: DropDecision,
    dest: Option<PathBuf>,
    runner: &Entity<Explorer>,
    shown: Option<&Entity<Explorer>>,
    window: &mut Window,
    cx: &mut App,
) {
    let modifiers = window.modifiers();
    log::info!(
        "drop {} items ({:?}) on {} (right {}, Alt {}, Ctrl {}, Shift {}): {:?}",
        drag.paths.len(),
        drag.source,
        dest.as_deref()
            .map_or_else(|| "the Recycle Bin".to_owned(), |d| d.display().to_string()),
        drag_button(drag.source, cx) == Button::Right,
        modifiers.alt,
        modifiers.control,
        modifiers.shift,
        decision.op,
    );
    finish_drop(cx);
    let FileDrag {
        source,
        paths,
        recycled,
        ..
    } = drag;
    if source == Source::Recycled {
        // Moved out of the bin into the folder: the page restores them there (#739).
        if let (Op::Transfer(_), Some(dest), Some(recycled)) = (decision.op, dest, recycled) {
            let items = recycled.items.as_ref().clone();
            let _ = recycled
                .page
                .update(cx, |page, cx| page.restore_to(items, dest, cx));
        }
        return;
    }
    let paths = Arc::unwrap_or_clone(paths);
    match decision.op {
        Op::Transfer(transfer) => {
            if let Some(dest) = dest {
                transfer_into(source, paths, dest, transfer, runner, cx);
            }
        }
        Op::Shell(transfer) => {
            if let Some(dest) = dest {
                drop_for_shell_into(&dest, transfer, runner, cx);
            }
        }
        Op::Ask { default, offers } => {
            let asker = shown.unwrap_or(runner);
            ask(source, paths, dest, (default, offers), asker, window, cx);
        }
        Op::Recycle | Op::DeletePermanently => {
            let recycle = decision.op == Op::Recycle;
            runner.update(cx, |e, cx| e.delete_dropped(paths, recycle, window, cx));
        }
        Op::OpenWith => {
            if let Some(program) = dest {
                // Files a program extracted to the temp folder for this drop are gone once it
                // returns: Arke holds them for the program it starts.
                let paths = if source == Source::External {
                    hold_temp_drop(paths).0
                } else {
                    paths
                };
                runner.update(cx, |e, cx| e.run_with_dropped(program, paths, cx));
            }
        }
        Op::Nothing
        | Op::AddToShelf
        | Op::AddFavorite
        | Op::MoveFavorite
        | Op::KeepFavorite
        | Op::RemoveFavorite
        | Op::HandOut { .. } => {}
    }
}

/// Moves, copies or makes shortcuts to `paths` in `dest`.
fn transfer_into(
    source: Source,
    paths: Vec<PathBuf>,
    dest: PathBuf,
    transfer: Transfer,
    runner: &Entity<Explorer>,
    cx: &mut App,
) {
    match source {
        Source::Virtual => drop_virtual_into(dest, runner, cx),
        Source::External => {
            // Files a program extracted to the temp folder for this drop are gone once it
            // returns: Arke holds them, and moves its own copies in.
            let (paths, held) = hold_temp_drop(paths);
            if transfer == Transfer::Link && !held {
                runner.update(cx, |e, cx| e.create_shortcuts(paths, dest, cx));
            } else if held || transfer == Transfer::Move {
                runner.update(cx, |e, cx| e.transfer_paths(paths, dest, true, cx));
            } else {
                runner.update(cx, |e, cx| {
                    let shell = Arc::clone(&e.services.shell);
                    let writable = Writable::note(&paths, move |p| shell.is_fixed_disk(p));
                    if useful_drop(&paths, &dest) || already_in(&paths, &dest) {
                        e.run_dropped_copy(paths, dest, writable, cx);
                    }
                });
            }
        }
        Source::Files
        | Source::Shelf
        | Source::Shell
        | Source::Recycled
        | Source::Favorite
        | Source::Tab { .. } => match transfer {
            Transfer::Link => runner.update(cx, |e, cx| e.create_shortcuts(paths, dest, cx)),
            Transfer::Move | Transfer::Copy => {
                let is_move = transfer == Transfer::Move;
                if is_move && source == Source::Shelf {
                    crate::shelf::ShelfStore::global(cx).update(cx, |s, _| s.note_moving(&paths));
                }
                runner.update(cx, |e, cx| e.transfer_paths(paths, dest, is_move, cx));
            }
        },
    }
}

/// Asks with the drop menu what to do, offering what the policy said. The menu opens in `runner`,
/// which then carries out the answer.
fn ask(
    source: Source,
    paths: Vec<PathBuf>,
    dest: Option<PathBuf>,
    (default, offers): (Choice, Offers),
    runner: &Entity<Explorer>,
    window: &mut Window,
    cx: &mut App,
) {
    let at = window.mouse_position();
    let pending = match source {
        Source::Virtual => {
            // Read now, while the drop is handled; written out once the menu has its answer.
            let (Some(dest), Some(taken)) = (dest, crate::platform::sys::take_virtual_drop())
            else {
                return;
            };
            match taken {
                Ok(drop) => PendingDrop {
                    virtual_files: Some(drop),
                    ..PendingDrop::paths(Vec::new(), Some(dest))
                },
                Err(error) => {
                    runner.update(cx, |e, cx| {
                        e.error = Some(error.to_string());
                        cx.notify();
                    });
                    return;
                }
            }
        }
        Source::Shell => {
            // A drop for the shell can't wait for a menu: the program it comes from looks at the
            // outcome as soon as the drop returns. It goes to the shell as the menu's first item
            // would have it.
            if let (Some(dest), Choice::Transfer(transfer)) = (dest, default) {
                drop_for_shell_into(&dest, transfer, runner, cx);
            }
            return;
        }
        Source::External => {
            let (sources, held) = hold_temp_drop(paths);
            PendingDrop {
                held,
                ..PendingDrop::paths(sources, dest)
            }
        }
        Source::Files
        | Source::Shelf
        | Source::Recycled
        | Source::Favorite
        | Source::Tab { .. } => PendingDrop::paths(paths, dest),
    };
    runner.update(cx, |e, cx| {
        e.open_drop_menu(pending, default, offers, at, window, cx);
    });
}

/// Virtual files (#206): read from the source now, while the drop is handled, then copied in
/// the background.
fn drop_virtual_into(dest: PathBuf, target: &Entity<Explorer>, cx: &mut App) {
    let Some(taken) = crate::platform::sys::take_virtual_drop() else {
        return;
    };
    match taken {
        Ok(drop) => target.update(cx, |e, cx| e.drop_virtual_files(drop, dest, cx)),
        Err(error) => target.update(cx, |e, cx| {
            e.error = Some(error.to_string());
            cx.notify();
        }),
    }
}

/// A source that lists files but names none (#553): the drop goes to the folder's drop target in
/// the shell, which runs the folder's drag-and-drop handlers as File Explorer does (Bandizip
/// extracts straight into the folder this way), with the keys that ask it for `transfer`. Waits
/// for it: the source looks at the outcome once the drop returns.
fn drop_for_shell_into(dest: &Path, transfer: Transfer, target: &Entity<Explorer>, cx: &mut App) {
    let modifiers = Modifiers {
        control: transfer != Transfer::Move,
        shift: transfer != Transfer::Copy,
        ..Modifiers::default()
    };
    log::info!("drop for the shell into {} ({transfer:?})", dest.display());
    let Some(result) = crate::platform::sys::drop_for_shell(dest, modifiers) else {
        return;
    };
    if let Err(error) = result {
        log::warn!("drop for the shell into {}: {error}", dest.display());
        target.update(cx, |e, cx| {
            e.error = Some(error.to_string());
            cx.notify();
        });
    }
}

impl Explorer {
    /// What a drag starting on item `ix` carries: from the list ([`Self::drag_paths`]), or for a
    /// drag from the column view's parent column (`parent_column`, #525), that row's item.
    pub(crate) fn dragged(&self, ix: usize, parent_column: bool) -> Dragged {
        if parent_column {
            let Some((path, is_dir)) = self.parent_column_item(ix) else {
                return Dragged::default();
            };
            return Dragged {
                paths: vec![path.clone()],
                folders: is_dir.then(|| vec![path.clone()]),
                items: vec![(path, is_dir)],
            };
        }
        Dragged {
            paths: self.drag_paths(ix),
            folders: self.drag_folders(ix),
            items: self.drag_items(ix),
        }
    }

    /// Paths dragged when starting from item `ix`: the whole selection if it's selected, else just
    /// that item.
    pub(crate) fn drag_paths(&self, ix: usize) -> Vec<PathBuf> {
        if self.search.mode {
            return self
                .search_drag_items(ix)
                .into_iter()
                .map(|(p, _)| p)
                .collect();
        }
        let selected = self
            .view()
            .and_then(|v| v.get(ix).map(|e| self.selection.contains(&e.name)))
            .unwrap_or(false);
        if selected {
            self.selected_targets()
                .into_iter()
                .map(|(p, _)| p)
                .collect()
        } else {
            self.path_at(ix).map(|(p, _)| p).into_iter().collect()
        }
    }

    /// [`Self::drag_paths`] if every one is a folder.
    pub(crate) fn drag_folders(&self, ix: usize) -> Option<Vec<PathBuf>> {
        if self.search.mode {
            let dragged = self.search_drag_items(ix);
            return (!dragged.is_empty() && dragged.iter().all(|(_, is_dir)| *is_dir))
                .then(|| dragged.into_iter().map(|(p, _)| p).collect());
        }
        let (model, view) = (self.model.as_ref()?, self.view()?);
        let at = view.get(ix)?;
        let dragged: Vec<&arke_core::Entry> = if self.selection.contains(&at.name) {
            view.iter()
                .filter(|e| self.selection.contains(&e.name))
                .collect()
        } else {
            vec![at]
        };
        dragged
            .iter()
            .all(|e| e.is_dir_like())
            .then(|| dragged.iter().map(|e| model.path.join(&*e.name)).collect())
    }

    /// What to build the drag image from for item `ix`, the one under the cursor.
    fn drag_image_job(
        &mut self,
        ix: usize,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<DragImageJob> {
        let (path, is_dir) = self.path_at(ix)?;
        let signal = theme::signal();
        let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        let mut job = DragImageJob {
            request: DragImageRequest {
                path,
                is_dir,
                own_icon: false,
                count,
                badge: [channel(signal.r), channel(signal.g), channel(signal.b)],
            },
            ready: None,
            decode: false,
        };
        // Thumbnails and per-file icons only on local disks, like the list. Elsewhere use type
        // icons without reading the file.
        let entry = (!self.search.mode)
            .then(|| self.view().and_then(|v| v.get(ix).cloned()))
            .flatten();
        let dir = job.request.path.parent().map(Path::to_path_buf);
        if let (Some(entry), Some(dir)) = (entry, dir)
            && self.media_ok(&dir, cx)
        {
            job.request.own_icon = wants_system_icon(&entry);
            // The row's name may be a nested tree path: key on the dragged file itself.
            job.ready = MediaKey::at(job.request.path.clone(), &entry, Some(THUMBNAIL_SIZE))
                .and_then(|key| self.media.read(cx).get_or_nearby(&key))
                .and_then(|image| thumbnail_of(&image));
            job.decode = job.ready.is_none() && can_thumbnail(&entry);
        }
        Some(job)
    }

    fn drag_kind(&self, ix: usize) -> FileKind {
        if self.search.mode {
            return self.search_hit(Some(ix)).map_or(FileKind::Other, |hit| {
                arke_core::filetype::file_kind(&hit.entry)
            });
        }
        self.view()
            .and_then(|v| v.get(ix).map(arke_core::filetype::file_kind))
            .unwrap_or(FileKind::Other)
    }

    /// Starts `program` with the `files` dropped on it, in the background (#458); a failure is
    /// told.
    pub(crate) fn run_with_dropped(
        &self,
        program: PathBuf,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        log::info!("{} files dropped on {}", files.len(), program.display());
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("drop-on-program", move || {
            if let Err(error) = shell.run_with_files(&program, &files) {
                log::warn!("starting {} with dropped files: {error}", program.display());
                let name = program_name(&program);
                let _ = tx.send(super::AppEvent::Notice(Err(t!(
                    "error.open_failed",
                    name = name,
                    error = error
                )
                .into_owned())));
            }
        });
        cx.notify();
    }

    /// Copies or moves to `dest`, skipping drops into the source folder or into the dragged folder
    /// itself.
    pub(crate) fn transfer_paths(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        cx: &mut Context<Self>,
    ) {
        // Not highlighted as a target, so no message either. A copy into the folder the items
        // are in already is what the drop menu offers there (#667): Windows names the copies.
        if !useful_drop(&sources, &dest) && (is_move || !already_in(&sources, &dest)) {
            return;
        }
        self.run_transfer(sources, dest, is_move, cx);
    }
}

/// Tests: lets `dragged` go on `target` (showing the folder `dest`), as letting go on such a
/// place does, with the keys the window has.
#[cfg(test)]
pub(crate) fn drop_for_test(
    dragged: &DraggedFiles,
    target: Target,
    dest: Option<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(drag) = FileDrag::files(dragged, cx) else {
        return;
    };
    let decision = drag.decide(target, Zone::Middle, dest.as_deref(), window, cx);
    if !decision.accepts {
        return;
    }
    if let Some(runner) = dragged.source.upgrade() {
        apply(drag, decision, dest, &runner, None, window, cx);
    }
}

/// Tests: what letting `dragged` go on `target` (showing the folder `dest`) would do.
#[cfg(test)]
pub(crate) fn decide_for_test(
    dragged: &DraggedFiles,
    target: Target,
    dest: Option<&Path>,
    window: &Window,
    cx: &App,
) -> Option<DropDecision> {
    FileDrag::files(dragged, cx).map(|drag| drag.decide(target, Zone::Middle, dest, window, cx))
}

#[cfg(test)]
impl Explorer {
    pub(crate) fn on_row_mouse_down_for_test(
        &mut self,
        ix: usize,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_row_mouse_down(ix, event, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_follows_the_drop_for_drags_windows_carries() {
        // From another program, or Arke's own files handed to Windows (#1259).
        assert!(shows_ole_effect(true, false));
        assert!(shows_ole_effect(false, true));
        // An ordinary drag inside the window has Arke's own cursor and no OLE loop to tell.
        assert!(!shows_ole_effect(false, false));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_volume_is_a_drive_a_share_or_a_server() {
        assert_eq!(volume(Path::new(r"C:\a\x.txt")).as_deref(), Some("c:"));
        assert_eq!(
            volume(Path::new(r"c:\B")),
            volume(Path::new(r"C:\b")),
            "drive letter case doesn't matter"
        );
        assert_ne!(volume(Path::new(r"C:\a")), volume(Path::new(r"D:\a")));
        assert_eq!(
            volume(Path::new("sftp://u@h/a/x.txt")),
            volume(Path::new("sftp://u@h/b"))
        );
        assert_ne!(
            volume(Path::new("sftp://u@h/a")),
            volume(Path::new("sftp://u@other/a"))
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn items_on_several_volumes_have_none_in_common() {
        let one = [PathBuf::from(r"C:\a\x"), PathBuf::from(r"c:\b\y")];
        assert_eq!(common_volume(&one).as_deref(), Some("c:"));
        let two = [PathBuf::from(r"C:\a\x"), PathBuf::from(r"D:\b\y")];
        assert_eq!(common_volume(&two), None);
        assert_eq!(common_volume(&[]), None);
    }

    /// Without drive letters a volume is the mount point: folders on one file system share it, so
    /// a drag between them moves, and `/proc` is a file system of its own on every Linux.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_volume_is_the_mount_point_on_linux() {
        assert_eq!(
            volume(Path::new("/proc/self/status")).as_deref(),
            Some("/proc")
        );
        let one = [PathBuf::from("/proc/self"), PathBuf::from("/proc/1")];
        assert_eq!(common_volume(&one).as_deref(), Some("/proc"));
        assert!(volume(Path::new("/etc")).is_some());
        assert_ne!(volume(Path::new("/etc")), volume(Path::new("/proc")));
        assert_eq!(volume(Path::new("relative/name")), None);
        assert_eq!(
            volume(Path::new("sftp://u@h/a/x.txt")),
            volume(Path::new("sftp://u@h/b"))
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn the_kind_of_a_folder_comes_from_its_path() {
        assert_eq!(dest_kind(Path::new(r"C:\a")), DestKind::Local);
        assert_eq!(dest_kind(Path::new(r"\\nas\share\a")), DestKind::Unc);
        assert_eq!(dest_kind(Path::new("sftp://u@h/a")), DestKind::Remote);
        assert_eq!(
            dest_kind(Path::new("mtp://phone/Internal")),
            DestKind::Phone
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn programs_scripts_and_shortcuts_open_dropped_files() {
        for name in [
            "app.exe",
            "Build.BAT",
            "run.cmd",
            "Editor.lnk",
            r"sub\tool.EXE",
        ] {
            assert!(runs_dropped_files(name), "{name}");
        }
        for name in ["notes.txt", "script.ps1", "exe", "archive.zip"] {
            assert!(!runs_dropped_files(name), "{name}");
        }
        assert_eq!(program_name(Path::new(r"C:\a\Editor.lnk")), "Editor");
        assert_eq!(program_name(Path::new(r"C:\a\app.exe")), "app.exe");
    }

    #[test]
    fn a_drag_scrolls_only_near_the_edges() {
        let scroll = gpui::ScrollHandle::new();
        // Never laid out: no bounds, so nowhere in a band.
        assert_eq!(
            edge_step(
                &scroll,
                ScrollAxis::Vertical,
                gpui::point(gpui::px(5.), gpui::px(5.))
            ),
            0.
        );
    }

    #[test]
    fn only_thin_bands_at_the_edges_add() {
        // A row 30 high at 100, with 6-pixel bands.
        assert_eq!(edge_zone(100., 130., 103., 6.), Zone::EdgeBefore);
        assert_eq!(edge_zone(100., 130., 115., 6.), Zone::Middle);
        assert_eq!(edge_zone(100., 130., 127., 6.), Zone::EdgeAfter);
        // Too small for two bands and a middle: all middle.
        assert_eq!(edge_zone(100., 110., 101., 6.), Zone::Middle);
    }

    #[test]
    fn a_useless_drop_is_into_the_same_folder_or_into_itself() {
        let d = Path::new("d");
        let target = d.join("target");
        let src = [d.join("a.txt")];
        assert!(!useful_drop(&src, d));
        assert!(useful_drop(&src, &target));
        let folder = [target.clone()];
        assert!(!useful_drop(&folder, &target.join("sub")));
        assert!(!useful_drop(&[], Path::new("e")));
        // Where they are already, a copy or shortcuts still do something (#667).
        assert!(already_in(&src, d));
        assert!(!already_in(&src, &target));
        assert!(!already_in(&folder, &target.join("sub")));
        assert!(!already_in(&[], Path::new("e")));
    }

    #[test]
    fn a_shelf_drag_goes_out_as_a_copy_or_shortcuts_unless_shift() {
        let out = |shelf: bool, shift: bool| {
            PendingDragOut {
                paths: Vec::new(),
                remote: None,
                image: None,
                shelf,
                recycled: None,
                id: 0,
            }
            .offers(Modifiers {
                shift,
                ..Modifiers::default()
            })
        };
        assert_eq!(out(false, false), Some(Allowed::ALL));
        assert_eq!(
            out(true, false),
            Some(Allowed {
                copy: true,
                moves: false,
                links: true,
            })
        );
        assert_eq!(out(true, true), Some(Allowed::ALL));
    }
}
