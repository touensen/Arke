// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The folder trees under This PC, Network and the favorites list: their rows, the
//! subfolders listed on a background thread, and the tree following the current folder
//! (#241).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::archive_path::{holding_file, in_archive};
use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels,
    SharedString, div, prelude::*, relative, svg,
};

use super::sections::{section_id, section_rule};
use super::tree_run::{Run, RunRows, child_index, pitch};
use super::{FileDropTarget as _, Sidebar, SidebarAction, SidebarEvent, display_name, place_icon};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::drop_policy::Role;
use crate::explorer::{DropPlace, file_icon, kind_icon, path_icon};
use crate::folder_icon::folder_icon;
use crate::place_names::{remote_label, share_label};
use crate::settings::{SettingsStore, SidebarSection};
use crate::shell::{KnownFolder, Place, PlaceKind};
use crate::theme;
use crate::workspace::sidebar_keys::{Expand, NavRow};
use crate::workspace::{Tooltip, TooltipBelowExt as _, Workspace};

/// One tree indent level.
fn tree_indent() -> gpui::Pixels {
    crate::theme::scaled_px(16.)
}
/// Drive usage bar: a hairline under the label, inside the row (a drive's row is a little taller,
/// so the bar doesn't sit against the next row's label).
fn usage_bar_h() -> gpui::Pixels {
    crate::theme::scaled_px(2.)
}

/// What a row draws beside its name, apart from its indent: the padding at both ends, the chevron,
/// the icon and the gaps between them.
fn row_chrome() -> Pixels {
    theme::s_4() * 4. + theme::s_20() + theme::icon() + theme::s_8()
}

/// How much taller a drive's row is than a folder's: room for the usage bar under its name.
fn drive_row_extra() -> gpui::Pixels {
    theme::s_6()
}

/// What a tree row shows before its name.
pub(super) enum TreeIcon {
    /// A folder, in its colors.
    Folder,
    /// A place's glyph (a drive, a known folder, a network place), in the muted text color.
    Place(Icon),
    /// The folder's own icon from its desktop.ini (#274), in its own colors: a favorite's row
    /// shows it as its tile does (#1162).
    Custom(Arc<gpui::RenderImage>),
}

impl From<Option<Icon>> for TreeIcon {
    fn from(icon: Option<Icon>) -> Self {
        icon.map_or(Self::Folder, Self::Place)
    }
}

/// Free space shown on a drive row: the text on the right and the used share for the bar.
pub(super) struct DriveSpace {
    free: String,
    used: f32,
    /// Free and total bytes, for the row's tooltip.
    bytes: (u64, u64),
}

/// Subfolders of a tree node; `None` while listing.
type TreeChildren = Option<Rc<[PathBuf]>>;

/// The subfolders of a folder as listed.
#[derive(Default)]
struct Subfolders {
    dirs: Vec<PathBuf>,
    /// Which of them were looked into for subfolders of their own, and the ones without any. The
    /// others are looked into once their rows come near the view (`Workspace::check_leaves`).
    checked: Range<usize>,
    leaves: Vec<PathBuf>,
    /// They are on a local disk: only there are subfolders looked into, as it can be slow
    /// elsewhere.
    local: bool,
}

/// Which subfolders to look into while a folder is listed, before its rows show: as many as can
/// be in view at once.
#[derive(Clone, Default)]
struct FirstLook {
    rows: usize,
    /// The current folder, which the tree is opening to: its row is scrolled to, so the ones
    /// around it are looked into.
    toward: Option<PathBuf>,
}

impl FirstLook {
    fn of(&self, dir: &Path, dirs: &[PathBuf]) -> Range<usize> {
        let toward = self.toward.as_deref();
        let next = toward.and_then(|to| to.ancestors().find(|up| up.parent() == Some(dir)));
        let (start, end) = match next.and_then(|next| child_index(dirs, next)) {
            Some(at) => (at.saturating_sub(self.rows), at + self.rows),
            None => (0, self.rows),
        };
        start..end.min(dirs.len())
    }
}

/// Why a mapped drive couldn't be connected, and what helps ([`arke_core::net::describe`]).
type Refused = (String, arke_core::net::FailKind);

/// What the file list hides, read from the settings: the hidden attribute and dot names unless
/// "Show hidden items" is on, and protected system items unless they are shown. The tree lists
/// by the same function ([`arke_core::Entry::concealed_with`]), so it follows the setting (#1570).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Hiding {
    show_hidden: bool,
    dot_hidden: bool,
    show_protected: bool,
}

impl Hiding {
    fn of(settings: &crate::settings::Settings) -> Self {
        Self {
            show_hidden: settings.show_hidden,
            dot_hidden: settings.hide_dotfiles,
            show_protected: settings.show_protected,
        }
    }

    fn conceals(self, entry: &arke_core::Entry) -> bool {
        entry.concealed_with(self.show_hidden, self.dot_hidden, self.show_protected)
    }
}

/// The sidebar's folder trees: which folders are open under the favorites list and under This
/// PC and Network, the subfolders listed so far, and the node just toggled. Only this module
/// reads or changes it; tests read it through its methods.
#[derive(Default)]
pub(crate) struct Tree {
    /// Folders open under This PC and Network.
    open: HashSet<PathBuf>,
    /// The folders opened under the favorites list (#424): the same folder under This PC opens on
    /// its own, and following the current folder never touches these.
    fav_open: HashSet<PathBuf>,
    /// The node just expanded or collapsed: its chevron turns and its children fade in.
    cue: (Option<PathBuf>, crate::motion::Cue),
    /// `cue` is a row under the favorites list, not the same folder under This PC.
    cue_fav: bool,
    children: HashMap<PathBuf, TreeChildren>,
    /// Folders a background check found to have no subfolders (no chevron in the tree).
    leaf: HashSet<PathBuf>,
    /// The folders listed on a local disk: whether their subfolders have any is looked into.
    local: HashSet<PathBuf>,
    /// The subfolders of those that were looked into since the folder was listed.
    checked: HashSet<PathBuf>,
    /// Subfolders to look into: their rows came near the view.
    to_check: RefCell<Vec<PathBuf>>,
    /// Some are being looked into; and rows that came near the view meanwhile ask again after.
    checking: bool,
    ask_again: Cell<bool>,
    /// Where the rows looked for (`Sidebar::pinned_children`) are among the subfolders listed,
    /// until a list changes.
    places: RefCell<HashMap<PathBuf, Option<usize>>>,
    /// The hiding rules the lists above were made under.
    hiding: Hiding,
    /// The pinned folders last checked for subfolders (#1585), and the rules they were checked
    /// under.
    pins_checked: Option<(Vec<PathBuf>, Hiding)>,
}

impl Tree {
    /// The folders open in the tree under the favorites list (`favorite`) or under This PC and
    /// Network (#424).
    const fn open_in(&self, favorite: bool) -> &HashSet<PathBuf> {
        if favorite { &self.fav_open } else { &self.open }
    }

    /// Whether `path` is open in the tree under the favorites list (`favorite`) or under This PC.
    pub(crate) fn is_open(&self, path: &Path, favorite: bool) -> bool {
        self.open_in(favorite).contains(path)
    }

    /// All folders currently expanded under This PC, Network, or Favorites.
    pub(super) fn open_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.open.union(&self.fav_open).cloned().collect();
        dirs.sort();
        dirs
    }

    /// Test helper: marks `dir` open with the listed subfolders `children`.
    #[cfg(test)]
    pub(super) fn open_for_test(&mut self, dir: &Path, children: Vec<PathBuf>) {
        self.open.insert(dir.to_path_buf());
        self.children.insert(dir.to_path_buf(), Some(children.into()));
    }

    /// The subfolders listed for `path`: `None` if it was never listed, `Some(None)` while it is.
    pub(crate) fn children(&self, path: &Path) -> Option<&TreeChildren> {
        self.children.get(path)
    }

    /// A background check found that `path` has no subfolders.
    pub(crate) fn is_leaf(&self, path: &Path) -> bool {
        self.leaf.contains(path)
    }

    /// The row's cue, if `path` in the tree under the favorites (`favorite`) or This PC was just
    /// toggled.
    fn cue_of(&self, path: &Path, favorite: bool) -> Option<&crate::motion::Cue> {
        (self.cue.0.as_deref() == Some(path) && self.cue_fav == favorite).then_some(&self.cue.1)
    }

    /// Opens or closes `path` in the tree under the favorites (`favorite`) or This PC, and cues
    /// its row. Returns whether it is open now; then it is marked as being listed, keeping what
    /// was listed before.
    fn toggle(&mut self, path: &Path, favorite: bool) -> bool {
        self.cue.0 = Some(path.to_path_buf());
        self.cue_fav = favorite;
        self.cue.1.fire();
        let open = if favorite {
            &mut self.fav_open
        } else {
            &mut self.open
        };
        if open.remove(path) {
            return false;
        }
        open.insert(path.to_path_buf());
        // Relisted on every expand since the folder may have changed; the old result shows
        // meanwhile.
        self.children.entry(path.to_path_buf()).or_insert(None);
        true
    }

    /// Opens `dir` under This PC for following the current folder. Following only opens: what it
    /// opened stays open until the user closes it, whatever folder is current next.
    fn follow_open(&mut self, dir: &Path) {
        self.open.insert(dir.to_path_buf());
    }

    /// Whether `dir` must be listed to show `next` under it; if so it is marked as being listed.
    /// Listed before with `next` there, nothing needs reading.
    fn wants_listing(&mut self, dir: &Path, next: &Path) -> bool {
        let listed =
            matches!(self.children.get(dir), Some(Some(list)) if list.iter().any(|d| d == next));
        if !listed {
            self.children.entry(dir.to_path_buf()).or_insert(None);
        }
        !listed
    }

    /// `dir`'s subfolders arrived. What was known of the ones not looked into yet stays until they
    /// are, so listing a folder again doesn't make their chevrons come and go. Previously listed
    /// children that are no longer present are pruned from open subtrees as well.
    fn listed(&mut self, dir: PathBuf, listed: Subfolders) {
        let Subfolders {
            dirs,
            checked,
            leaves,
            local,
        } = listed;
        let gone: Vec<PathBuf> = match self.children.get(&dir) {
            Some(Some(prev)) => {
                let keep: HashSet<&Path> = dirs.iter().map(PathBuf::as_path).collect();
                prev.iter()
                    .filter(|p| !keep.contains(p.as_path()))
                    .cloned()
                    .collect()
            }
            _ => Vec::new(),
        };
        if !gone.is_empty() {
            let gone_refs: HashSet<&Path> = gone.iter().map(PathBuf::as_path).collect();
            self.forget_all(&gone_refs);
        }
        self.checked.retain(|p| p.parent() != Some(&*dir));
        if local {
            self.local.insert(dir.clone());
        } else {
            self.local.remove(&dir);
            self.leaf.retain(|p| p.parent() != Some(&*dir));
        }
        for child in &dirs[checked] {
            self.leaf.remove(child);
            self.checked.insert(child.clone());
        }
        self.leaf.extend(leaves);
        self.children.insert(dir, Some(dirs.into()));
        self.places.get_mut().clear();
    }

    /// The rows of these subfolders of `dir` are near the view: the ones not looked into yet are
    /// to be. Returns whether they are the first to ask, so that someone sees to it.
    fn ask_leaves(&self, dir: &Path, near: &[PathBuf]) -> bool {
        if !self.local.contains(dir) {
            return false;
        }
        let mut unknown = (near.iter())
            .filter(|p| !self.checked.contains(*p))
            .cloned()
            .peekable();
        if unknown.peek().is_none() {
            return false;
        }
        if self.checking {
            self.ask_again.set(true);
            return false;
        }
        let mut asked = self.to_check.borrow_mut();
        let first = asked.is_empty();
        asked.extend(unknown);
        first
    }

    /// The subfolders asked about, which count as looked into from now on; `None` while others
    /// are, or when there are none.
    fn take_asked(&mut self) -> Option<Vec<PathBuf>> {
        if self.checking || self.to_check.get_mut().is_empty() {
            return None;
        }
        let mut asked = std::mem::take(self.to_check.get_mut());
        asked.retain(|p| self.checked.insert(p.clone()));
        self.checking = !asked.is_empty();
        self.checking.then_some(asked)
    }

    /// The subfolders taken last were looked into. Returns whether rows came near the view
    /// meanwhile, which ask again as they are drawn.
    fn asked_done(&mut self) -> bool {
        self.checking = false;
        self.ask_again.take()
    }

    /// Where `child` is among the subfolders `list` of its folder.
    fn place_among(&self, list: &[PathBuf], child: &Path) -> Option<usize> {
        if let Some(at) = self.places.borrow().get(child) {
            return *at;
        }
        let at = child_index(list, child);
        self.places.borrow_mut().insert(child.to_path_buf(), at);
        at
    }

    /// `dir` couldn't be listed, as its drive couldn't be connected: it closes, and is listed anew
    /// the next time it opens.
    fn unlisted(&mut self, dir: &Path) {
        self.open.remove(dir);
        self.fav_open.remove(dir);
        self.children.remove(dir);
        self.places.get_mut().clear();
    }

    /// The pinned folders `pins` are to be checked for subfolders under `hiding`; false when they
    /// were checked already.
    fn wants_pin_check(&mut self, pins: &[PathBuf], hiding: Hiding) -> bool {
        let same = self
            .pins_checked
            .as_ref()
            .is_some_and(|(have, rules)| have == pins && *rules == hiding);
        if !same {
            self.pins_checked = Some((pins.to_vec(), hiding));
        }
        !same
    }

    /// What a check of folders found: each with no subfolders (`true`) or with some. Returns
    /// whether that is news.
    fn leaves_found(&mut self, found: Vec<(PathBuf, bool)>) -> bool {
        let mut news = false;
        for (path, leaf) in found {
            news |= if leaf {
                self.leaf.insert(path)
            } else {
                self.leaf.remove(&path)
            };
        }
        news
    }

    /// The rules the file list hides items by are `now`: what was listed and checked under the
    /// old ones is out of date. The folders open are listed again (the old lists show meanwhile),
    /// returned; the others are forgotten and listed when expanded. `None` when nothing changed.
    fn rehide(&mut self, now: Hiding) -> Option<Vec<PathBuf>> {
        if self.hiding == now {
            return None;
        }
        self.hiding = now;
        self.leaf.clear();
        self.checked.clear();
        self.to_check.get_mut().clear();
        self.places.get_mut().clear();
        let open: Vec<PathBuf> = self.open.union(&self.fav_open).cloned().collect();
        self.children
            .retain(|path, _| self.open.contains(path) || self.fav_open.contains(path));
        Some(open)
    }

    /// `from` is named `to` now: what is open, listed or known to have no subfolders there, it and
    /// what is under it, is so under the new name. The old one is [forgotten](Self::forget) next.
    fn renamed(&mut self, from: &Path, to: &Path) {
        let now = |path: &Path| {
            let rest = path.strip_prefix(from).ok()?;
            Some(if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                arke_core::site::canonical(to.join(rest))
            })
        };
        for paths in [
            &mut self.open,
            &mut self.fav_open,
            &mut self.leaf,
            &mut self.local,
            &mut self.checked,
        ] {
            let moved: Vec<PathBuf> = paths.iter().filter_map(|p| now(p)).collect();
            paths.extend(moved);
        }
        let moved: Vec<(PathBuf, TreeChildren)> = self
            .children
            .iter()
            .filter_map(|(dir, listed)| {
                let listed = listed
                    .as_ref()
                    .map(|dirs| dirs.iter().map(|d| now(d).unwrap_or_default()).collect());
                Some((now(dir)?, listed))
            })
            .collect();
        self.children.extend(moved);
        self.places.get_mut().clear();
    }

    /// `path` is gone (deleted, or moved or renamed away): [`Self::forget_all`] for it alone.
    #[cfg(test)]
    fn forget(&mut self, path: &Path) -> bool {
        self.forget_all(&HashSet::from([path]))
    }

    /// Each of `gone` is gone (deleted, or moved or renamed away): it leaves its parent's
    /// subfolders, and nothing is remembered of it or of what was under it. Returns whether the
    /// tree changed. An operation can take 20,000 files away: forgotten one by one, each would
    /// walk everything the tree remembers, so each remembered path is looked up once instead, with
    /// the folders above it, in the set of what is gone.
    fn forget_all(&mut self, gone: &HashSet<&Path>) -> bool {
        if gone.is_empty() {
            return false;
        }
        let under = |p: &Path| p.ancestors().any(|up| gone.contains(up));
        let mut changed = false;
        for list in self.children.values_mut().flatten() {
            if list.iter().any(|d| gone.contains(d.as_path())) {
                *list = list
                    .iter()
                    .filter(|d| !gone.contains(d.as_path()))
                    .cloned()
                    .collect();
                changed = true;
            }
        }
        let before = self.open.len() + self.fav_open.len() + self.children.len() + self.leaf.len();
        self.open.retain(|p| !under(p));
        self.fav_open.retain(|p| !under(p));
        self.children.retain(|p, _| !under(p));
        self.leaf.retain(|p| !under(p));
        self.local.retain(|p| !under(p));
        self.checked.retain(|p| !under(p));
        self.places.get_mut().clear();
        if self.cue.0.as_deref().is_some_and(under) {
            self.cue.0 = None;
        }
        changed
            || before
                != self.open.len() + self.fav_open.len() + self.children.len() + self.leaf.len()
    }

    /// The folders `new` appeared in `dir`: they join the subfolders listed for `dir`, in the
    /// tree's order, and `dir` gets its chevron if it had none. Returns whether the tree changed.
    /// All at once: an operation can make 10,000 folders, and each time the list is made anew.
    fn appeared(&mut self, dir: &Path, new: Vec<PathBuf>) -> bool {
        let mut changed = self.leaf.remove(dir);
        let Some(Some(list)) = self.children.get_mut(dir) else {
            return changed;
        };
        let known: HashSet<&Path> = list.iter().map(PathBuf::as_path).collect();
        // Where each goes, by its name.
        let mut new: Vec<(usize, String, PathBuf)> = new
            .into_iter()
            .filter(|path| !known.contains(path.as_path()))
            .map(|path| {
                let name = child_name(&path);
                let at = list
                    .partition_point(|d| arke_core::sort::text_cmp(&child_name(d), &name).is_le());
                (at, name, path)
            })
            .collect();
        new.sort_by(|a, b| (a.0.cmp(&b.0)).then_with(|| arke_core::sort::text_cmp(&a.1, &b.1)));
        new.dedup_by(|a, b| a.2 == b.2);
        if !new.is_empty() {
            let mut next = Vec::with_capacity(list.len() + new.len());
            let mut from = 0;
            for (at, _, path) in new {
                next.extend_from_slice(&list[from..at]);
                next.push(path);
                from = at;
            }
            next.extend_from_slice(&list[from..]);
            *list = next.into();
            self.places.get_mut().clear();
            changed = true;
        }
        changed
    }
}

impl Sidebar {
    /// The whole `label` for the tooltip of a row that cuts it off (#1672), `None` for a name
    /// that fits. `indent`: how far the row is indented. Measured as the tiles' names are, in the
    /// width the places list had last frame, so it costs one line's measure per row, not a layout.
    fn cut_off_tip(&self, label: &str, indent: Pixels, cx: &App) -> Option<SharedString> {
        // In a group's frame it is that much narrower.
        let frame = if self.keys.nest.get() > 0 {
            super::groups::frame_inset() * 2.
        } else {
            Pixels::ZERO
        };
        let room = self.places_width() - frame - indent - row_chrome();
        cut_off(label, gpui::FontWeight::NORMAL, room, cx)
    }

    /// A folder row's icon, its own if it has one. The sidebar draws the active pane's icons, so
    /// without a pane it has only the plain one.
    fn tree_folder_icon(&self, path: Rc<Path>, cx: &App) -> AnyElement {
        match &self.props.view {
            Some(view) => folder_icon(&view.read(cx).media, path, theme::icon()).into_any_element(),
            None => kind_icon(FileKind::Folder, theme::icon()),
        }
    }

    /// Expands or collapses a folder of the tree under the favorites (`favorite`) or under This
    /// PC. Returns whether it opened without its subfolders listed yet.
    pub(super) fn toggle_folder(&mut self, path: &Path, favorite: bool) -> bool {
        self.tree.toggle(path, favorite)
    }

    /// These folders are gone and these have appeared (`new`, each with its parent's path
    /// listed): the tree drops and adds their nodes without reading anything. A folder that was
    /// open or under the keyboard cursor is forgotten with what was under it, and the cursor
    /// moves to its parent's row (#914). Returns whether anything changed.
    pub(crate) fn folders_changed(&mut self, gone: &[PathBuf], new: &[PathBuf]) -> bool {
        let gone: HashSet<&Path> = gone.iter().map(PathBuf::as_path).collect();
        let mut changed = false;
        if self.tree.forget_all(&gone) {
            changed = true;
        }
        self.cursor_leaves(&gone);
        let mut added: HashMap<&Path, Vec<PathBuf>> = HashMap::new();
        for path in new {
            if let Some(parent) = path.parent() {
                added.entry(parent).or_default().push(path.clone());
            }
        }
        for (parent, new) in added {
            changed |= self.tree.appeared(parent, new);
        }
        changed
    }

    /// The keyboard cursor was on a tree row of a folder in `gone` or under one: it goes to the
    /// row of the parent of the topmost such folder, or nowhere for a favorite on the list's top
    /// level.
    fn cursor_leaves(&self, gone: &HashSet<&Path>) {
        let mut cursor = self.keys.cursor.borrow_mut();
        let Some((favorite, depth, at)) = cursor.as_deref().and_then(parse_tree_key) else {
            return;
        };
        let Some(gone) = at.ancestors().filter(|up| gone.contains(up)).last() else {
            return;
        };
        let below = at.components().count() - gone.components().count();
        *cursor = depth
            .checked_sub(below + 1)
            .zip(gone.parent())
            .map(|(depth, parent)| tree_key(favorite, depth, parent));
    }

    /// Opens the tree under This PC down to `here`; nothing is closed, so what an earlier folder
    /// opened stays open until the user closes it. `off` says following is off, or the section that lists the folder
    /// (This PC, or Network for a mapped drive) is collapsed or hidden. Returns the
    /// folders on the way still to be listed, in order, or `None` when nothing changed: following
    /// is off, or `here` was followed already with as many places. A favorite that is the current
    /// folder is followed too (#1486); it is the one marked, not its row under This PC.
    pub(super) fn follow(
        &mut self,
        here: PathBuf,
        places: &[Place],
        off: bool,
    ) -> Option<Vec<PathBuf>> {
        // Followed again when This PC's places change too: they load after the first frame.
        let key = (here.clone(), this_pc_count(places));
        // Turned off (#299), the tree is the user's alone.
        if off || self.followed.as_ref() == Some(&key) {
            return None;
        }
        self.followed = Some(key);
        if let Some(cancel) = self.follow_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let chain = follow_chain(places, &here);
        let mut to_list = Vec::new();
        for (ix, dir) in chain.iter().enumerate() {
            self.tree.follow_open(dir);
            let next = chain.get(ix + 1).unwrap_or(&here);
            if self.tree.wants_listing(dir, next) {
                to_list.push(dir.clone());
            }
        }
        // The sidebar scrolls to the folder's row under This PC (#424): following never opens a
        // favorite's own row, so this is where the folder is. A favorite that is the folder has
        // no row marked there, so nothing scrolls and the favorite stays in view (#1486).
        self.reveal.set(to_list.is_empty());
        Some(to_list)
    }

    /// An expandable folder; renders subfolders recursively when open. `favorite`: the row is a
    /// favorite's (in the list under the tiles), so its menu and "Rename" are the favorite's.
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "a tree row needs its place, depth and state, and draws its children"
    )]
    pub(super) fn render_tree(
        &self,
        path: &Path,
        label: String,
        space: Option<DriveSpace>,
        icon: TreeIcon,
        depth: usize,
        parent: Option<&SharedString>,
        current: Option<&Path>,
        favorite: bool,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let expanded = self.tree.is_open(path, favorite);
        // Just toggled: animate the chevron and the rows that appear.
        let cue = self
            .tree
            .cue_of(path, favorite)
            .filter(|cue| cue.live_at(std::time::Instant::now()))
            .map(crate::motion::Cue::serial);
        let here = current == Some(path);
        if here && !favorite {
            // Where the current folder's row is, for scrolling it into view (#241).
            self.here_row.set(Some((self.keys.part(), out.len())));
        }
        // Shared, not borrowed: the rows under it are drawn with the window's context.
        let children = self.tree.children(path).cloned();
        // No chevron when the node was listed with no children, or a background check found no subfolders,
        // so users do not expand a folder only to find it empty.
        let leaf =
            matches!(&children, Some(Some(list)) if list.is_empty()) || self.tree.is_leaf(path);
        // An expanded folder can draw hundreds of rows on every frame: the row's handlers share
        // one copy of its path, and copy it again only when they fire.
        let shared: Rc<Path> = Rc::from(path);
        let open = Rc::clone(&shared);
        let tab_path = Rc::clone(&shared);
        let menu_path = Rc::clone(&shared);
        let renaming = if favorite && depth == 0 {
            self.favorite_rename_box(path)
        } else {
            self.place_rename_box(path)
        };
        // A drive: what the number on the right is, as File Explorer's navigation pane tells.
        let space_tip = space.as_ref().map(|s| s.bytes);
        let indent = tree_indent() * depth as f32;
        // A mapped drive that isn't connected (#1972): its icon has a cross, its name is dimmed, and
        // the words for it are in the tooltip and read out. Only a place can be one.
        let state = match icon {
            TreeIcon::Place(_) => crate::drive_looks::state_text(path),
            TreeIcon::Folder | TreeIcon::Custom(_) => None,
        };
        let unconnected = state.is_some();
        let spoken = || crate::a11y::item_label(&label, state.as_slice());
        // A name the row cuts off shows whole on hover (#1672); a drive's row has its space there,
        // and a name being typed is covered by the box.
        let cut_tip = if space.is_some() || renaming.is_some() {
            None
        } else if unconnected {
            Some(SharedString::from(spoken()))
        } else {
            self.cut_off_tip(&label, indent, cx)
        };
        let key = tree_key(favorite, depth, path);
        if !here
            && let Some(current) = current
            && current.starts_with(path)
        {
            // F6 lands here when the current folder's own row isn't shown.
            self.keys.note_ancestor(path.components().count(), &key);
        }
        // Under a group's title it is one deeper, though not indented for it.
        let level = depth + self.keys.nest.get();
        let row = div()
                .id(key.clone())
                .a11y_lazy(gpui::Role::TreeItem, spoken)
                .debug_selector(|| format!("sidebar {label}"))
                // Nesting level, from 0 as AccessKit counts it (UI Automation gets it plus one);
                // "selected" only on the current row.
                .aria_level(level)
                // Rows are drawn one after another; each is read as under its parent's row.
                .a11y_tree_row(expanded.then_some(&key), parent)
                .when(here, |d| d.aria_selected(true))
                .when(!leaf, |d| d.aria_expanded(expanded))
                .relative()
                .h(if space.is_some() {
                    theme::h_row_side() + drive_row_extra()
                } else {
                    theme::h_row_side()
                })
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .pl(indent + theme::s_4())
                .pr(theme::s_8())
                .rounded(theme::r_8())
                .cursor_pointer()
                .when(unconnected, |d| d.text_color(theme::text_subtle()))
                // Current location: neutral wash, drawn by the row once its highlight has
                // travelled here (#605).
                .when(here, |d| {
                    let glide = &self.places_glide;
                    d.when(!glide.moving(), |d| d.bg(theme::selection()))
                        .child(glide.mark(row_look()))
                })
                .when(!here, |d| d.hover(|s| s.bg(theme::wash())))
                .child(Self::tree_chevron(
                    Rc::clone(&shared),
                    depth,
                    favorite,
                    expanded,
                    leaf,
                    cue,
                    cx,
                ))
                .child(match icon {
                    TreeIcon::Place(icon) => {
                        crate::assets::place_visual(path, icon, theme::icon(), theme::text_muted())
                    }
                    TreeIcon::Folder => self.tree_folder_icon(Rc::clone(&shared), cx),
                    TreeIcon::Custom(image) => file_icon(image, theme::icon()),
                })
                .child(match renaming {
                    Some(input) => crate::place_names::rename_box(input),
                    None => tree_label(label, space).into_any_element(),
                })
                // A favorite's own row takes drops where it is drawn in the list
                // (`Self::pin_list_row`), which knows its place there.
                .when(!(favorite && depth == 0), |d| {
                    let place = DropPlace::folder(
                        Rc::clone(&shared),
                        Role::Tree { children: !leaf },
                        crate::spring::Target::Workspace(self.workspace.clone()),
                    )
                    .key(key.clone())
                    .favorites_tree(favorite);
                    d.with_file_drop(place, cx)
                })
                .on_click(cx.listener(move |_, e: &ClickEvent, _, cx| {
                    // Like File Explorer's navigation pane: the first click opens the folder,
                    // a double-click also expands or collapses it (#242). The clicks after the
                    // first don't open it again (that would reload it).
                    match e.click_count() {
                        0 | 1 => cx.emit(SidebarEvent::Open {
                            path: open.to_path_buf(),
                            modifiers: e.modifiers(),
                        }),
                        2 if !leaf && !e.modifiers().control => {
                            cx.emit(SidebarEvent::ToggleFolder {
                                path: open.to_path_buf(),
                                favorite,
                            });
                        }
                        _ => {}
                    }
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                        cx.emit(SidebarEvent::OpenMiddle {
                            path: tab_path.to_path_buf(),
                            modifiers: e.modifiers,
                        });
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                        // Taken here, as opening the menu took it: the press is this row's.
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::FolderMenu {
                            path: menu_path.to_path_buf(),
                            depth,
                            favorite,
                            position: e.position,
                        });
                    }),
                )
                .when_some(space_tip, |d, (free, total)| {
                    d.tooltip(move |window, cx| {
                        let text = t!(
                            "home.space",
                            free = arke_core::format::format_size(free),
                            total = arke_core::format::format_size(total)
                        );
                        Tooltip::view(text.into_owned(), window, cx)
                    })
                })
                .when_some(cut_tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)));
        // Only made while the keyboard is in the sidebar or a screen reader is attached.
        let at = shared;
        let row = self.nav_row(
            row,
            key.clone(),
            here,
            move || {
                let expands = (!leaf).then_some(expanded);
                tree_nav(at, (depth, level), favorite, expands)
            },
            self.workspace.clone(),
        );
        out.push(row.into_any_element());
        if !expanded {
            return;
        }
        let start = out.len();
        match children {
            Some(Some(list)) => {
                self.render_children(path, &list, depth + 1, &key, current, favorite, out, cx);
            }
            _ => out.push(loading_row(indent + tree_indent() + theme::s_32())),
        }
        // Just expanded: the new rows drop in under their parent.
        if let Some(cue) = self.tree.cue_of(path, favorite)
            && let Some(t) = self.cue_progress(cue)
        {
            let rows: Vec<AnyElement> = out.drain(start..).collect();
            out.extend(crate::motion::drop_in(rows, t));
        }
    }

    /// The rows of the subfolders `list` of the open folder `dir`: the ones something looks for as
    /// items of the list, and those between them as runs, of which only the rows in view are made
    /// (`tree_run`).
    #[expect(
        clippy::too_many_arguments,
        reason = "the rows need the place of the folder they are in"
    )]
    fn render_children(
        &self,
        dir: &Path,
        list: &Rc<[PathBuf]>,
        depth: usize,
        parent: &SharedString,
        current: Option<&Path>,
        favorite: bool,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let pinned = self.pinned_children(dir, list, depth, current, favorite);
        let mut from = 0;
        for at in pinned.into_iter().chain([list.len()]) {
            // One alone is an item like any other row.
            if at - from > 1 {
                out.push(self.render_run(list, from..at, depth, parent, favorite, cx));
                from = at;
            }
            for child in &list[from..(at + 1).min(list.len())] {
                self.ask_leaves(dir, std::slice::from_ref(child), cx);
                self.render_tree(
                    child,
                    child_name(child),
                    None,
                    TreeIcon::Folder,
                    depth,
                    Some(parent),
                    current,
                    favorite,
                    out,
                    cx,
                );
            }
            from = at + 1;
        }
    }

    /// Which of the subfolders `list` of `dir` are drawn as items of the list wherever they are,
    /// in order: the open ones (their subfolders are under them), the current folder or the one
    /// it is in, the row under the keyboard and the one being renamed.
    fn pinned_children(
        &self,
        dir: &Path,
        list: &[PathBuf],
        depth: usize,
        current: Option<&Path>,
        favorite: bool,
    ) -> Vec<usize> {
        let open = self.tree.open_in(favorite);
        let cursor = self.keys.focused.get().then(|| {
            let (fav, at, path) = parse_tree_key(self.keys.cursor.borrow().as_deref()?)?;
            ((fav, at) == (favorite, depth)).then_some(path)
        });
        let cursor = cursor.flatten();
        let renamed = self.place_rename.as_ref().map(|r| r.path.as_path());
        // Whichever is less to go through. A share isn't in its server as paths go.
        if list.len() <= open.len() || arke_core::net::share_server(dir).is_some() {
            return (list.iter().enumerate())
                .filter(|(_, child)| {
                    open.contains(*child)
                        || current.is_some_and(|c| c.starts_with(child))
                        || cursor.as_ref() == Some(*child)
                        || renamed == Some(child.as_path())
                })
                .map(|(ix, _)| ix)
                .collect();
        }
        let current = current
            .filter(|c| c.starts_with(dir))
            .and_then(|c| c.ancestors().find(|up| up.parent() == Some(dir)));
        let mut pinned: Vec<usize> = (open.iter().map(PathBuf::as_path))
            .chain(cursor.as_deref())
            .chain(renamed)
            .filter(|path| path.parent() == Some(dir))
            .chain(current)
            .filter_map(|path| self.tree.place_among(list, path))
            .collect();
        pinned.sort_unstable();
        pinned.dedup();
        pinned
    }

    /// The subfolders `range` of `list`, none of them open, as one item of the list.
    fn render_run(
        &self,
        list: &Rc<[PathBuf]>,
        range: Range<usize>,
        depth: usize,
        parent: &SharedString,
        favorite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nest = self.keys.nest.get();
        let run = Rc::new(Run {
            list: Rc::clone(list),
            range,
            depth,
            level: depth + nest,
            favorite,
            part: self.keys.part(),
            at: Cell::new(None),
        });
        self.keys.add_run(&run);
        let parent = parent.clone();
        let drawn = Rc::clone(&run);
        let make = cx.processor(move |this, rows: Range<usize>, _, cx| {
            this.run_rows(&drawn, &rows, nest, &parent, cx)
        });
        // A group is one item, whose rows aren't dimmed one by one.
        RunRows::new(run, nest == 0, make).into_any_element()
    }

    /// The rows `rows` of `run`, counted from its first, which are in view. Those up to as many
    /// before and after are about to be: whether they have subfolders is looked into too.
    fn run_rows(
        &self,
        run: &Run,
        rows: &Range<usize>,
        nest: usize,
        parent: &SharedString,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let children = &run.list[run.range.clone()];
        let around = rows.len();
        let near = rows.start.saturating_sub(around)..(rows.end + around).min(children.len());
        if let Some(dir) = children.first().and_then(|child| child.parent()) {
            self.ask_leaves(dir, &children[near], cx);
        }
        // Drawn after the rest of the sidebar: they are where the run is all the same.
        let part = self.keys.enter(run.part);
        let nested = self.keys.nest.replace(nest);
        let mut out = Vec::with_capacity(rows.len());
        for child in &children[rows.clone()] {
            self.render_tree(
                child,
                child_name(child),
                None,
                TreeIcon::Folder,
                run.depth,
                Some(parent),
                None,
                run.favorite,
                &mut out,
                cx,
            );
        }
        self.keys.nest.set(nested);
        self.keys.enter(part);
        out
    }

    /// The row with the key `key` in a run, drawn or not.
    pub(super) fn run_row(&self, key: &str) -> Option<NavRow> {
        let (run, ix) = self.keys.in_run(key)?;
        let path: Rc<Path> = Rc::from(run.list[ix].as_path());
        let expands = (!self.tree.is_leaf(&path)).then_some(false);
        Some(tree_nav(
            path,
            (run.depth, run.level),
            run.favorite,
            expands,
        ))
    }

    /// The rows of these subfolders of `dir` are near the view: whether they have subfolders of
    /// their own is looked into, right after this frame.
    fn ask_leaves(&self, dir: &Path, near: &[PathBuf], cx: &mut Context<Self>) {
        if !self.tree.ask_leaves(dir, near) {
            return;
        }
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            let _ = workspace.update(cx, Workspace::check_leaves);
        });
    }

    /// What to look into while a folder is listed: as many rows as the window has room for.
    /// `toward`: the folder the tree is opening to.
    fn first_look(&self, toward: Option<PathBuf>) -> FirstLook {
        let rows = (self.window_height.get() / pitch()).ceil().max(0.);
        FirstLook {
            rows: rows as usize,
            toward,
        }
    }

    /// A favorite that is a file (#348), a row of the list: its icon and its name, with the room of
    /// a chevron left empty so it lines up with the folders, as nothing is under it. A click (or
    /// Enter) opens it with its program (`Workspace::open_favorite_file`); its menu is a file's.
    pub(super) fn render_favorite_file(
        &self,
        path: &Path,
        label: String,
        own: Option<Arc<gpui::RenderImage>>,
        parent: Option<&SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let level = self.keys.nest.get();
        let key = tree_key(true, 0, path);
        let renaming = self.favorite_rename_box(path);
        let shared: Rc<Path> = Rc::from(path);
        let (open, middle, menu_path) =
            (Rc::clone(&shared), Rc::clone(&shared), Rc::clone(&shared));
        // A name the row cuts off shows whole on hover (#1672).
        let cut_tip = if renaming.is_none() {
            self.cut_off_tip(&label, Pixels::ZERO, cx)
        } else {
            None
        };
        let row = div()
            .id(key.clone())
            .a11y_lazy(gpui::Role::TreeItem, || label.clone())
            .debug_selector(|| format!("sidebar {label}"))
            .aria_level(level)
            .a11y_tree_row(None, parent)
            .relative()
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .pl(theme::s_4())
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .child(div().size(theme::s_20()).flex_none())
            .child(own.map_or_else(
                || path_icon(path, theme::icon()),
                |icon| file_icon(icon, theme::icon()),
            ))
            .child(match renaming {
                Some(input) => crate::place_names::rename_box(input),
                None => tree_label(label, None).into_any_element(),
            })
            .on_click(cx.listener(move |_, e: &ClickEvent, _, cx| {
                // One open per click, however many clicks: a double-click doesn't open it twice.
                if e.click_count() <= 1 {
                    cx.emit(SidebarEvent::Open {
                        path: open.to_path_buf(),
                        modifiers: e.modifiers(),
                    });
                }
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                    cx.emit(SidebarEvent::OpenMiddle {
                        path: middle.to_path_buf(),
                        modifiers: e.modifiers,
                    });
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(SidebarEvent::FolderMenu {
                        path: menu_path.to_path_buf(),
                        depth: 0,
                        favorite: true,
                        position: e.position,
                    });
                }),
            )
            .when_some(cut_tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)));
        let at = shared;
        self.nav_row(
            row,
            key,
            false,
            move || {
                let open = Rc::clone(&at);
                let menu = Rc::clone(&at);
                NavRow {
                    depth: level + 1,
                    expanded: None,
                    open: Rc::new(move |this, _, cx| {
                        this.open_favorite_file(&open, cx);
                    }),
                    expand: None,
                    menu: Some(Rc::new(move |this, cx| this.favorite_menu(&menu, cx))),
                    // Given its place in the list where the list is drawn (`SidebarKeys::set_pin`).
                    pin: None,
                    section: None,
                }
            },
            self.workspace.clone(),
        )
        .into_any_element()
    }

    /// Expand chevron: right when collapsed, down when expanded. `cue`: just toggled, so it turns.
    /// `path` is the row's own copy, shared with its other handlers.
    fn tree_chevron(
        path: Rc<Path>,
        depth: usize,
        favorite: bool,
        expanded: bool,
        leaf: bool,
        cue: Option<u64>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if expanded {
                0.25 * t
            } else {
                0.25 * (1. - t)
            }))
        };
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        let glyph = match cue {
            Some(serial) => glyph
                .with_animation(
                    ("chev-turn", serial),
                    // A control changing state in place.
                    crate::motion::fast(),
                    move |s, t| s.with_transformation(turn(t)),
                )
                .into_any_element(),
            None => glyph.with_transformation(turn(1.)).into_any_element(),
        };
        let id = format!(
            "{}chev-{depth}-{}",
            if favorite { "f" } else { "" },
            path.display()
        );
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .size(theme::s_20())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(theme::r_4())
            .when(!leaf, |d| {
                d.hover(|s| s.bg(theme::wash_strong()))
                    .child(glyph)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        cx.emit(SidebarEvent::ToggleFolder {
                            path: path.to_path_buf(),
                            favorite,
                        });
                    }))
            })
    }

    /// This PC: user folders and all drives, all expandable (network drives go under Network).
    /// Drawn straight into the places, so the current folder's row knows its index there.
    pub(super) fn render_this_pc(
        &self,
        places: &[Place],
        current: Option<&Path>,
        mapped: bool,
        items: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let marked = current.map(marked_in_tree);
        let current = marked.as_deref();
        self.render_places(places, |kind| in_this_pc(kind, mapped), current, items, cx);
    }

    /// The rows of the `places` that `belongs` lists in a section, in the order arranged (#1262),
    /// without the ones taken off the sidebar on their own (#670). While the layout editor is
    /// open those keep their place, faded, and each row notes where it is.
    fn render_places(
        &self,
        places: &[Place],
        belongs: impl Fn(PlaceKind) -> bool,
        current: Option<&Path>,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        use crate::layout::marks::{self, Mark};
        let editing = marks::on();
        let shown: Vec<(&Place, bool)> = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            crate::layout::places::arranged(places, settings)
                .into_iter()
                .filter(|p| belongs(p.kind))
                .map(|p| (p, settings.is_place_hidden(&p.path)))
                .filter(|(_, hidden)| editing || !hidden)
                .collect()
        };
        for (place, hidden) in shown {
            let row = out.len();
            self.render_device(place, current, out, cx);
            if !editing || row >= out.len() {
                continue;
            }
            let key = marks::place_key(&place.path);
            self.place_starts.borrow_mut().push((row, key));
            let el = std::mem::replace(&mut out[row], gpui::Empty.into_any_element());
            out[row] = marks::mark(gpui::div(), Mark::Place(key))
                .flex_none()
                .when(hidden, |d| d.opacity(0.4))
                .child(el)
                .into_any_element();
        }
    }

    /// Network section: header (with map drive button), network drives, and recently opened shares.
    /// Shares are not contacted until clicked. `rule`: it is right under the tabs.
    pub(super) fn render_network(
        &self,
        places: &[Place],
        current: Option<&Path>,
        collapsed: bool,
        rule: bool,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        if rule {
            out.push(section_rule(section_id(SidebarSection::Network).0));
        }
        out.push(
            self.section_header(
                SidebarSection::Network,
                collapsed,
                vec![map_drive_button(cx).into_any_element()],
                cx,
            )
            .into_any_element(),
        );
        // Collapsed to its heading; adding a location stays one click away.
        if collapsed {
            return;
        }
        let start = out.len();
        self.render_places(places, in_network_section, current, out, cx);
        let locations =
            crate::place_names::network_locations(SettingsStore::global(cx).read(cx), places);
        for (path, label) in locations {
            self.render_tree(
                &path,
                label,
                None,
                TreeIcon::Place(Icon::NetDrive),
                0,
                None,
                current,
                false,
                out,
                cx,
            );
        }
        self.drop_in(SidebarSection::Network, out, start);
    }

    fn render_device(
        &self,
        place: &Place,
        current: Option<&Path>,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let icon = place_icon(place.kind);
        let space = match place.kind {
            // A finished disc is always full, which is no news.
            PlaceKind::Drive { space, .. } => crate::drive_looks::shown_space(&place.path, space)
                .filter(|&(free, total)| {
                    total > 0 && !(free == 0 && crate::drive_looks::kind(&place.path).is_disc())
                }),
            _ => None,
        };
        // Drives get free space on the right and a thin usage bar under the label.
        let space = space.map(|(free, total)| {
            let used = 1. - free as f32 / total as f32;
            DriveSpace {
                free: arke_core::format::format_size(free),
                used: used.clamp(0., 1.),
                bytes: (free, total),
            }
        });
        let label = crate::place_names::place_label(
            &SettingsStore::global(cx).read(cx).settings.place_names,
            place,
        );
        self.render_tree(
            &place.path,
            label,
            space,
            TreeIcon::Place(icon),
            0,
            None,
            current,
            false,
            out,
            cx,
        );
    }
}

/// What the row of the folder `path` does, for the keyboard and screen readers. `depth`: how far in
/// it is drawn, and how deep it is counting the group it is in. `expands`: whether it is open,
/// `None` for one without subfolders.
fn tree_nav(
    path: Rc<Path>,
    (depth, level): (usize, usize),
    favorite: bool,
    expands: Option<bool>,
) -> NavRow {
    let (open, menu) = (Rc::clone(&path), Rc::clone(&path));
    NavRow {
        depth: level + 1,
        expanded: expands,
        open: Rc::new(move |this, window, cx| {
            this.open_clicked(open.to_path_buf(), gpui::Modifiers::default(), window, cx);
        }),
        expand: expands.is_some().then(|| -> Expand {
            Rc::new(move |this, want, cx| {
                if this.sidebar.read(cx).tree.is_open(&path, favorite) != want {
                    this.toggle_expand(path.to_path_buf(), favorite, cx);
                }
            })
        }),
        menu: Some(Rc::new(move |this, cx| {
            if favorite && depth == 0 {
                this.favorite_menu(&menu, cx)
            } else {
                this.tree_menu(&menu, depth, cx)
            }
        })),
        // A favorite's row is given its place in the list where the list is drawn
        // (`SidebarKeys::set_pin`).
        pin: None,
        section: None,
    }
}

/// The key of a tree row for the keyboard (`sidebar_keys`): a folder at `depth`, under a favorite
/// in the list (`favorite`) or under This PC.
pub(super) fn tree_key(favorite: bool, depth: usize, path: &Path) -> SharedString {
    let side = if favorite { "f" } else { "" };
    SharedString::from(format!("{side}tree-{depth}-{}", path.display()))
}

/// What [`tree_key`] made a key of: whether it is under the favorites, its depth and the path.
pub(super) fn parse_tree_key(key: &str) -> Option<(bool, usize, PathBuf)> {
    let (favorite, rest) = match key.strip_prefix("ftree-") {
        Some(rest) => (true, rest),
        None => (false, key.strip_prefix("tree-")?),
    };
    let (depth, path) = rest.split_once('-')?;
    Some((favorite, depth.parse().ok()?, PathBuf::from(path)))
}

/// The folder the tree marks while the pane shows `here`: for a place in an archive the one the
/// archive is in. The tree has no rows for archives, as File Explorer's has: whether one has a
/// chevron is only known once its whole index was read, so each folder expanded would read every
/// archive in it, and a folder of downloads would show more archives than folders.
fn marked_in_tree(here: &Path) -> Cow<'_, Path> {
    if !in_archive(here) {
        return Cow::Borrowed(here);
    }
    holding_file(here).parent().map_or_else(
        || Cow::Borrowed(here),
        |folder| Cow::Owned(folder.to_path_buf()),
    )
}

/// Whether `dir` has at least one subfolder the file list would show. Stops at the first one.
fn has_subfolder(fs: &dyn arke_core::Fs, dir: &Path, hiding: Hiding) -> bool {
    fs.read_dir(dir).is_ok_and(|iter| {
        iter.filter_map(Result::ok)
            .any(|e| e.is_dir_like() && !hiding.conceals(&e))
    })
}

/// What a folder is called under its parent: its name, also a share's under its server
/// (`\\nas\docs` is a root, so [`display_name`] gives all of it).
pub(super) fn child_name(path: &Path) -> String {
    let name = display_name(path);
    match name.strip_prefix(r"\\").map(|s| s.trim_end_matches('\\')) {
        Some(share) => share.rsplit('\\').next().unwrap_or(share).to_owned(),
        None => name,
    }
}

/// Subfolders of `dir` in the tree's order, and which of the ones that `look` says have no
/// subfolder of their own (only looked into when `local`: network paths can be slow). A server
/// (`\\nas`) has no folder to list: `probe` says what it shares (#938). A mapped drive that isn't
/// connected is connected first, as when it is opened (#1972); an error is why that failed. Runs
/// on a background thread.
fn list_subfolders(
    fs: &dyn arke_core::Fs,
    probe: Option<&dyn arke_core::net::NetProbe>,
    dir: &Path,
    local: bool,
    hiding: Hiding,
    look: &FirstLook,
) -> Result<Subfolders, Refused> {
    if let Some(Err(err)) = probe.and_then(|probe| probe.reconnect(dir)) {
        return Err(arke_core::net::describe(&err, true));
    }
    let entries: Vec<arke_core::Entry> =
        if let Some((probe, server)) = probe.zip(arke_core::net::share_server(dir)) {
            probe
                .shares(server)
                .map_or_default(|shares| arke_core::net::share_entries(&shares))
        } else {
            fs.read_dir(dir)
                .map_or_default(|iter| iter.filter_map(Result::ok).collect())
        };
    let mut folders: Vec<arke_core::Entry> = entries
        .into_iter()
        .filter(|e| e.is_dir_like() && !hiding.conceals(e))
        .collect();
    // The file list's order (#2479): a disk or a share may list in any order.
    folders.sort_by(arke_core::sort::name_cmp);
    let dirs: Vec<PathBuf> = folders
        .iter()
        .map(|e| arke_core::site::canonical(dir.join(&*e.name)))
        .collect();
    // Subfolders without nested folders get no chevron.
    let checked = if local { look.of(dir, &dirs) } else { 0..0 };
    let leaves = dirs[checked.clone()]
        .iter()
        .filter(|d| !has_subfolder(fs, d, hiding))
        .cloned()
        .collect();
    Ok(Subfolders {
        dirs,
        checked,
        leaves,
        local,
    })
}

/// The places listed under This PC. Network drives go under Network, unless Network is hidden
/// (`mapped`): then they stay in reach under This PC, as File Explorer lists them (#387).
/// The collapsed sidebar draws the same places as its buttons (`rail.rs`), so a place can't be in
/// one and missing from the other (#2270).
pub(in crate::workspace) const fn in_this_pc(kind: PlaceKind, mapped: bool) -> bool {
    match kind {
        PlaceKind::Drive { remote: true, .. } => mapped,
        _ => matches!(
            kind,
            PlaceKind::Folder(KnownFolder::Profile)
                | PlaceKind::Cloud
                | PlaceKind::Drive { remote: false, .. }
                | PlaceKind::Wsl
                | PlaceKind::Phone
        ),
    }
}

/// The places listed under Network, before the shares and saved locations
/// (`place_names::network_locations`): the mapped drives. In both sidebars, as [`in_this_pc`].
pub(in crate::workspace) const fn in_network_section(kind: PlaceKind) -> bool {
    matches!(kind, PlaceKind::Drive { remote: true, .. })
}

/// How many places the tree can follow into: This PC's, and the mapped drives wherever they are
/// listed (under Network too, #1830), so the tree follows again once they have loaded.
fn this_pc_count(places: &[Place]) -> usize {
    places.iter().filter(|p| can_follow_into(p)).count()
}

/// Whether the tree follows into `place`. Not into a mapped drive that isn't connected: following
/// connects nothing by itself, and goes on once the drive is there (#1972).
fn can_follow_into(place: &Place) -> bool {
    let mapped = matches!(place.kind, PlaceKind::Drive { remote: true, .. });
    in_this_pc(place.kind, true) && !(mapped && crate::drive_looks::is_unconnected(&place.path))
}

/// Whether `here` is on a mapped drive that is listed under Network (`mapped` false), not under
/// This PC.
fn in_network(places: &[Place], here: &Path, mapped: bool) -> bool {
    !mapped
        && places.iter().any(|p| {
            matches!(p.kind, PlaceKind::Drive { remote: true, .. }) && here.starts_with(&p.path)
        })
}

/// The folders the tree opens to show `here` (#241): from the root that holds it (the innermost
/// one, so the user folder wins over its drive) down to its parent. The roots are This PC's and
/// the mapped drives, which are under Network or This PC (#1830). Empty when `here` is a root
/// itself or isn't under one.
fn follow_chain(places: &[Place], here: &Path) -> Vec<PathBuf> {
    let Some(root) = places
        .iter()
        .filter(|p| here.starts_with(&p.path) && can_follow_into(p))
        .map(|p| p.path.as_path())
        .max_by_key(|root| root.components().count())
    else {
        return Vec::new();
    };
    let mut chain: Vec<PathBuf> = here
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .map(Path::to_path_buf)
        .collect();
    chain.reverse();
    chain
}

/// What a place that can be renamed is called without a custom name: a mapped drive (its name
/// without the letter), a recently opened share (`shares`, the session's network list) or a saved
/// remote location. `None` for the rest.
pub(in crate::workspace) fn place_default_name(
    settings: &crate::settings::Settings,
    shares: &[PathBuf],
    places: &[Place],
    path: &Path,
) -> Option<String> {
    use crate::place_names::{drive_default_name, key};
    let same = |other: &Path| key(other) == key(path);
    if let Some(drive) = places
        .iter()
        .find(|p| matches!(p.kind, PlaceKind::Drive { remote: true, .. }) && same(&p.path))
    {
        return Some(drive_default_name(drive));
    }
    if shares.iter().any(|p| same(p)) {
        return Some(share_label(path));
    }
    settings
        .remote_places
        .iter()
        .any(|p| same(&p.url))
        .then(|| remote_label(path))
}

/// Button next to the Network header: opens Arke's "Add network location" dialog.
fn map_drive_button(cx: &mut Context<Sidebar>) -> impl IntoElement + use<> {
    IconButton::new(
        "map-network-drive",
        Icon::Plus,
        t!("sidebar.add_location").into_owned(),
    )
    .size(IconButtonSize::Compact)
    .icon_color(theme::text_subtle())
    .into_div()
    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
        cx.emit(SidebarEvent::Action(SidebarAction::MapDrive));
    }))
    .tooltip_below(t!("sidebar.add_location"))
}

/// The whole `label` when a row of the sidebar with `room` for it, in this `weight`, cuts it off.
pub(super) fn cut_off(
    label: &str,
    weight: gpui::FontWeight,
    room: Pixels,
    cx: &App,
) -> Option<SharedString> {
    cx.text_system()
        .line_wrapper(theme::ui_font_at(weight), theme::fs_14())
        .should_truncate_line(label, room, "", gpui::TruncateFrom::End)
        .map(|_| SharedString::from(label.to_owned()))
}

/// Placeholder row while a tree node is listing its children.
fn loading_row(indent: Pixels) -> AnyElement {
    div()
        .flex_none()
        .h(theme::h_row_side())
        .flex()
        .items_center()
        .pl(indent)
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(t!("info.loading").to_string())
        .into_any_element()
}

impl Workspace {
    /// The folder the sidebar marks as the current location. None while a page (Home, Settings...)
    /// covers the active tab: the folder under it isn't where the user is (#98).
    fn sidebar_here(&self, cx: &App) -> Option<PathBuf> {
        if self.page_shown() {
            return None;
        }
        self.active_view()
            .read(cx)
            .display_path()
            .map(Path::to_path_buf)
    }

    /// A drag rested on the tree row of `path` (`spring.rs`): it expands. Returns whether it was
    /// closed.
    pub(crate) fn spring_expand(
        &mut self,
        path: &Path,
        favorite: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.sidebar.read(cx).tree.is_open(path, favorite) {
            return false;
        }
        self.toggle_expand(path.to_path_buf(), favorite, cx);
        true
    }

    /// The drag that expanded the row of `path` ended without a drop: it closes again.
    pub(crate) fn spring_collapse(&mut self, path: &Path, favorite: bool, cx: &mut Context<Self>) {
        if self.sidebar.read(cx).tree.is_open(path, favorite) {
            self.toggle_expand(path.to_path_buf(), favorite, cx);
        }
    }

    /// Expands or collapses a folder of the tree under the favorites (`favorite`) or under This
    /// PC. Expanding lists subfolders on a background thread. Either way the folder is the user's
    /// now: following the current folder (#241) no longer closes it. The two trees open and
    /// close on their own, also for the same folder (#424).
    pub(super) fn toggle_expand(&mut self, path: PathBuf, favorite: bool, cx: &mut Context<Self>) {
        if !self
            .sidebar
            .update(cx, |s, _| s.toggle_folder(&path, favorite))
        {
            self.sync_tree_watches(cx);
            cx.notify();
            return;
        }
        self.sync_tree_watches(cx);
        self.list_tree_node(path, true, cx);
    }

    /// An operation, here or in another program, took `gone` away: every pane showing one of them, or a folder inside one, in
    /// any tab, lists its folder again and so goes up to the nearest folder still there.
    pub(crate) fn relist_gone_folders(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            view.update(cx, |v, cx| v.relist_if_gone(gone, cx));
        }
    }

    /// Folders came or went in the folder a pane shows, or an operation took paths away: the
    /// sidebar's tree follows at once (#914), without listing anything.
    pub(crate) fn tree_folders_changed(
        &mut self,
        gone: &[PathBuf],
        new: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        if self.sidebar.update(cx, |s, _| s.folders_changed(gone, new)) {
            self.sync_tree_watches(cx);
            cx.notify();
        }
    }

    /// The folder `from` is named `to` now: its row in the tree follows at once, if the tree lists
    /// it (it lists folders only, so a file's rename changes nothing).
    pub(crate) fn tree_folder_renamed(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let listed = from.parent().is_some_and(|dir| {
            let tree = &self.sidebar.read(cx).tree;
            matches!(tree.children(dir), Some(Some(list)) if list.iter().any(|p| p == from))
        });
        if listed {
            self.sidebar.update(cx, |s, _| s.tree.renamed(from, to));
            self.tree_folders_changed(&[from.to_path_buf()], &[to.to_path_buf()], cx);
        }
    }

    /// A pane's watcher reported that the entries `gone` left `dir` and the folders `new` arrived
    /// or changed in it (#914). Only what the tree draws is looked at: nothing happens for a
    /// folder it doesn't list, and a big batch of removals is matched against the listed
    /// subfolders, not walked one by one.
    pub(crate) fn tree_names_changed(
        &mut self,
        dir: &Path,
        gone: &[Arc<str>],
        new: &[Arc<str>],
        cx: &mut Context<Self>,
    ) {
        let tree = &self.sidebar.read(cx).tree;
        let list = match tree.children(dir) {
            Some(Some(list)) => Some(Rc::clone(list)),
            _ if tree.is_leaf(dir) => None,
            _ => return,
        };
        let names: HashSet<&str> = gone.iter().map(|n| &**n).collect();
        let gone: Vec<PathBuf> = list
            .iter()
            .flat_map(|list| list.iter())
            .filter(|p| {
                p.file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|n| names.contains(n))
            })
            .cloned()
            .collect();
        let new: Vec<PathBuf> = new
            .iter()
            .map(|n| arke_core::site::canonical(dir.join(&**n)))
            .collect();
        self.tree_folders_changed(&gone, &new, cx);
    }

    /// A pane lost changes to `dir` (the watcher overflowed): if the tree lists it, it lists it
    /// again in the background.
    pub(crate) fn tree_folder_rescanned(&mut self, dir: &Path, cx: &mut Context<Self>) {
        // One known to have no subfolders may have its first.
        let known_empty = self.sidebar.update(cx, |s, _| s.tree.leaf.remove(dir));
        if known_empty || matches!(self.sidebar.read(cx).tree.children(dir), Some(Some(_))) {
            self.list_tree_node(dir.to_path_buf(), false, cx);
        }
    }

    /// Lists the subfolders of the node `path` on a background thread. When its drive can't be
    /// connected, the active pane says why if the user expanded it (`asked`).
    pub(super) fn list_tree_node(&mut self, path: PathBuf, asked: bool, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let hiding = Hiding::of(&SettingsStore::global(cx).read(cx).settings);
        let look = self.sidebar.read(cx).first_look(None);
        let (tx, rx) = flume::bounded::<Result<Subfolders, Refused>>(1);
        let dir = path.clone();
        let spawned = std::thread::Builder::new()
            .name("tree".into())
            .spawn(move || {
                // Only the user has a drive connected: listed again for another reason, one that
                // isn't connected any more closes.
                let root = dir.ancestors().last().unwrap_or(&dir);
                if !asked && shell.is_drive_unconnected(root) {
                    let _ = tx.send(Err((String::new(), arke_core::net::FailKind::Offline)));
                    return;
                }
                let local = shell.is_local_disk(&dir);
                let probe = shell.net_probe();
                let _ = tx.send(list_subfolders(
                    fs.as_ref(),
                    probe.as_deref(),
                    &dir,
                    local,
                    hiding,
                    &look,
                ));
            });
        if spawned.is_err() {
            return;
        }
        cx.spawn(async move |this, cx| {
            if let Ok(listed) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some((error, kind)) = this.tree_listed(&path, listed, hiding, cx)
                        && asked
                    {
                        let view = this.active_view().clone();
                        view.update(cx, |v, cx| v.expand_failed(&path, error, kind, cx));
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// A folder's subfolders arrived from the background, listed under the rules `hiding`. Under
    /// rules that changed meanwhile they are dropped: the list under the new ones is on its way
    /// (`Self::tree_rehide`). A drive that couldn't be connected closes, and why is returned.
    fn tree_listed(
        &mut self,
        dir: &Path,
        listed: Result<Subfolders, Refused>,
        hiding: Hiding,
        cx: &mut Context<Self>,
    ) -> Option<Refused> {
        cx.notify();
        let listed = match listed {
            Ok(listed) => listed,
            Err(refused) => {
                self.sidebar.update(cx, |s, _| s.tree.unlisted(dir));
                self.sync_tree_watches(cx);
                return Some(refused);
            }
        };
        if Hiding::of(&SettingsStore::global(cx).read(cx).settings) == hiding {
            self.sidebar
                .update(cx, |s, _| s.tree.listed(dir.to_path_buf(), listed));
            self.sync_tree_watches(cx);
        }
        None
    }

    /// Settings changed: if the rules the file list hides items by did (Show hidden items, dot
    /// names, protected items), the folders open in the tree are listed again under them, and
    /// folders that were checked for subfolders are checked again (#1570).
    pub(in crate::workspace) fn tree_rehide(&mut self, cx: &mut Context<Self>) {
        let hiding = Hiding::of(&SettingsStore::global(cx).read(cx).settings);
        let Some(open) = self.sidebar.update(cx, |s, _| s.tree.rehide(hiding)) else {
            return;
        };
        for dir in open {
            self.list_tree_node(dir, false, cx);
        }
        cx.notify();
    }

    /// Opens the tree under This PC down to `here`, the active pane's folder, and marks it there
    /// (#241). Folders opened for an earlier folder close again unless the new one needs them;
    /// folders the user opened stay. Only the folders on the way are listed, one after another on
    /// a background thread, and a newer folder stops an older listing.
    fn follow_tree(&mut self, here: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(here) = here else {
            // A page covers the folder: the tree stays as it is.
            return;
        };
        let here = marked_in_tree(&here).into_owned();
        let places = Arc::clone(&self.active_view().read(cx).places);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mapped = settings.is_hidden(SidebarSection::Network);
        // A mapped drive under Network is followed there (#1830), so that section decides.
        let section = if in_network(&places, &here, mapped) {
            SidebarSection::Network
        } else {
            SidebarSection::ThisPc
        };
        let off = settings.is_collapsed(section)
            || settings.is_hidden(section)
            || !settings.sidebar_follow;
        let look = self.sidebar.read(cx).first_look(Some(here.clone()));
        let Some(to_list) = self.sidebar.update(cx, |s, _| s.follow(here, &places, off)) else {
            return;
        };
        self.sync_tree_watches(cx);
        cx.notify();
        if to_list.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.sidebar
            .update(cx, |s, _| s.follow_cancel = Some(Arc::clone(&cancel)));
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let hiding = Hiding::of(&SettingsStore::global(cx).read(cx).settings);
        let (tx, rx) = flume::unbounded::<(PathBuf, Result<Subfolders, Refused>)>();
        let spawned = std::thread::Builder::new()
            .name("tree-follow".into())
            .spawn(move || {
                let probe = shell.net_probe();
                for dir in to_list {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let local = shell.is_local_disk(&dir);
                    let listed =
                        list_subfolders(fs.as_ref(), probe.as_deref(), &dir, local, hiding, &look);
                    // The pane opens the same folder and says why its drive can't be connected;
                    // nothing under it can be listed.
                    let refused = listed.is_err();
                    if tx.send((dir, listed)).is_err() || refused {
                        return;
                    }
                }
            });
        if spawned.is_err() {
            return;
        }
        cx.spawn(async move |this, cx| {
            while let Ok((dir, listed)) = rx.recv_async().await {
                if this
                    .update(cx, |this, cx| {
                        this.tree_listed(&dir, listed, hiding, cx);
                    })
                    .is_err()
                {
                    return;
                }
            }
            // Every folder on the way is listed: the current folder's row is drawn now.
            let _ = this.update(cx, |this, cx| {
                this.sidebar.read(cx).reveal.set(true);
                cx.notify();
            });
        })
        .detach();
    }

    /// The folders pinned to the list are checked for subfolders in the background, so one with
    /// none has no expand arrow from the start, not only once it was opened (#1585). Checked again
    /// when the pinned folders or the hiding rules change.
    pub(in crate::workspace) fn check_pinned_leaves(&mut self, cx: &mut Context<Self>) {
        let (pins, hiding) = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let pins: Vec<PathBuf> = settings
                .pinned
                .iter()
                .filter(|p| !settings.is_favorite_file(p))
                .cloned()
                .collect();
            (pins, Hiding::of(settings))
        };
        if pins.is_empty()
            || !self
                .sidebar
                .update(cx, |s, _| s.tree.wants_pin_check(&pins, hiding))
        {
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded::<Vec<(PathBuf, bool)>>(1);
        let spawned = std::thread::Builder::new()
            .name("tree-pins".into())
            .spawn(move || {
                let found = pins
                    .into_iter()
                    .map(|dir| {
                        // Network folders aren't read ahead: they can be slow, and say so when
                        // expanded.
                        let leaf =
                            shell.is_local_disk(&dir) && !has_subfolder(fs.as_ref(), &dir, hiding);
                        (dir, leaf)
                    })
                    .collect();
                let _ = tx.send(found);
            });
        if spawned.is_err() {
            return;
        }
        cx.spawn(async move |this, cx| {
            if let Ok(found) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| this.pins_found(found, hiding, cx));
            }
        })
        .detach();
    }

    /// The check of the pinned folders came back, made under the rules `hiding`.
    fn pins_found(&mut self, found: Vec<(PathBuf, bool)>, hiding: Hiding, cx: &mut Context<Self>) {
        if Hiding::of(&SettingsStore::global(cx).read(cx).settings) == hiding {
            self.sidebar.update(cx, |s, _| s.tree.leaves_found(found));
            cx.notify();
        }
    }

    /// The subfolders whose rows came near the view are looked into in the background: one with
    /// no subfolders has no expand arrow. One lot at a time, so scrolling through a big folder
    /// looks into what is in view by then, not into all it went past.
    fn check_leaves(&mut self, cx: &mut Context<Self>) {
        let Some(asked) = self.sidebar.update(cx, |s, _| s.tree.take_asked()) else {
            return;
        };
        let hiding = Hiding::of(&SettingsStore::global(cx).read(cx).settings);
        let fs = Arc::clone(&self.services.fs);
        let looked = crate::ask::on_thread("tree-leaves", move || {
            let look = |dir: PathBuf| {
                let leaf = !has_subfolder(fs.as_ref(), &dir, hiding);
                (dir, leaf)
            };
            asked.into_iter().map(look).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let found = looked.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                let now = Hiding::of(&SettingsStore::global(cx).read(cx).settings);
                let redraw = this.sidebar.update(cx, |s, _| {
                    let again = s.tree.asked_done();
                    // Under rules that changed meanwhile they are asked about anew.
                    now != hiding || s.tree.leaves_found(found) || again
                });
                if redraw {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Turns the tree's following of the current folder on or off (#416). Turned on, the tree
    /// opens to the folder at once; turned off, it stays as it is.
    pub(super) fn set_follow(&mut self, on: bool, cx: &mut Context<Self>) {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.sidebar_follow = on, cx);
        });
        if on {
            // The folder was followed before: forget it, so the tree opens to it again.
            self.sidebar.update(cx, |s, _| s.followed = None);
            let here = self.sidebar_here(cx);
            self.follow_tree(here, cx);
        }
        cx.notify();
    }
}

impl Sidebar {
    /// The tree follows the folder (#241). Drawing can't change the tree, so following runs right
    /// after this frame, once per change of folder (or of This PC's places, which load later).
    pub(super) fn schedule_follow(
        &self,
        current: Option<&PathBuf>,
        places: &[Place],
        cx: &mut Context<Self>,
    ) {
        let Some(here) = current else {
            return;
        };
        let count = this_pc_count(places);
        let followed = self
            .followed
            .as_ref()
            .is_some_and(|(path, n)| path == here && *n == count);
        if followed || self.follow_pending.replace(true) {
            return;
        }
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            let _ = workspace.update(cx, |this, cx| {
                this.sidebar.read(cx).follow_pending.set(false);
                let here = this.sidebar_here(cx);
                this.follow_tree(here, cx);
            });
        });
    }
}

/// Tree row label. Drives add their free space on the right and a usage bar under both, which
/// starts at the label's left edge and fits inside the row (a drive's row is [`drive_row_extra`]
/// taller than the others, so the bar has room above the next row; the bar of the last drive hung
/// out of the places and was cut off when it didn't, #673).
///
/// The name's line stays centered in the row, on the icon and the chevron as a folder's is, and
/// the bar hangs just under it: with the name and the bar centered together, the name sat above
/// the icon's middle and the drives looked out of step with the folders above them. The line is
/// the tight one, so the bar sits close under the name, and the bar is a hairline (2 px).
fn tree_label(label: String, space: Option<DriveSpace>) -> impl IntoElement {
    let Some(space) = space else {
        // Most rows are folders: one text box, as before. A drive keeps its letter in view.
        if crate::place_names::letter_suffix(&label).is_none() {
            return div()
                .flex_1()
                .min_w_0()
                .truncate()
                .pl(theme::s_4())
                .child(label);
        }
        return div()
            .flex_1()
            .min_w_0()
            .pl(theme::s_4())
            .flex()
            .child(crate::place_names::drive_name(label));
    };
    div()
        .flex_1()
        .min_w_0()
        .pl(theme::s_4())
        .relative()
        .line_height(gpui::relative(theme::LH_TIGHT))
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(crate::place_names::drive_name(label).flex_1())
        .child(
            div()
                .flex_none()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(space.free),
        )
        .child(
            div()
                .debug_selector(|| "drive usage bar".to_owned())
                .absolute()
                .left(theme::s_4())
                .right_0()
                .bottom(-(theme::s_2() + usage_bar_h()))
                .h(usage_bar_h())
                .rounded(theme::R_FULL)
                .bg(theme::line())
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(space.used))
                        .rounded(theme::R_FULL)
                        .bg(theme::usage_fill(space.used)),
                ),
        )
}

/// How the current folder's row looks in the tree, and its tile: the neutral selection.
pub(super) fn row_look() -> crate::motion::Look {
    crate::motion::Look {
        fill: theme::selection(),
        line: None,
        radius: theme::r_8(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In an archive the tree stays on the folder the archive is in.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_tree_marks_the_folder_an_archive_is_in() {
        let marked = |here: &str| marked_in_tree(Path::new(here)).into_owned();
        assert_eq!(marked(r"C:\t\docs"), Path::new(r"C:\t\docs"));
        assert_eq!(marked("archive://C:/t/pack.zip!"), Path::new(r"C:\t"));
        assert_eq!(marked("archive://C:/t/pack.zip!/a/b"), Path::new(r"C:\t"));
    }

    fn place(path: &str, kind: PlaceKind) -> Place {
        Place {
            label: path.to_owned(),
            path: PathBuf::from(path),
            kind,
        }
    }

    fn drive(path: &str, remote: bool) -> Place {
        place(
            path,
            PlaceKind::Drive {
                remote,
                space: None,
            },
        )
    }

    /// A server has no folder to list: its shares are what it holds (#938), without the hidden
    /// and the printer ones.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn a_server_opens_to_its_shares() {
        use arke_core::net::{NetProbe, Share};
        struct Nas;
        impl NetProbe for Nas {
            fn unc(&self, _: &Path) -> Option<PathBuf> {
                None
            }
            fn reach(&self, _: &str) -> arke_core::net::Reach {
                arke_core::net::Reach::Up
            }
            fn shares(&self, server: &str) -> std::io::Result<Vec<Share>> {
                assert_eq!(server, "nas");
                let share = |name: &str, kind| Share {
                    name: name.to_owned(),
                    kind,
                };
                Ok(vec![
                    share("video", 0),
                    share("docs", 0),
                    share("C$", 0),
                    share("printer", 1),
                ])
            }
        }
        let fs = arke_core::fake::FakeFs::new();
        let list = |dir: &str| {
            list_subfolders(
                fs.as_ref(),
                Some(&Nas),
                Path::new(dir),
                false,
                Hiding::default(),
                &FirstLook::default(),
            )
            .unwrap()
            .dirs
        };
        assert_eq!(
            list(r"\\nas"),
            [PathBuf::from(r"\\nas\docs"), PathBuf::from(r"\\nas\video")]
        );
        assert!(list(r"C:\gone").is_empty());
        let names = [r"\\nas\docs", r"\\nas\docs\2026", r"C:\a"].map(|p| child_name(Path::new(p)));
        assert_eq!(names, ["docs", "2026", "a"]);
    }

    /// #1972: a mapped drive that isn't connected is connected before it is listed. When that fails
    /// nothing is read from it, and it closes instead of being taken for one without folders.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_drive_that_isnt_connected_is_connected_before_it_is_listed() {
        use arke_core::net::{FailKind, NetProbe};
        use arke_core::{Entry, EntryKind};
        /// Connects a drive, or fails to with this Windows error code.
        struct Mapped(Option<i32>);
        impl NetProbe for Mapped {
            fn unc(&self, _: &Path) -> Option<PathBuf> {
                None
            }
            fn reach(&self, _: &str) -> arke_core::net::Reach {
                arke_core::net::Reach::Up
            }
            fn reconnect(&self, _: &Path) -> Option<std::io::Result<()>> {
                Some(match self.0 {
                    Some(code) => Err(std::io::Error::from_raw_os_error(code)),
                    None => Ok(()),
                })
            }
        }
        const BAD_NETPATH: i32 = 53;
        let z = Path::new(r"Z:\");
        let fs = arke_core::fake::FakeFs::new();
        fs.insert_dir(z, vec![Entry::new("films", EntryKind::Dir, 0, None, 0)]);
        let list = |failing: Option<i32>| {
            list_subfolders(
                fs.as_ref(),
                Some(&Mapped(failing)),
                z,
                false,
                Hiding::default(),
                &FirstLook::default(),
            )
            .map(|listed| listed.dirs)
        };
        assert_eq!(list(None).unwrap(), [PathBuf::from(r"Z:\films")]);
        let read = fs.read_dir_calls();
        let (reason, kind) = list(Some(BAD_NETPATH)).unwrap_err();
        assert!(!reason.is_empty() && kind == FailKind::Offline);
        assert_eq!(fs.read_dir_calls(), read, "nothing is read from it");

        let mut tree = Tree::default();
        assert!(tree.toggle(z, false));
        tree.unlisted(z);
        assert!(!tree.is_open(z, false) && !tree.is_leaf(z));
        assert!(tree.children(z).is_none(), "listed anew the next time");
    }

    /// A folder renamed while it is open stays open with what is under it, and one known to have
    /// no subfolders gets no arrow.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_renamed_folder_stays_as_it_was() {
        let p = |path: &str| PathBuf::from(path);
        let mut tree = Tree::default();
        let both = vec![p(r"C:\w\a"), p(r"C:\w\b")];
        tree.listed(p(r"C:\w"), looked_into(both, Vec::new()));
        let inside = vec![p(r"C:\w\a\in")];
        tree.listed(p(r"C:\w\a"), looked_into(inside.clone(), inside));
        tree.open.insert(p(r"C:\w\a"));

        let (from, to) = (p(r"C:\w\a"), p(r"C:\w\z"));
        tree.renamed(&from, &to);
        tree.forget(&from);
        tree.appeared(Path::new(r"C:\w"), vec![to.clone()]);

        let listed = |tree: &Tree, dir: &str| {
            let dirs = tree.children(Path::new(dir)).cloned().flatten();
            dirs.map(|dirs| dirs.to_vec())
        };
        assert_eq!(listed(&tree, r"C:\w"), Some(vec![p(r"C:\w\b"), to.clone()]));
        assert_eq!(listed(&tree, r"C:\w\z"), Some(vec![p(r"C:\w\z\in")]));
        assert!(tree.is_open(&to, false), "still open");
        assert!(tree.is_leaf(Path::new(r"C:\w\z\in")), "still no arrow");
        assert_eq!(listed(&tree, r"C:\w\a"), None);
        assert!(!tree.is_open(&from, false));
    }

    /// #1570: the tree lists the folders the file list shows. A name with a dot in front stays out
    /// while the rules hide such names, as it does in the list, and the hidden attribute does too.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_tree_lists_the_folders_the_file_list_shows() {
        use arke_core::{Entry, EntryKind};
        let fs = arke_core::fake::FakeFs::new();
        let folder =
            |name: &str, attributes: u32| Entry::new(name, EntryKind::Dir, 0, None, attributes);
        fs.insert_dir(
            r"C:\w",
            vec![folder("a", 0), folder(".git", 0), folder("h", 0x2)],
        );
        let list = |hiding: Hiding| {
            let (w, look) = (Path::new(r"C:\w"), FirstLook::default());
            let listed = list_subfolders(fs.as_ref(), None, w, false, hiding, &look);
            listed.unwrap().dirs
        };
        let dots = Hiding {
            dot_hidden: true,
            ..Hiding::default()
        };
        assert_eq!(list(dots), [PathBuf::from(r"C:\w\a")]);
        // "Show hidden items" shows both again.
        let shown = Hiding {
            show_hidden: true,
            ..dots
        };
        let mut every = list(shown);
        every.sort();
        assert_eq!(
            every,
            [r"C:\w\.git", r"C:\w\a", r"C:\w\h"].map(PathBuf::from)
        );
    }

    /// #2479: names sort as the file list sorts them, by the language's rules rather than by code
    /// point, which has "É" after "Z"; so does a folder that appears later.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows' sort keys")]
    fn the_tree_sorts_as_the_file_list_does() {
        use arke_core::{Entry, EntryKind};
        let fs = arke_core::fake::FakeFs::new();
        let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
        let w = Path::new(r"C:\w");
        fs.insert_dir(w, ["zoo", "École", "b10", "b2"].map(folder).to_vec());
        let listed = list_local(&fs, w, &FirstLook::default());
        let named = |names: &[&str]| names.iter().map(|n| w.join(n)).collect::<Vec<_>>();
        assert_eq!(listed.dirs, named(&["b2", "b10", "École", "zoo"]));

        let mut tree = Tree::default();
        tree.listed(w.to_path_buf(), listed);
        // Several at once, in any order, one of them there already.
        assert!(tree.appeared(w, named(&["été", "b1", "zoo", "échec"])));
        let listed = tree.children(w).cloned().flatten().expect("listed");
        let all = ["b1", "b2", "b10", "échec", "École", "été", "zoo"];
        assert_eq!(listed[..], named(&all));
    }

    /// Any number of subfolders is listed. Only as many as can be in view are looked into for
    /// subfolders of their own first: the ones at the start, or around the one the tree opens to.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_folder_with_very_many_subfolders_lists_them_all() {
        use arke_core::{Entry, EntryKind};
        const FOLDERS: usize = 20_000;
        let fs = arke_core::fake::FakeFs::new();
        let name = |n: usize| format!("f{n:05}");
        let folder = |name: String| Entry::new(name, EntryKind::Dir, 0, None, 0);
        let w = Path::new(r"C:\w");
        fs.insert_dir(w, (0..FOLDERS).rev().map(|n| folder(name(n))).collect());
        for n in 0..FOLDERS {
            let inside = (n % 2 == 0).then(|| folder("in".to_owned()));
            fs.insert_dir(w.join(name(n)), inside.into_iter().collect());
        }
        let mut look = FirstLook {
            rows: 4,
            toward: None,
        };
        let read = fs.read_dir_calls();
        let listed = list_local(&fs, w, &look);
        let all: Vec<PathBuf> = (0..FOLDERS).map(|n| w.join(name(n))).collect();
        assert_eq!(listed.dirs, all);
        assert_eq!(listed.checked, 0..4);
        assert_eq!(listed.leaves, [1, 3].map(|n| w.join(name(n))));
        assert_eq!(fs.read_dir_calls() - read, 5, "the folder and four in it");

        look.toward = Some(w.join(name(15_000)).join("in"));
        assert_eq!(list_local(&fs, w, &look).checked, 14_996..15_004);
        look.toward = Some(w.join(name(FOLDERS - 1)));
        assert_eq!(list_local(&fs, w, &look).checked, FOLDERS - 5..FOLDERS);

        // As many more appear in a moment, not one by one.
        let mut tree = Tree::default();
        tree.listed(w.to_path_buf(), listed);
        let new = (0..FOLDERS).map(|n| w.join(format!("f{n:05} (2)")));
        let started = std::time::Instant::now();
        assert!(tree.appeared(w, new.collect()));
        let took = started.elapsed();
        let listed = tree.children(w).cloned().flatten().expect("listed");
        assert_eq!(listed.len(), FOLDERS * 2);
        assert_eq!(listed[..2], [w.join("f00000"), w.join("f00000 (2)")]);
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    /// The subfolders near the view are looked into once each, one lot at a time; the ones asked
    /// about meanwhile ask again. Listed anew, they are looked into anew, and what was known of
    /// them stays until then.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn subfolders_are_looked_into_as_they_come_near() {
        let w = Path::new(r"C:\w");
        let dirs: Vec<PathBuf> = (0..9).map(|n| w.join(n.to_string())).collect();
        let listed = || Subfolders {
            dirs: dirs.clone(),
            checked: 0..2,
            leaves: vec![dirs[1].clone()],
            local: true,
        };
        let mut tree = Tree::default();
        tree.listed(w.to_path_buf(), listed());
        assert!(!tree.ask_leaves(w, &dirs[..2]), "known");
        assert!(tree.ask_leaves(w, &dirs[..4]));
        assert!(!tree.ask_leaves(w, &dirs[3..5]), "someone sees to it");
        assert_eq!(tree.take_asked().as_deref(), Some(&dirs[2..5]));
        assert!(!tree.ask_leaves(w, &dirs[..5]));
        assert!(!tree.ask_leaves(w, &dirs[5..6]), "not now");
        assert!(tree.take_asked().is_none());
        assert!(tree.leaves_found(vec![(dirs[2].clone(), false), (dirs[3].clone(), true)]));
        assert!(tree.is_leaf(&dirs[1]) && !tree.is_leaf(&dirs[2]) && tree.is_leaf(&dirs[3]));
        assert!(tree.asked_done(), "the sixth is to ask again");
        assert!(tree.ask_leaves(w, &dirs[5..6]));
        assert!(tree.take_asked().is_some());
        assert!(!tree.asked_done());

        tree.listed(w.to_path_buf(), listed());
        assert!(tree.is_leaf(&dirs[3]), "until it is looked into again");
        assert!(tree.ask_leaves(w, &dirs[3..4]));
        // Elsewhere than on a local disk nothing is.
        let slow = Subfolders {
            checked: 0..0,
            leaves: Vec::new(),
            local: false,
            ..listed()
        };
        tree.listed(w.to_path_buf(), slow);
        assert!(!tree.ask_leaves(w, &dirs) && !tree.is_leaf(&dirs[3]));
    }

    /// The subfolders `dirs` of a folder on a local disk, all looked into, `leaves` of them empty.
    fn looked_into(dirs: Vec<PathBuf>, leaves: Vec<PathBuf>) -> Subfolders {
        Subfolders {
            checked: 0..dirs.len(),
            dirs,
            leaves,
            local: true,
        }
    }

    fn list_local(fs: &arke_core::fake::FakeFs, dir: &Path, look: &FirstLook) -> Subfolders {
        list_subfolders(fs, None, dir, true, Hiding::default(), look).unwrap()
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_tree_opens_from_the_innermost_root_down_to_the_parent() {
        let places = [
            drive(r"C:\", false),
            place(r"C:\Users\me", PlaceKind::Folder(KnownFolder::Profile)),
            place(
                r"C:\Users\me\Desktop",
                PlaceKind::Folder(KnownFolder::Desktop),
            ),
            drive(r"Z:\", true),
        ];
        let paths = |chain: Vec<PathBuf>| -> Vec<String> {
            chain.iter().map(|p| p.display().to_string()).collect()
        };
        assert_eq!(
            paths(follow_chain(&places, Path::new(r"C:\work\reports\2026"))),
            [r"C:\", r"C:\work", r"C:\work\reports"]
        );
        // The user folder is under This PC as well, and nearer.
        assert_eq!(
            paths(follow_chain(&places, Path::new(r"C:\Users\me\Desktop\a"))),
            [r"C:\Users\me", r"C:\Users\me\Desktop"]
        );
        assert!(
            follow_chain(&places, Path::new(r"C:\")).is_empty(),
            "a root"
        );
        // A mapped drive is followed wherever it is listed: under Network (#1830) or, with
        // Network hidden, under This PC (#387).
        assert_eq!(
            paths(follow_chain(&places, Path::new(r"Z:\docs\a"))),
            [r"Z:\", r"Z:\docs"]
        );
        assert!(follow_chain(&places, Path::new(r"\nas\docs\a")).is_empty());
        // Which section decides whether the tree follows: Network only for a mapped drive that
        // sits there.
        assert!(in_network(&places, Path::new(r"Z:\docs"), false));
        assert!(!in_network(&places, Path::new(r"Z:\docs"), true));
        assert!(!in_network(&places, Path::new(r"C:\work"), false));
    }

    fn listed_tree() -> Tree {
        let mut tree = Tree::default();
        let p = PathBuf::from;
        let both = vec![p(r"C:\w\a"), p(r"C:\w\r")];
        tree.listed(p(r"C:\w"), looked_into(both, vec![p(r"C:\w\a")]));
        tree.listed(p(r"C:\w\r"), looked_into(vec![p(r"C:\w\r\y")], Vec::new()));
        tree.open.insert(p(r"C:\w\r"));
        tree.fav_open.insert(p(r"C:\w\r\y"));
        tree
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_forgotten_folder_leaves_its_parent_and_takes_what_was_under_it() {
        let mut tree = listed_tree();
        assert!(tree.forget(Path::new(r"C:\w\r")));
        let listed = tree.children(Path::new(r"C:\w")).cloned().flatten();
        assert_eq!(listed.as_deref(), Some(&[PathBuf::from(r"C:\w\a")][..]));
        assert!(tree.children(Path::new(r"C:\w\r")).is_none());
        assert!(!tree.is_open(Path::new(r"C:\w\r"), false));
        assert!(!tree.is_open(Path::new(r"C:\w\r\y"), true));
        assert!(!tree.forget(Path::new(r"C:\w\r")), "nothing left to forget");
        assert!(!tree.forget(Path::new(r"C:\w\a.txt")), "a file isn't in it");
    }

    /// 20,000 files and a folder taken away at once (all of a folder's items deleted): the tree
    /// forgets the folder and what was under it as it does one path at a time, and the files,
    /// which it never listed, change nothing. Once took seconds, walking the tree per path.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn forgetting_many_at_once_is_forgetting_each() {
        let files: Vec<PathBuf> = (0..20_000)
            .map(|i| PathBuf::from(format!(r"C:\w\note {i:05}.txt")))
            .collect();
        let mut gone: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
        let started = std::time::Instant::now();
        assert!(
            !listed_tree().forget_all(&gone),
            "files alone change nothing"
        );
        gone.insert(Path::new(r"C:\w\r"));
        let mut tree = listed_tree();
        assert!(tree.forget_all(&gone));
        let took = started.elapsed();
        let mut one = listed_tree();
        assert!(one.forget(Path::new(r"C:\w\r")));
        for (all, each) in [(&tree.open, &one.open), (&tree.fav_open, &one.fav_open)] {
            assert_eq!(all, each);
        }
        assert_eq!(tree.leaf, one.leaf);
        assert_eq!(tree.children, one.children);
        assert!(
            took < std::time::Duration::from_secs(1),
            "20,000 paths took {took:?}"
        );
    }

    #[test]
    fn a_new_folder_joins_the_listed_ones_in_order() {
        let mut tree = listed_tree();
        let new = |path: &str| vec![PathBuf::from(path)];
        assert!(tree.appeared(Path::new(r"C:\w"), new(r"C:\w\B")));
        let listed = tree
            .children(Path::new(r"C:\w"))
            .cloned()
            .flatten()
            .unwrap();
        assert_eq!(
            *listed,
            [r"C:\w\a", r"C:\w\B", r"C:\w\r"].map(PathBuf::from)
        );
        assert!(!tree.appeared(Path::new(r"C:\w"), new(r"C:\w\B")));
        // A folder that was a leaf has a subfolder now, so it gets its chevron.
        assert!(tree.is_leaf(Path::new(r"C:\w\a")));
        assert!(tree.appeared(Path::new(r"C:\w\a"), new(r"C:\w\a\n")));
        assert!(!tree.is_leaf(Path::new(r"C:\w\a")));
    }

    #[test]
    fn tree_keys_read_back() {
        for (favorite, depth, path) in [(false, 2, r"C:\a-b\c"), (true, 0, r"C:\x")] {
            let key = tree_key(favorite, depth, Path::new(path));
            assert_eq!(
                parse_tree_key(&key),
                Some((favorite, depth, PathBuf::from(path)))
            );
        }
        assert_eq!(parse_tree_key("sidebar-home"), None);
    }
}
