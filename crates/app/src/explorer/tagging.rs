// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tags in a pane (#312): what the items drawn are tagged with, and which of them are lit.
//!
//! - An item's tags are drawn after its name as small bookmarks in the tags' colors
//!   (`view/tag_marks.rs`), looked up in the app-wide list ([`TagStore`]) as the rows are drawn:
//!   nothing is read from the disk for them, and with nothing tagged nothing is looked up.
//! - A tag is lit while the pointer rests on it, in the list in the corner or on an item, and
//!   for as long as it is pinned by a click there: the items that have it stay as they are and
//!   the others fade. A folder that has it further down stays too, and says how many.
//! - Several can be pinned; any of them is enough to be lit.

mod colors;
mod finder;
mod list;
mod places;
mod search;
mod sticking;

pub(crate) use colors::{OnPick, Pick, color_row};
pub(super) use finder::{Finder, Row};
pub(super) use list::{TagDrag, bind_keys, tag_over};
pub(super) use search::{Among, Listed, TagSearch, find, missing_info};
pub(super) use sticking::carried;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use arke_core::tags::{Tag, TagColor, TagId, TagItems, row_key};
use arke_core::{Entry, Gen, Location};
use gpui::{App, Context, SharedString, Window};

use super::Explorer;
use crate::settings::SettingsStore;
use crate::tags::TagStore;

/// How much shows of an item that has none of the tags lit.
const FADED: f32 = 0.26;

/// The pane's tags.
#[derive(Default)]
pub(crate) struct Tagging {
    /// The tag under the pointer, or the one the keyboard is on in the list.
    over: Option<TagId>,
    /// Where the pane was when the pointer came on that tag: going elsewhere takes the tag from
    /// under it, which nothing tells of (#2934).
    over_at: Option<Location>,
    /// Those clicked in the list, in that order.
    pinned: Vec<TagId>,
    glow: Glow,
    inside: RefCell<Inside>,
    places: places::LitPlaces,
    /// The listing whose changes the list of tags was told of.
    seen: Option<(Gen, u64)>,
    /// Held while the folder shown is being filled in with the tags of what came to it
    /// ([`TagStore::fill`]): letting go of it stops that.
    filling: Option<Arc<()>>,
    list: list::TagList,
    /// The press that is sticking the tag carried on what it is drawn over.
    stroke: Option<sticking::Stroke>,
    /// The pointer is over this pane, which draws the tag it carries.
    carries: bool,
}

/// The tags lit, and those lit before, which it fades over from.
#[derive(Default)]
struct Glow {
    now: Vec<TagId>,
    before: Vec<TagId>,
    since: Option<Instant>,
}

impl Glow {
    /// Lights `tags` from now on.
    fn turn(&mut self, tags: Vec<TagId>) {
        if self.now == tags {
            return;
        }
        self.before = std::mem::replace(&mut self.now, tags);
        self.since = crate::motion::enabled().then(Instant::now);
    }

    /// How far it is from the tags lit before to those lit now, from 0 to 1.
    fn progress(&mut self) -> f32 {
        let Some(since) = self.since else {
            return 1.;
        };
        let part = since.elapsed().as_secs_f32() / crate::motion::FAST.as_secs_f32();
        if part >= 1. {
            self.since = None;
            self.before.clear();
            return 1.;
        }
        part
    }
}

/// How many items below each folder drawn have a tag that is lit, counted once.
#[derive(Default)]
struct Inside {
    /// Of this state of the list, and these tags.
    of: (u64, Vec<TagId>),
    counts: HashMap<String, usize>,
}

/// What an item drawn shows of tags.
#[derive(Clone, Default)]
pub(in crate::explorer) struct ItemTags {
    /// Its tags, in the order they were given.
    pub(in crate::explorer) tags: Vec<Tag>,
    /// What it holds, for a folder that is lit only for that.
    pub(in crate::explorer) holds: Option<Holds>,
    /// How much of it shows, while others are lit.
    pub(in crate::explorer) shows: Option<f32>,
}

/// The items with a lit tag below a folder.
#[derive(Clone)]
pub(in crate::explorer) struct Holds {
    pub(in crate::explorer) count: usize,
    /// Of the first tag lit.
    pub(in crate::explorer) color: TagColor,
    /// Its name, when it is the only one.
    pub(in crate::explorer) tag: Option<SharedString>,
}

impl Holds {
    /// "5 “Later” inside", or where there is little room "5 inside".
    pub(in crate::explorer) fn text(&self, room: bool) -> String {
        match &self.tag {
            Some(tag) if room => {
                t!("tag.holds_named", count = self.count, tag = tag.to_string()).into_owned()
            }
            _ => t!("tag.holds", count = self.count).into_owned(),
        }
    }
}

/// The names of `tags`, one after another as the interface's language lists them.
pub(crate) fn names_of<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> String {
    let names: Vec<&str> = tags.into_iter().map(|tag| tag.name.as_str()).collect();
    names.join(&t!("tag.between"))
}

/// The tags of the items of a folder ([`Explorer::folder_tags`]).
pub(in crate::explorer) struct FolderTags<'a> {
    folder: String,
    items: &'a TagItems,
    known: &'a [Tag],
    /// The tags' names are written out after the names.
    pub(in crate::explorer) names: bool,
}

impl<'a> FolderTags<'a> {
    /// The tags of the item `name` there.
    pub(in crate::explorer) fn of(&self, name: &str) -> Vec<&'a Tag> {
        let known = self.known;
        self.items
            .of(&row_key(&self.folder, name))
            .iter()
            .filter_map(|id| known.iter().find(|tag| tag.id == *id))
            .collect()
    }
}

/// A mark of what the tags drawn after names come from, which changes when an item's tags, a
/// tag's name or how they are drawn does.
pub(in crate::explorer) fn tags_stamp(cx: &App) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Some(store) = TagStore::try_global(cx) {
        store.read(cx).items().revision().hash(&mut hasher);
    }
    if let Some(settings) = SettingsStore::try_global(cx) {
        let settings = &settings.read(cx).settings;
        (settings.tags_on, settings.tag_names).hash(&mut hasher);
        for tag in &settings.tags {
            tag.name.hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl ItemTags {
    /// "Tags: Work, Later", for its tooltip, the preview and screen readers.
    pub(in crate::explorer) fn words(&self) -> Option<String> {
        (!self.tags.is_empty()).then(|| t!("tag.on_item", tags = names_of(&self.tags)).into_owned())
    }
}

impl Tagging {
    /// The tags lit, or to be lit on the next frame.
    fn lit(&self) -> Vec<TagId> {
        let mut lit = self.pinned.clone();
        lit.extend(self.over.filter(|over| !lit.contains(over)));
        lit
    }
}

impl Explorer {
    /// Before each render: what is lit moves on, and tags deleted meanwhile are let go of.
    pub(super) fn sync_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_outside(cx);
        self.sync_tag_list(window, cx);
        self.follow_tags(cx);
        if self.tagging.over_at.is_some() && self.tagging.over_at != self.here() {
            self.tagging.over = None;
            self.tagging.over_at = None;
        }
        let tagging = &mut self.tagging;
        if !tagging.pinned.is_empty() || tagging.over.is_some() {
            let known = if crate::tags::on(cx) {
                crate::tags::tags(cx)
            } else {
                Vec::new()
            };
            let there = |id: &TagId| known.iter().any(|tag| tag.id == *id);
            tagging.pinned.retain(there);
            tagging.over = tagging.over.filter(there);
        }
        let lit = tagging.lit();
        tagging.glow.turn(lit);
        if tagging.glow.progress() < 1. {
            window.request_animation_frame();
        }
        self.sync_lit_places(cx);
    }

    /// What other programs did to the folder shown, as its listing tells it (`tags/outside.rs`).
    fn follow_outside(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref().filter(|model| model.complete) else {
            return;
        };
        let of = (model.generation, model.version);
        let seen = self.tagging.seen;
        if seen == Some(of) || !crate::tags::on(cx) {
            return;
        }
        let Some(store) = TagStore::try_global(cx) else {
            return;
        };
        let told = store.update(cx, |store, cx| {
            store.folder_listed(&model.path, &model.entries, cx)
        });
        if !told {
            return;
        }
        self.tagging.seen = Some(of);
        if seen.is_none_or(|(generation, _)| generation != of.0) {
            self.look_for_tagged(cx);
            self.tagging.filling = self.model.as_ref().and_then(|model| {
                store.update(cx, |store, cx| store.fill(&model.path, &model.entries, cx))
            });
        }
    }

    /// The folder shown was left, or tags were turned off: what is asked about it is no use.
    pub(super) fn stop_filling_tags(&mut self) {
        self.tagging.filling = None;
        self.tagging.seen = None;
    }

    /// Looks at the tagged items of the drive shown: some may be elsewhere by now.
    pub(super) fn look_for_tagged(&self, cx: &mut Context<Self>) {
        if crate::tags::on(cx)
            && let (Some(store), Some(path)) = (TagStore::try_global(cx), self.current_path())
        {
            store.update(cx, |store, cx| store.look_at_drive(path, cx));
        }
    }

    /// `delta` brings items to the folder shown, maybe with tags of their own.
    pub(super) fn tags_appeared(&self, delta: &arke_core::Delta, cx: &mut Context<Self>) {
        if let (true, Some(folder), Some(store)) = (
            crate::tags::on(cx) && !delta.upserts.is_empty(),
            self.current_path(),
            TagStore::try_global(cx),
        ) && !arke_core::site::off_disk(folder)
        {
            let paths = delta.upserts.iter().map(|entry| folder.join(&*entry.name));
            let paths = paths.collect();
            store.update(cx, |store, cx| store.appeared(paths, cx));
        }
    }

    /// The pointer is on `tag`, or left it.
    pub(super) fn point_at_tag(&mut self, tag: TagId, on: bool, cx: &mut Context<Self>) {
        // Leaving one for the next is told in either order.
        let over = if on && !cx.has_active_drag() {
            Some(tag)
        } else if !on && self.tagging.over == Some(tag) {
            None
        } else {
            return;
        };
        if self.tagging.over != over {
            self.tagging.over = over;
            self.tagging.over_at = over.and_then(|_| self.here());
            cx.notify();
        }
    }

    /// Keeps `tag` lit, or lets go of it.
    pub(super) fn pin_tag(&mut self, tag: TagId, cx: &mut Context<Self>) {
        let pinned = &mut self.tagging.pinned;
        if let Some(at) = pinned.iter().position(|id| *id == tag) {
            pinned.remove(at);
        } else {
            pinned.push(tag);
        }
        cx.notify();
    }

    /// Lets go of every tag pinned; `false` when none was.
    pub(super) fn unpin_tags(&mut self, cx: &mut Context<Self>) -> bool {
        if self.tagging.pinned.is_empty() {
            return false;
        }
        self.tagging.pinned.clear();
        self.tagging.over = None;
        cx.notify();
        true
    }

    /// What `entries`, named below `root`, show of tags; empty when none of them shows anything,
    /// as with nothing tagged. An empty `root`: they are named by their whole path.
    pub(in crate::explorer) fn tag_marks<'a>(
        &self,
        root: &Path,
        entries: impl Iterator<Item = &'a Entry>,
        cx: &App,
    ) -> Vec<ItemTags> {
        let (Some(store), Some(settings)) =
            (TagStore::try_global(cx), SettingsStore::try_global(cx))
        else {
            return Vec::new();
        };
        let items = store.read(cx).items();
        let settings = &settings.read(cx).settings;
        let glow = &self.tagging.glow;
        let dark = glow.now.is_empty() && glow.since.is_none();
        if !settings.tags_on || (items.is_empty() && dark) {
            return Vec::new();
        }
        let known = |id: TagId| settings.tags.iter().find(|tag| tag.id == id);
        let part = glow.since.map_or(1., |since| {
            (since.elapsed().as_secs_f32() / crate::motion::FAST.as_secs_f32()).min(1.)
        });
        let folder = arke_core::path::key(root);
        let mut inside = self.tagging.inside.borrow_mut();
        let of = (items.revision(), glow.now.clone());
        if inside.of != of {
            *inside = Inside {
                of,
                counts: HashMap::new(),
            };
        }
        entries
            .map(|entry| {
                let key = if folder.is_empty() {
                    arke_core::path::key(Path::new(&*entry.name))
                } else {
                    row_key(&folder, &entry.name)
                };
                let has = items.of(&key);
                let tags: Vec<Tag> = has.iter().filter_map(|id| known(*id)).cloned().collect();
                if dark {
                    return ItemTags {
                        tags,
                        ..ItemTags::default()
                    };
                }
                let own = |lit: &[TagId]| has.iter().any(|id| lit.contains(id));
                let count = if entry.is_dir_like() && !glow.now.is_empty() && !own(&glow.now) {
                    *inside
                        .counts
                        .entry(key)
                        .or_insert_with_key(|key| items.count_in(key, &glow.now))
                } else {
                    0
                };
                let holds = (count > 0)
                    .then(|| glow.now.first().and_then(|id| known(*id)))
                    .flatten()
                    .map(|tag| Holds {
                        count,
                        color: tag.color,
                        tag: (glow.now.len() == 1).then(|| tag.name.clone().into()),
                    });
                let shows = |lit: &[TagId], holds: bool| {
                    if lit.is_empty() || holds || own(lit) {
                        1.
                    } else {
                        FADED
                    }
                };
                let to = shows(&glow.now, count > 0);
                // What a folder held of the tags before isn't counted for a tenth of a second.
                let from = shows(&glow.before, entry.is_dir_like());
                let level = from + (to - from) * part;
                ItemTags {
                    tags,
                    holds,
                    shows: (level < 1.).then_some(level),
                }
            })
            .collect()
    }

    /// What the items of the folder at `root` have of tags after their names, for the List
    /// view's widths; `None` while none of them is tagged, so the rows aren't looked up.
    pub(in crate::explorer) fn folder_tags<'a>(root: &Path, cx: &'a App) -> Option<FolderTags<'a>> {
        let settings = &SettingsStore::try_global(cx)?.read(cx).settings;
        if !settings.tags_on {
            return None;
        }
        let items = TagStore::try_global(cx)?.read(cx).items();
        let folder = arke_core::path::key(root);
        items.directly_in(&folder).next()?;
        Some(FolderTags {
            folder,
            items,
            known: &settings.tags,
            names: settings.tag_names,
        })
    }

    /// The names of the tags of the item at `path`, for the preview pane.
    pub(super) fn tag_words(path: &Path, cx: &App) -> Option<String> {
        if !crate::tags::on(cx) {
            return None;
        }
        let store = TagStore::try_global(cx)?;
        let has = store.read(cx).items().of(&arke_core::path::key(path));
        if has.is_empty() {
            return None;
        }
        let known = crate::tags::tags(cx);
        let tags = has
            .iter()
            .filter_map(|id| known.iter().find(|tag| tag.id == *id));
        Some(names_of(tags)).filter(|names| !names.is_empty())
    }
}
