//! How an item looks, the same whatever view draws it.
//!
//! [`Explorer::decoration`] works one [`Decoration`] out from the item, the display settings and
//! what the view looked up for the items on screen ([`Marks`], once a frame): the name as shown,
//! the icon, the shortcut arrow and the default app's badge, the cloud state, whether the item is
//! dimmed as hidden or faded as cut, and the tooltip of a name cut off. A view places these parts
//! and decides none of them, so a mark can't be in one view and missing in another.
//!
//! One is made for every item drawn, in every frame: it only puts together what is known, and
//! reads and asks nothing.

use std::path::Path;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::entry::CloudStatus;
use gpui::{
    AnyElement, App, Context, Div, Pixels, RenderImage, SharedString, Stateful, div, prelude::*,
    svg,
};
use rust_i18n::t;

use super::super::Explorer;
use super::super::cloud::States;
use super::super::details::{link_arrow, with_link_badge};
use super::super::ops::CutMarks;
use super::cells::{
    entry_icon, folder_with_pictures, known_folder_icon, known_glyph, lists_shares, own_visual,
    with_app_badge,
};
use crate::assets::Icon;
use crate::media::MediaKey;
use crate::shell::KnownFolder;
use crate::theme;

/// How much shows of an item cut and not pasted yet, and of a hidden picture, like Explorer's.
const FADED: f32 = 0.5;

/// What a view looked up for the items it draws, once a frame, in the order it draws them.
#[derive(Default)]
pub(in crate::explorer) struct Marks {
    /// The folder is a server, and its items are its shares.
    pub(in crate::explorer) shares: bool,
    /// Their thumbnails and own icons, once loaded.
    pub(in crate::explorer) images: Vec<Option<Arc<RenderImage>>>,
    /// The icons of the apps that open them ([`Explorer::badges_for`]); none where the icons are
    /// too small to carry one.
    pub(in crate::explorer) apps: Vec<Option<Arc<RenderImage>>>,
    /// Which of them are known folders ([`Explorer::known_folders`]).
    pub(in crate::explorer) known: Vec<Option<KnownFolder>>,
    /// Which of them are cut and not pasted yet.
    pub(in crate::explorer) cut: Vec<bool>,
    /// Which names the view cuts off. Only measured where the columns have a width of their own
    /// (the column view and the List view): Details' Name column is the user's to widen, and a
    /// tile shows two lines of the name.
    pub(in crate::explorer) cut_off: Vec<bool>,
    pub(in crate::explorer) cloud: CloudMarks,
}

/// Where the items' cloud states come from.
#[derive(Default)]
pub(in crate::explorer) enum CloudMarks {
    /// Nowhere: the column view's parent column, whose folder isn't scanned and whose names have
    /// no room for a badge.
    #[default]
    Unread,
    /// The folder shown: whether it is in a sync root, and what its scan found.
    Listed(bool, States),
    /// The same, for search hits. Only those right in the folder shown were scanned: one from
    /// another folder shows what its attributes alone tell, that it is online-only, and not a
    /// check it may not deserve.
    Found(bool, States),
}

impl CloudMarks {
    fn of(&self, entry: &Entry) -> Option<CloudStatus> {
        let (scanned, states) = match self {
            Self::Unread => return None,
            Self::Listed(in_cloud, states) => (*in_cloud, states),
            Self::Found(in_cloud, states) => (*in_cloud && !is_nested(entry), states),
        };
        entry.cloud_status(scanned, states.get(&entry.name).copied())
    }
}

/// Whether `entry` is named by its path: it is in a folder below the one listed or searched.
fn is_nested(entry: &Entry) -> bool {
    arke_core::tree::parent(&entry.name).is_some()
}

/// The icon an item is drawn with.
enum ItemIcon {
    /// A server's share.
    Share,
    /// A folder with the first pictures it holds (#324).
    Pictures(Arc<RenderImage>),
    /// One of the user's own folders (Desktop, Downloads...), with Arke's icon for it (#915).
    Known(KnownFolder),
    /// A thumbnail, or an icon of its own: a program's, the one Windows has for its type, the one
    /// the user gave the folder.
    Own(Arc<RenderImage>),
    /// Arke's icon for its type.
    Type,
}

/// How one item looks (see the module docs).
pub(in crate::explorer) struct Decoration {
    /// The item, for the marks noted in tests.
    #[cfg(test)]
    item: Arc<str>,
    name: SharedString,
    icon: ItemIcon,
    /// A symlink or junction, which gets Explorer's shortcut arrow.
    link: bool,
    app: Option<Arc<RenderImage>>,
    cloud: Option<CloudStatus>,
    hidden: bool,
    cut: bool,
    tip: Option<SharedString>,
}

impl Explorer {
    /// What the items `items` of the folder shown (indexes into `entries`, named `names`) are
    /// decorated by; `images` are their pictures, and their icons are drawn `icon` wide.
    pub(super) fn marks(
        &mut self,
        entries: &[Entry],
        names: &[Arc<str>],
        items: impl Iterator<Item = usize> + Clone,
        images: Vec<Option<Arc<RenderImage>>>,
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Marks {
        let apps = self.badges_for(entries, items.clone(), &images, icon, cx);
        let here = self.current_path();
        Marks {
            shares: lists_shares(here),
            images,
            apps,
            known: self.known_folders(here, entries, items, cx),
            cut: self.cut_flags(names, cx),
            cut_off: Vec::new(),
            cloud: CloudMarks::Listed(
                here.is_some_and(|p| self.in_cloud(p)),
                self.cloud.snapshot(),
            ),
        }
    }

    /// What the search hits `hits`, named by their path below `root`, are decorated by.
    pub(super) fn hit_marks(
        &mut self,
        root: &Path,
        hits: &[Entry],
        cx: &mut Context<Self>,
    ) -> Marks {
        // "Search in this folder" looks in another folder than the one shown, and a search of the
        // whole PC has no root: no hit of theirs was scanned.
        let here = self.current_path() == Some(root);
        Marks {
            images: self.hit_icons(root, hits, cx),
            known: self.known_folders(Some(root), hits, 0..hits.len(), cx),
            cut: self.hits_cut(root, hits, cx),
            cloud: CloudMarks::Found(here && self.in_cloud(root), self.cloud.snapshot()),
            // The icons are too small for an app's badge, as in the other rows.
            ..Marks::default()
        }
    }

    /// The icons of their own that search hits show once loaded (a program's, the one the user
    /// gave a folder, Windows' for a type), as the rows of their folders do.
    fn hit_icons(
        &mut self,
        root: &Path,
        hits: &[Entry],
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<RenderImage>>> {
        let icon_px =
            crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        // Hits of a search of the whole PC (no root) are on any drive, the others on one.
        let allowed = (!root.as_os_str().is_empty()).then(|| self.media_ok(root, cx));
        let keys: Vec<Option<MediaKey>> = hits
            .iter()
            .map(|hit| {
                let path = root.join(&*hit.name);
                // The index may be behind on which files are only in the cloud, and reading one
                // for its icon would download it: there only the folder shown is sure.
                let sure = !is_nested(hit) || !self.in_cloud(&path);
                let read = sure && allowed.unwrap_or_else(|| self.media_ok(&path, cx));
                let key = if read {
                    MediaKey::at(path, hit, None)
                } else {
                    MediaKey::unread(root, hit, false)
                };
                key.map(|key| key.with_icon_px(icon_px))
            })
            .collect();
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        let view = cx.entity_id();
        self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|key| key.as_ref().and_then(|key| media.get(key)))
            .collect()
    }

    /// Which of the search hits are cut and not pasted yet: each is asked with its own folder,
    /// which the cut items are marked with. Nothing is, usually, and then none is asked.
    fn hits_cut(&self, root: &Path, hits: &[Entry], cx: &App) -> Vec<bool> {
        if !cx.has_global::<CutMarks>() {
            return Vec::new();
        }
        hits.iter()
            .map(|hit| {
                let name: Arc<str> = Arc::from(arke_core::tree::leaf(&hit.name));
                root.join(&*hit.name)
                    .parent()
                    .is_some_and(|dir| self.cut_flags_in(dir, &[name], cx) == [true])
            })
            .collect()
    }

    /// How `entry`, the `k`th item `marks` are of, looks.
    pub(in crate::explorer) fn decoration(
        &self,
        k: usize,
        entry: &Entry,
        marks: &Marks,
    ) -> Decoration {
        let image = marks.images.get(k).cloned().flatten();
        let icon = match (image, marks.known.get(k).copied().flatten()) {
            _ if marks.shares => ItemIcon::Share,
            // A plain folder only gets an image for its pictures: a custom icon makes it another
            // kind of folder, and a known folder shows its own icon.
            (Some(pictures), None) if MediaKey::shows_pictures(entry) => {
                ItemIcon::Pictures(pictures)
            }
            (Some(own), _) => ItemIcon::Own(own),
            (None, Some(kind)) if known_glyph(kind).is_some() => ItemIcon::Known(kind),
            (None, _) => ItemIcon::Type,
        };
        let cut_off = marks.cut_off.get(k).copied().unwrap_or(false);
        Decoration {
            #[cfg(test)]
            item: Arc::clone(&entry.name),
            name: self.shown_name_of(entry),
            icon,
            link: entry.is_link(),
            app: marks.apps.get(k).cloned().flatten(),
            cloud: marks.cloud.of(entry),
            hidden: entry.dimmed(),
            cut: marks.cut.get(k).copied().unwrap_or(false),
            tip: cut_off.then(|| whole_name(entry)),
        }
    }
}

/// The name a cut-off one's tooltip tells: the file's, extension included.
fn whole_name(entry: &Entry) -> SharedString {
    SharedString::from(&*entry.name)
}

impl Decoration {
    #[cfg(test)]
    fn drew(&self, mark: impl Into<String>) {
        drawn::mark(&self.item, mark);
    }

    /// With a tooltip if `cut_off` says the view cuts off the name shown, for a view that measures
    /// it here rather than in [`Marks::cut_off`].
    pub(in crate::explorer) fn tipped(
        mut self,
        entry: &Entry,
        cut_off: impl FnOnce(&str) -> bool,
    ) -> Self {
        if cut_off(&self.name) {
            self.tip = Some(whole_name(entry));
        }
        self
    }

    /// The name as shown: a folder's localized one (#370), without the extension while they are
    /// hidden, and never a shortcut's (#889).
    pub(in crate::explorer) fn name(&self) -> SharedString {
        #[cfg(test)]
        self.drew(format!("name: {}", self.name));
        self.name.clone()
    }

    /// The whole name, for the tooltip of one the view cuts off.
    pub(in crate::explorer) fn tip(&self) -> Option<SharedString> {
        #[cfg(test)]
        if self.tip.is_some() {
            self.drew("tooltip");
        }
        self.tip.clone()
    }

    /// `el`, the item's row or tile, in a hidden item's color if it is one, and translucent while
    /// it is cut.
    pub(in crate::explorer) fn dress<E: Styled>(&self, el: E) -> E {
        #[cfg(test)]
        {
            if self.hidden {
                self.drew("dimmed");
            }
            if self.cut {
                self.drew("cut");
            }
        }
        let el = el.text_color(if self.hidden {
            theme::text_subtle()
        } else {
            theme::text()
        });
        if self.cut { el.opacity(FADED) } else { el }
    }

    /// `picture`, which fills the item's tile on the photo wall, faded for a hidden item: the name
    /// only shows under the pointer there, so its color says nothing. One that is cut too is faded
    /// with its whole tile already.
    pub(super) fn fade_hidden<E: Styled>(&self, picture: E) -> E {
        if !self.hidden || self.cut {
            return picture;
        }
        #[cfg(test)]
        self.drew("faded picture");
        picture.opacity(FADED)
    }

    /// A link's shortcut arrow over a picture that fills its tile, as big as on an icon `icon`
    /// wide.
    pub(super) fn arrow_on_picture(&self, icon: Pixels) -> Option<Div> {
        self.link.then(|| {
            #[cfg(test)]
            self.drew("link arrow");
            div()
                .absolute()
                .left(theme::s_6())
                .bottom(theme::s_6())
                .child(link_arrow(icon))
        })
    }

    /// The item's own picture, if that is what it shows ([`ItemIcon::Own`]).
    pub(super) fn picture(&self) -> Option<&Arc<RenderImage>> {
        if let ItemIcon::Own(image) = &self.icon {
            Some(image)
        } else {
            None
        }
    }

    /// The item's icon, `icon` wide, or its thumbnail, `image` wide, on a display scaled by
    /// `scale`: with the shortcut arrow of a symlink or junction, and the icon of the app that
    /// opens it on one of Arke's own type icons (#280).
    pub(in crate::explorer) fn visual(
        &self,
        entry: &Entry,
        image: Pixels,
        icon: Pixels,
        scale: f32,
    ) -> AnyElement {
        #[cfg(test)]
        self.drew_icon(icon);
        let visual = match &self.icon {
            ItemIcon::Share => crate::assets::tinted(Icon::NetDrive, icon, theme::text_muted()),
            ItemIcon::Pictures(pictures) => folder_with_pictures(Arc::clone(pictures), icon),
            ItemIcon::Known(kind) => known_visual(entry, *kind, icon),
            ItemIcon::Own(own) => own_visual(Arc::clone(own), image, icon, scale),
            ItemIcon::Type => entry_icon(entry, icon),
        };
        let visual = if self.link {
            with_link_badge(visual, icon)
        } else {
            visual
        };
        with_app_badge(visual, self.app.clone(), icon)
    }

    #[cfg(test)]
    fn drew_icon(&self, icon: Pixels) {
        match &self.icon {
            ItemIcon::Share => self.drew("icon: share"),
            ItemIcon::Pictures(_) => self.drew("icon: pictures"),
            ItemIcon::Known(kind) => self.drew(format!("icon: {kind:?}")),
            ItemIcon::Own(_) => self.drew("icon: own"),
            ItemIcon::Type => self.drew("icon: type"),
        }
        if self.link {
            self.drew("link arrow");
        }
        if self.app.is_some() && super::cells::app_badge_side(icon).is_some() {
            self.drew("app badge");
        }
    }

    /// The cloud state after the name, like Explorer: a cloud for online-only; inside sync roots a
    /// check for local files, a filled one for "Always keep on this device", arrows while syncing
    /// and a warning for files that aren't synced. Hover names the state.
    pub(super) fn cloud_badge(&self, ix: usize) -> Option<Stateful<Div>> {
        use CloudStatus as S;
        let status = self.cloud?;
        #[cfg(test)]
        self.drew(format!("cloud: {status:?}"));
        let (icon, color, tip) = match status {
            S::OnlineOnly => (Icon::Cloud, theme::text_subtle(), t!("cloud.online_only")),
            S::Local => (Icon::CloudLocal, theme::synced(), t!("cloud.local")),
            S::Pinned => (Icon::CloudPinned, theme::synced(), t!("cloud.pinned")),
            S::Syncing => (Icon::CloudSyncing, theme::syncing(), t!("cloud.syncing")),
            S::NotSynced => (Icon::CloudError, theme::danger(), t!("cloud.not_synced")),
        };
        Some(
            div()
                .id(("cloud-badge", ix))
                .flex_none()
                .tooltip(crate::workspace::tooltip(tip.into_owned()))
                .child(
                    svg()
                        .path(icon.path())
                        .size(theme::icon())
                        .text_color(color),
                ),
        )
    }

    /// [`Self::cloud_badge`] for a tile, where a picture may lie under it: on a small round
    /// surface of its own, as the play mark is, so it reads on any photo.
    pub(super) fn cloud_on_tile(&self, ix: usize) -> Option<Stateful<Div>> {
        Some(
            self.cloud_badge(ix)?
                .size(theme::s_20())
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::R_FULL)
                .bg(theme::overlay())
                .shadow(theme::elev_tooltip()),
        )
    }
}

/// A known folder's icon (#915); the plain folder's for one without an icon of its own.
fn known_visual(entry: &Entry, kind: KnownFolder, icon: Pixels) -> AnyElement {
    known_folder_icon(kind, icon).map_or_else(
        || entry_icon(entry, icon),
        |known| {
            let name = Arc::clone(&entry.name);
            known
                .debug_selector(move || format!("known-icon:{name}:{kind:?}"))
                .into_any_element()
        },
    )
}

/// Tests: the marks the views drew of each item, noted where each is drawn, so a view that leaves
/// one out is told from one that draws it (the window has no text or opacity to read back).
#[cfg(test)]
pub(crate) mod drawn {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    /// The marks drawn, by the item's file name.
    pub(crate) type Drawn = BTreeMap<String, BTreeSet<String>>;

    thread_local! {
        static DRAWN: RefCell<Drawn> = RefCell::default();
    }

    /// `mark` was drawn of the item named `name` (a nested row's path stands for its file).
    pub(in crate::explorer) fn mark(name: &str, mark: impl Into<String>) {
        let item = arke_core::tree::leaf(name).to_owned();
        DRAWN.with_borrow_mut(|drawn| drawn.entry(item).or_default().insert(mark.into()));
    }

    /// What was drawn since it was last taken.
    pub(crate) fn take() -> Drawn {
        DRAWN.take()
    }
}
