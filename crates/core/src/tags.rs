// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tags put on files and folders: the tags there are ([`Tag`]), which items have which
//! ([`TagItems`]), the file that remembers it, and what the copy kept with the item itself says
//! ([`Mark`]).
//!
//! What a folder's items are tagged with, how many below it have a tag, and which of its
//! subfolders hold some are all answered from memory: showing a folder never reads its files for
//! tags. An item is found by [`crate::path::key`], and by the file system's own number for it
//! ([`FileId`]) once it isn't where it was: moved by another program, on the same drive.
//!
//! The file is a journal, one JSON object a line, each saying what one item has from then on (or
//! that something moved). A change appends a line or a few however many items are tagged, and a
//! line cut off by a power cut loses only itself, as the next one starts on a line of its own. It is
//! written afresh once most of it is old, or some of it can't be read. It also says up to when each
//! folder's files were read for tags from elsewhere ([`CaughtUp`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::SystemTime;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::path::{child_key, key};
use crate::site::off_disk;

/// Longest name of a tag, in characters: it is read at a glance beside a file's name.
pub const NAME_MAX: usize = 20;

/// Which tag, whatever it is called.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct TagId(pub u32);

/// A tag's color: one of the set, which has a shade for each theme, or one the user mixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[expect(missing_docs, reason = "each color is what it is called")]
pub enum TagColor {
    #[default]
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Gray,
    /// `0xRRGGBB`
    Custom(u32),
}

impl TagColor {
    /// The set, in the order it is offered and new tags take it.
    pub const SET: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Teal => "teal",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
            Self::Custom(_) => "",
        }
    }
}

impl std::fmt::Display for TagColor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Custom(rgb) => write!(f, "#{rgb:06x}"),
            of_the_set => f.write_str(of_the_set.name()),
        }
    }
}

impl FromStr for TagColor {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        if let Some(hex) = text.strip_prefix('#') {
            return (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(hex, 16).ok())
                .flatten()
                .map(Self::Custom)
                .ok_or_else(|| format!("{text} is no color"));
        }
        Self::SET
            .into_iter()
            .find(|color| color.name() == text)
            .ok_or_else(|| format!("{text} is no color"))
    }
}

impl Serialize for TagColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TagColor {
    /// A color a later version knows and this one doesn't is the first of the set, not an error
    /// that loses the tag.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(text.parse().unwrap_or_default())
    }
}

/// A tag, as it is listed: the list's order is the user's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    /// Which one: what items refer to, so renaming it changes no item.
    pub id: TagId,
    /// What the user called it.
    pub name: String,
    /// Its color.
    #[serde(default)]
    pub color: TagColor,
}

/// `name` as a tag can be called: no leading or trailing blanks, one space between words, no
/// comma (it separates tags in a search and in the copy kept with a file on Linux) or double quote
/// (a search has them around a name with blanks), at most [`NAME_MAX`] characters. Empty when
/// nothing is left.
#[must_use]
pub fn clean_name(name: &str) -> String {
    let words: String = name
        .chars()
        .map(|c| {
            if matches!(c, ',' | '"') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(NAME_MAX).collect();
    cut.trim_end().to_owned()
}

/// Whether two names are the same tag's: whatever their case.
#[must_use]
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The tag called `name` (any case).
#[must_use]
pub fn named<'a>(tags: &'a [Tag], name: &str) -> Option<&'a Tag> {
    tags.iter().find(|tag| same_name(&tag.name, name))
}

/// The color a new tag takes: the one of the set the fewest `tags` have, the earliest of those.
#[must_use]
pub fn next_color(tags: &[Tag]) -> TagColor {
    TagColor::SET
        .into_iter()
        .min_by_key(|color| tags.iter().filter(|tag| tag.color == *color).count())
        .unwrap_or_default()
}

/// A tag as the copy kept with an item tells it: by name, as that copy may be read on another PC,
/// or after the settings that number the tags were lost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    /// The tag's name.
    pub name: String,
    /// Its color; `None` where only names are kept (Linux, where other programs read them too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<TagColor>,
}

/// What the copy kept with an item should say, given what it `says`: the `now` tags, and those of
/// others' (another program's, another user's of a shared folder) as they are. `ours` tells
/// whether a name is of a tag of this user.
#[must_use]
pub fn merged(says: &[Mark], now: &[Mark], ours: impl Fn(&str) -> bool) -> Vec<Mark> {
    let others = says
        .iter()
        .filter(|mark| !ours(&mark.name) && !now.iter().any(|m| same_name(&m.name, &mark.name)));
    now.iter().chain(others).cloned().collect()
}

/// `marks` as they are kept with an item on Windows.
#[must_use]
pub fn mark_text(marks: &[Mark]) -> String {
    serde_json::to_string(marks).unwrap_or_default()
}

/// What [`mark_text`] wrote, read back; nothing from what it didn't write.
#[must_use]
pub fn read_mark_text(text: &[u8]) -> Vec<Mark> {
    let marks: Vec<Mark> = serde_json::from_slice(text).unwrap_or_default();
    cleaned(marks)
}

/// `marks` as names separated by commas: `user.xdg.tags`, which other Linux programs share.
#[must_use]
pub fn mark_names(marks: &[Mark]) -> String {
    let names: Vec<&str> = marks.iter().map(|mark| mark.name.as_str()).collect();
    names.join(",")
}

/// What `user.xdg.tags` says.
#[must_use]
pub fn read_mark_names(text: &str) -> Vec<Mark> {
    let marks = text.split(',').map(|name| Mark {
        name: name.to_owned(),
        color: None,
    });
    cleaned(marks.collect())
}

/// `marks` with names a tag can have, each once.
fn cleaned(marks: Vec<Mark>) -> Vec<Mark> {
    let mut clean: Vec<Mark> = Vec::new();
    for mark in marks {
        let name = clean_name(&mark.name);
        if !name.is_empty() && !clean.iter().any(|m| same_name(&m.name, &name)) {
            clean.push(Mark {
                name,
                color: mark.color,
            });
        }
    }
    clean
}

/// The file system's own number for a file or folder, which stays when it is renamed or moved
/// on its drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    /// The drive's serial number.
    pub volume: u64,
    /// The item's number on it.
    pub item: u128,
}

impl Serialize for FileId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{:x}:{:x}", self.volume, self.item))
    }
}

impl<'de> Deserialize<'de> for FileId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.split_once(':')
            .and_then(|(volume, item)| {
                Some(Self {
                    volume: u64::from_str_radix(volume, 16).ok()?,
                    item: u128::from_str_radix(item, 16).ok()?,
                })
            })
            .ok_or_else(|| serde::de::Error::custom("no file number"))
    }
}

/// A tagged item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Where it is, as written.
    pub path: PathBuf,
    /// Its tags; never empty.
    pub tags: Vec<TagId>,
    /// Its number, when the file system told.
    pub file: Option<FileId>,
    /// It isn't there: deleted, and maybe coming back (the Recycle Bin, an undo). It counts for
    /// nothing meanwhile.
    pub gone: bool,
}

impl Item {
    /// Whether it has any of `tags`.
    #[must_use]
    pub fn has_any(&self, tags: &[TagId]) -> bool {
        self.tags.iter().any(|tag| tags.contains(tag))
    }
}

/// One line of the journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Line {
    /// An item has these tags from here on; none: it is forgotten.
    Has {
        /// The item.
        path: PathBuf,
        /// Its tags.
        tags: Vec<TagId>,
        /// Its number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<FileId>,
        /// See [`Item::gone`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        gone: bool,
    },
    /// Items, and what is tagged below them, are somewhere else now.
    Moved {
        /// Where each was and is, all moved at once: two may have taken each other's name.
        moved: Vec<(PathBuf, PathBuf)>,
    },
    /// A tag as it is now, so what the items have is still told if the settings, which hold the
    /// tags, are lost.
    Tag {
        /// The tag.
        tag: Tag,
    },
    /// See [`CaughtUp::begun`].
    Begun {
        /// When that was.
        begun: SystemTime,
    },
    /// See [`CaughtUp::folders`].
    CaughtUp {
        /// The folder.
        folder: FileId,
        /// Up to when its files were read.
        to: SystemTime,
    },
}

/// How far the files of each folder were read for tags that came with them from elsewhere: what
/// changed or came after that is still to be read, however long this program was closed. A folder
/// has its own time, so one that isn't opened for a year misses nothing of that year, and one
/// left before all its files were read goes on where it stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaughtUp {
    /// When tags began to be kept here: from then on, for a folder never read.
    pub begun: Option<SystemTime>,
    /// By the folder's number, which stays when it is renamed and is another for another stick
    /// under the same letter.
    pub folders: HashMap<FileId, SystemTime>,
}

impl CaughtUp {
    /// The time after which a change in `folder` hasn't been read, as of `now`. A time later than
    /// `now` was told by a clock since set back, and is worth nothing.
    #[must_use]
    pub fn since(&self, folder: FileId, now: SystemTime) -> SystemTime {
        let to = self.folders.get(&folder).copied();
        to.filter(|to| *to <= now)
            .or_else(|| self.begun.filter(|begun| *begun <= now))
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// Everything in `folder` that changed up to `to` was read. Returns whether that is further
    /// than before.
    pub fn read_to(&mut self, folder: FileId, to: SystemTime, now: SystemTime) -> bool {
        let further = to > self.since(folder, now);
        if further {
            self.folders.insert(folder, to);
        }
        further
    }

    /// All of it, for the journal.
    pub fn lines(&self) -> impl Iterator<Item = Line> {
        let begun = self.begun.map(|begun| Line::Begun { begun });
        let folders = self.folders.iter();
        begun
            .into_iter()
            .chain(folders.map(|(folder, to)| Line::CaughtUp {
                folder: *folder,
                to: *to,
            }))
    }
}

/// Which items have which tags. Every change is noted for the journal ([`Self::take_lines`]).
#[derive(Debug, Default)]
pub struct TagItems {
    /// By [`key`], so what is below a folder is one stretch of it.
    items: BTreeMap<String, Item>,
    /// Goes up with every change: what was worked out from the items holds as long as it stays.
    revision: u64,
    lines: Vec<Line>,
}

/// What items had before a change, to put back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Before(Vec<(PathBuf, Vec<TagId>)>);

impl Before {
    /// How many items were changed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether nothing was changed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The items changed.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|(path, _)| path.as_path())
    }

    /// Takes in a `later` change, so both are put back at once: an item in both goes back to what
    /// it had before the first.
    pub fn and(&mut self, later: Self) {
        let earlier: HashSet<String> = self.0.iter().map(|(path, _)| key(path)).collect();
        let new = |(path, _): &(PathBuf, Vec<TagId>)| !earlier.contains(&key(path));
        self.0.extend(later.0.into_iter().filter(new));
    }

    /// Without the items that have in `items` what they had: changed there and back.
    pub fn settle(&mut self, items: &TagItems) {
        self.0.retain(|(path, tags)| items.of(&key(path)) != tags);
    }

    /// How many of the items didn't have `tag` before.
    #[must_use]
    pub fn without(&self, tag: TagId) -> usize {
        self.0.iter().filter(|(_, had)| !had.contains(&tag)).count()
    }
}

/// What separates names in the keys below the folder keyed `folder`.
fn separator(folder: &str) -> char {
    if off_disk(Path::new(folder)) {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    }
}

/// What the key of everything below the folder keyed `folder` starts with.
fn below(folder: &str) -> String {
    let sep = separator(folder);
    if folder.ends_with(sep) {
        folder.to_owned()
    } else {
        format!("{folder}{sep}")
    }
}

impl TagItems {
    /// See the field: compared, never counted with.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether nothing is tagged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The tags of the item keyed `key` ([`crate::path::key`]); none for one that has none, or is
    /// gone: what is there under its name may be another.
    #[must_use]
    pub fn of(&self, key: &str) -> &[TagId] {
        self.items
            .get(key)
            .filter(|item| !item.gone)
            .map_or(&[], |item| &item.tags)
    }

    /// The item keyed `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Item> {
        self.items.get(key)
    }

    /// Every tagged item, by key.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Item)> {
        self.items.iter().map(|(key, item)| (key.as_str(), item))
    }

    /// [`Self::all_inside`] without those that are gone.
    fn inside<'a>(&'a self, folder: &str) -> impl Iterator<Item = (&'a str, &'a Item)> {
        self.all_inside(folder).filter(|(_, item)| !item.gone)
    }

    /// The tagged items below the folder keyed `folder`, at any depth, with the rest of their
    /// key: `sub\file.txt`.
    fn all_inside<'a>(&'a self, folder: &str) -> impl Iterator<Item = (&'a str, &'a Item)> {
        let start = below(folder);
        let cut = start.len();
        self.items
            .range(start.clone()..)
            .take_while(move |(key, _)| key.starts_with(&start))
            .map(move |(key, item)| (&key[cut..], item))
    }

    /// The items directly in the folder keyed `folder`, those that are gone too, by name as in
    /// their key.
    pub fn directly_in<'a>(&'a self, folder: &str) -> impl Iterator<Item = (&'a str, &'a Item)> {
        let sep = separator(folder);
        self.all_inside(folder)
            .filter(move |(rest, _)| !rest.contains(sep))
    }

    /// Where the items below the folder keyed `folder` are, at any depth, those that are gone too,
    /// and their numbers.
    #[must_use]
    pub fn all_below(&self, folder: &str) -> Vec<(PathBuf, Option<FileId>)> {
        self.all_inside(folder)
            .map(|(_, item)| (item.path.clone(), item.file))
            .collect()
    }

    /// How many items below the folder keyed `folder` have each tag, at any depth.
    #[must_use]
    pub fn totals_in(&self, folder: &str) -> HashMap<TagId, usize> {
        let mut totals = HashMap::new();
        for (_, item) in self.inside(folder) {
            for tag in &item.tags {
                *totals.entry(*tag).or_default() += 1;
            }
        }
        totals
    }

    /// How many items have each tag, anywhere.
    #[must_use]
    pub fn totals(&self) -> HashMap<TagId, usize> {
        let mut totals = HashMap::new();
        for item in self.items.values().filter(|item| !item.gone) {
            for tag in &item.tags {
                *totals.entry(*tag).or_default() += 1;
            }
        }
        totals
    }

    /// The keys of the items below the folder keyed `folder` that have any of `tags`, and of the
    /// folders on the way to them, each with the first of `tags` it has or holds.
    #[must_use]
    pub fn lit_below(&self, folder: &str, tags: &[TagId]) -> HashMap<String, TagId> {
        let sep = separator(folder);
        let start = below(folder);
        let mut lit = HashMap::new();
        for (rest, item) in self.inside(folder) {
            let Some(tag) = tags.iter().find(|tag| item.tags.contains(tag)) else {
                continue;
            };
            // A folder comes before what is in it: its own tag stays.
            for (at, _) in rest.match_indices(sep) {
                lit.entry(format!("{start}{}", &rest[..at])).or_insert(*tag);
            }
            lit.insert(format!("{start}{rest}"), *tag);
        }
        lit
    }

    /// How many items below the folder keyed `folder` have any of `tags`, at any depth.
    #[must_use]
    pub fn count_in(&self, folder: &str, tags: &[TagId]) -> usize {
        self.inside(folder)
            .filter(|(_, item)| item.has_any(tags))
            .count()
    }

    /// The items with any of `tags`, below the folder keyed `folder` when given, that are there
    /// as far as is known.
    #[must_use]
    pub fn with_any(&self, tags: &[TagId], folder: Option<&str>) -> Vec<PathBuf> {
        let found: Vec<&Item> = match folder {
            Some(folder) => self
                .inside(folder)
                .filter(|(_, item)| item.has_any(tags))
                .map(|(_, item)| item)
                .collect(),
            None => self
                .items
                .values()
                .filter(|item| !item.gone && item.has_any(tags))
                .collect(),
        };
        found.into_iter().map(|item| item.path.clone()).collect()
    }

    /// The items that have a tag of each of `wanted`, below the folder keyed `folder` when given,
    /// that are there as far as is known.
    #[must_use]
    pub fn having(&self, wanted: &[Vec<TagId>], folder: Option<&str>) -> Vec<PathBuf> {
        let has = |item: &&Item| !item.gone && wanted.iter().all(|tags| item.has_any(tags));
        let paths = |item: &Item| item.path.clone();
        match folder {
            Some(folder) => {
                let inside = self.all_inside(folder).map(|(_, item)| item);
                inside.filter(has).map(paths).collect()
            }
            None => self.items.values().filter(has).map(paths).collect(),
        }
    }

    /// The names, as in their key, of the items directly in the folder keyed `folder` that have a
    /// tag of each of `wanted`.
    #[must_use]
    pub fn names_having(&self, wanted: &[Vec<TagId>], folder: &str) -> HashSet<String> {
        self.directly_in(folder)
            .filter(|(_, item)| !item.gone && wanted.iter().all(|tags| item.has_any(tags)))
            .map(|(name, _)| name.to_owned())
            .collect()
    }

    /// Gives `path` exactly `tags`.
    fn put(&mut self, path: &Path, tags: Vec<TagId>) {
        let key = key(path);
        let file = self.items.get(&key).and_then(|item| item.file);
        self.lines.push(Line::Has {
            path: path.to_path_buf(),
            tags: tags.clone(),
            file,
            gone: false,
        });
        if tags.is_empty() {
            self.items.remove(&key);
        } else {
            let item = Item {
                path: path.to_path_buf(),
                tags,
                file,
                gone: false,
            };
            self.items.insert(key, item);
        }
        self.revision += 1;
    }

    /// Puts `tag` on `paths`, or takes it off them (`on`). What they had is returned, of those
    /// that changed.
    pub fn set<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a Path>,
        tag: TagId,
        on: bool,
    ) -> Before {
        let mut before = Vec::new();
        for path in paths {
            let had = self.of(&key(path)).to_vec();
            if had.contains(&tag) == on {
                continue;
            }
            let mut tags = had.clone();
            if on {
                tags.push(tag);
            } else {
                tags.retain(|t| *t != tag);
            }
            self.put(path, tags);
            before.push((path.to_path_buf(), had));
        }
        Before(before)
    }

    /// Puts back what a change was made from. What the items had until now is returned: undoing
    /// this in turn makes the change again.
    pub fn undo(&mut self, before: &Before) -> Before {
        let mut now = Vec::new();
        for (path, tags) in &before.0 {
            now.push((path.clone(), self.of(&key(path)).to_vec()));
            self.put(path, tags.clone());
        }
        Before(now)
    }

    /// Takes `tag` off every item: the tag is deleted.
    pub fn drop_tag(&mut self, tag: TagId) -> Before {
        let tagged: Vec<PathBuf> = self
            .items
            .values()
            .filter(|item| item.tags.contains(&tag))
            .map(|item| item.path.clone())
            .collect();
        self.set(tagged.iter().map(PathBuf::as_path), tag, false)
    }

    /// The item at `path` and what is below it: their keys.
    fn at_and_below(&self, path: &Path) -> Vec<String> {
        let folder = key(path);
        let start = below(&folder);
        let own = self.items.contains_key(&folder).then(|| folder.clone());
        own.into_iter()
            .chain(
                self.items
                    .range(start.clone()..)
                    .take_while(|(key, _)| key.starts_with(&start))
                    .map(|(key, _)| key.clone()),
            )
            .collect()
    }

    /// Items were moved, or renamed: each was at the first path and is at the second, with what
    /// is tagged below it. A tagged one takes the place of what it replaced. Where they are now
    /// is returned, of those that have tags.
    pub fn moved(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
        let tagged: Vec<(PathBuf, PathBuf)> = pairs
            .iter()
            .filter(|(from, _)| !self.at_and_below(from).is_empty())
            .cloned()
            .collect();
        if tagged.is_empty() {
            return Vec::new();
        }
        let now = self.rebase(&tagged);
        self.lines.push(Line::Moved { moved: tagged });
        self.revision += 1;
        now
    }

    fn rebase(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
        // All are taken out first: one may go where another was.
        let mut taken: Vec<Item> = Vec::new();
        for (from, to) in pairs {
            for key in self.at_and_below(from) {
                if let Some(item) = self.items.remove(&key) {
                    let path = onto(&item.path, from, to);
                    taken.push(Item { path, ..item });
                }
            }
        }
        let now = taken.iter().map(|item| item.path.clone()).collect();
        for item in taken {
            self.items.insert(key(&item.path), item);
        }
        now
    }

    /// The item at `from` was copied to `to`: the copy, and what is below it, has the same tags.
    /// Where the copies are is returned, of those that have tags.
    pub fn copied(&mut self, from: &Path, to: &Path) -> Vec<PathBuf> {
        let mut copies = Vec::new();
        for source in self.at_and_below(from) {
            let Some(item) = self.items.get(&source).filter(|item| !item.gone) else {
                continue;
            };
            let path = onto(&item.path, from, to);
            let tags = item.tags.clone();
            self.items.remove(&key(&path));
            self.put(&path, tags);
            copies.push(path);
        }
        copies
    }

    /// The item at `path`, with what is below it, was deleted and may come back, or has (`gone`
    /// no more).
    pub fn set_gone(&mut self, path: &Path, gone: bool) {
        for key in self.at_and_below(path) {
            if let Some(item) = self.items.get_mut(&key)
                && item.gone != gone
            {
                item.gone = gone;
                self.lines.push(line_of(item));
                self.revision += 1;
            }
        }
    }

    /// The item at `path`, with what is below it, is no more.
    pub fn forget(&mut self, path: &Path) {
        for key in self.at_and_below(path) {
            if let Some(item) = self.items.remove(&key) {
                self.lines.push(Line::Has {
                    path: item.path,
                    tags: Vec::new(),
                    file: None,
                    gone: false,
                });
                self.revision += 1;
            }
        }
    }

    /// The file system's number for the item at `path`, told after it was tagged. No change to
    /// what is shown.
    pub fn numbered(&mut self, path: &Path, file: FileId) {
        if let Some(item) = self.items.get_mut(&key(path))
            && item.file != Some(file)
        {
            item.file = Some(file);
            self.lines.push(line_of(item));
        }
    }

    /// The journal's lines since the last call: what is to be appended to it.
    pub fn take_lines(&mut self) -> Vec<Line> {
        std::mem::take(&mut self.lines)
    }

    /// Reads a journal, `text`. What can't be read of it is passed over. The tags as it last told
    /// them come along, by id.
    #[must_use]
    pub fn read(text: &str) -> Read {
        let mut read = Read::default();
        let mut lines = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .peekable();
        while let Some(line) = lines.next() {
            read.lines += 1;
            match serde_json::from_str::<Line>(line) {
                Ok(Line::Has {
                    path,
                    tags,
                    file,
                    gone,
                }) => {
                    let key = key(&path);
                    if tags.is_empty() {
                        read.items.items.remove(&key);
                    } else {
                        let item = Item {
                            path,
                            tags,
                            file,
                            gone,
                        };
                        read.items.items.insert(key, item);
                    }
                }
                Ok(Line::Moved { moved }) => {
                    read.items.rebase(&moved);
                }
                Ok(Line::Tag { tag }) => {
                    read.tags.retain(|t| t.id != tag.id);
                    read.tags.push(tag);
                }
                Ok(Line::Begun { begun }) => read.caught_up.begun = Some(begun),
                Ok(Line::CaughtUp { folder, to }) => {
                    read.caught_up.folders.insert(folder, to);
                }
                // Whole, and of a kind this version doesn't know.
                Err(_) if serde_json::from_str::<IgnoredAny>(line).is_ok() => {
                    read.unknown.push(line.to_owned());
                }
                Err(_) if lines.peek().is_none() && !text.ends_with('\n') => {
                    read.torn = true;
                    log::info!("the last line of the tags was cut off");
                }
                Err(err) => {
                    read.unread += 1;
                    log::warn!("a line of the tags can't be read: {err}");
                }
            }
        }
        read
    }

    /// The journal written afresh: what `tags` are, what the items have and how far their folders
    /// were read, nothing older.
    #[must_use]
    pub fn write(&self, tags: &[Tag], caught_up: &CaughtUp) -> String {
        let tags = tags.iter().cloned().map(|tag| Line::Tag { tag });
        let items = self.items.values().map(line_of);
        lines_text(tags.chain(items).chain(caught_up.lines()))
    }
}

/// `path`, which is `from` or below it, with `to` in the place of `from`.
fn onto(path: &Path, from: &Path, to: &Path) -> PathBuf {
    let rest: PathBuf = path.components().skip(from.components().count()).collect();
    if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    }
}

fn line_of(item: &Item) -> Line {
    Line::Has {
        path: item.path.clone(),
        tags: item.tags.clone(),
        file: item.file,
        gone: item.gone,
    }
}

/// `lines` as the journal has them, each ended by a line break.
pub fn lines_text(lines: impl IntoIterator<Item = Line>) -> String {
    let mut text = String::new();
    for line in lines {
        match serde_json::to_string(&line) {
            Ok(json) => {
                text.push_str(&json);
                text.push('\n');
            }
            Err(err) => log::warn!("a tagged item can't be written down: {err}"),
        }
    }
    text
}

/// A journal, read.
#[derive(Debug, Default)]
pub struct Read {
    /// What the items have.
    pub items: TagItems,
    /// The tags as the journal last told them.
    pub tags: Vec<Tag>,
    /// How far each folder's files were read.
    pub caught_up: CaughtUp,
    /// How many lines it has.
    pub lines: usize,
    /// How many of them couldn't be read, those below aside.
    pub unread: usize,
    /// Its last line was cut off as it was written: that change is lost, and nothing before it.
    pub torn: bool,
    /// Lines a later version wrote, as they are: written afresh, the journal keeps them.
    pub unknown: Vec<String>,
}

impl Read {
    /// Whether the journal is worth writing afresh: more of it is old than not.
    #[must_use]
    pub fn mostly_old(&self) -> bool {
        let times = self.caught_up.lines().count();
        let new = self.items.items.len() + self.tags.len() + times + self.unknown.len();
        self.lines > 2 * new
    }
}

/// The key of `name` in the folder keyed `folder`, as [`TagItems::of`] takes it: for a list's
/// rows, whose folder is keyed once.
#[must_use]
pub fn row_key(folder: &str, name: &str) -> String {
    if off_disk(Path::new(folder)) {
        format!("{}{name}", below(folder))
    } else {
        child_key(folder, name)
    }
}

#[cfg(test)]
mod tests;
