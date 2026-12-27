// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Saved workspaces: a named set of tabs (with their split panes and folders) to come back to,
//! like "Work" or "Photos". Opening one replaces the open tabs. A window's pinned tabs belong to
//! its workspace, like the others; what should be there in every workspace is a favorite.
//!
//! A workspace may keep up with the window that shows it (`auto`, on for those saved since 0.15),
//! or stay as it was saved until it is updated. Tabs in no workspace are kept too when a window
//! leaves them for one ([`Workspaces::unsaved`]).
//!
//! Stored in its own file, `%APPDATA%\Arke\workspaces.json`, next to `settings.json` (like
//! `folder_views.json`): the entries are this computer's paths, so they stay out of settings
//! export and import, and a damaged file only loses the saved workspaces. The file is read and
//! written on background threads only (`json_store.rs`): soon after a change the user made, and
//! what a workspace picked up by itself with the last session ([`WorkspaceStore::follow`]).

use std::path::PathBuf;
use std::time::Duration;

use arke_core::tags::TagColor;
use gpui::{AnyElement, App, AppContext, Context, Entity, Global, Pixels, Subscription};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::json_store::{self, JsonFile, JsonStore, Parsed};
use crate::settings::{Session, SessionSplit, SessionTab, SettingsStore};
use crate::workspace_icon::{self, WorkspaceIcon};

/// A burst of changes (renaming twice, deleting a few) becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(300);
/// Written into the file so a later format can tell old files apart. Files before 2 are from when
/// pinned tabs stayed open in every workspace ([`Workspaces::add_pinned`]).
const FILE_VERSION: u32 = 2;
/// Longest name kept; the list is a menu, not a document.
pub(crate) const NAME_MAX: usize = 60;

/// One saved workspace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedWorkspace {
    pub(crate) name: String,
    pub(crate) tabs: Vec<SessionTab>,
    /// The tab that was active when it was saved.
    #[serde(default)]
    pub(crate) active: usize,
    /// Tabs on top: the window's two sides, when it had them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) split: Option<SessionSplit>,
    /// It takes the tabs of the window that shows it as they change (#1064). Off for those saved
    /// before 0.15, which people open to get back to where they started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) auto: bool,
    /// Shown instead of the first letter of its name.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known"
    )]
    pub(crate) icon: Option<WorkspaceIcon>,
    /// The color of its letter, dot or glyph. `None` in those saved before they had one: it goes
    /// by the name ([`Self::color`]).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known"
    )]
    color: Option<TagColor>,
}

/// An icon or a color a later version knows and this one doesn't is none, not a workspace lost.
fn known<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value(value).ok())
}

impl SavedWorkspace {
    /// Its color.
    pub(crate) fn color(&self) -> TagColor {
        self.color
            .unwrap_or_else(|| workspace_icon::color_of_name(&self.name))
    }

    /// Gives it an icon and a color.
    pub(crate) fn set_look(&mut self, (icon, color): (Option<WorkspaceIcon>, TagColor)) {
        self.icon = icon;
        self.color = Some(color);
    }

    /// Its icon, `size` wide.
    pub(crate) fn draw(&self, size: Pixels) -> AnyElement {
        workspace_icon::draw(&self.name, self.icon.as_ref(), self.color(), size)
    }

    /// Its tabs as a window restores them, shown as this workspace.
    pub(crate) fn session(&self) -> Session {
        Session {
            tabs: self.tabs.clone(),
            active: self.active,
            workspace: Some(crate::settings::SessionWorkspace {
                name: self.name.clone(),
                tabs: (0..self.tabs.len()).collect(),
                other: serde_json::Map::new(),
            }),
            split: self.split.clone(),
            other: serde_json::Map::new(),
        }
    }

    /// Whether it has what `tab` shows in a pinned tab.
    pub(crate) fn has_pinned(&self, tab: &SessionTab) -> bool {
        self.tabs.iter().any(|t| t.pinned && t.shows_same(tab))
    }

    /// Takes the tabs of a window. Returns whether that changed anything.
    fn take_tabs(&mut self, session: &Session) -> bool {
        if self.tabs == session.tabs && self.active == session.active && self.split == session.split
        {
            return false;
        }
        self.tabs.clone_from(&session.tabs);
        self.active = session.active;
        self.split.clone_from(&session.split);
        true
    }
}

/// Puts `tabs` before `into`'s own, whose active tab and sides stay the ones they were. On a
/// window with two sides they are on the left one.
fn put_in_front(tabs: Vec<SessionTab>, into: &mut SavedWorkspace) {
    let by = tabs.len();
    into.tabs.splice(0..0, tabs);
    into.active += by;
    if let Some(split) = into.split.as_mut() {
        split.right_from += by;
        split.shown = split.shown.map(|ix| ix + by);
    }
}

/// Why a name can't be used. Display is the localized message shown under the name field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum NameProblem {
    #[error("{}", rust_i18n::t!("workspaces.name_empty"))]
    Empty,
    #[error("{}", rust_i18n::t!("workspaces.name_taken"))]
    Taken,
}

/// The name as it will be stored: trimmed, inner runs of whitespace kept, capped at [`NAME_MAX`].
pub(crate) fn clean_name(name: &str) -> String {
    name.trim()
        .chars()
        .take(NAME_MAX)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The saved workspaces in the order they were first saved, without GPUI or files.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Workspaces {
    list: Vec<SavedWorkspace>,
    /// The tabs a window was on, in no workspace, when it went to one: kept without asking, so
    /// switching never loses any.
    unsaved: Option<Session>,
}

impl Workspaces {
    pub(crate) fn list(&self) -> &[SavedWorkspace] {
        &self.list
    }

    /// The tabs kept that are in no workspace.
    pub(crate) const fn unsaved(&self) -> Option<&Session> {
        self.unsaved.as_ref()
    }

    /// Keeps the tabs of a window that goes to a workspace from none. Those another window left
    /// stay: the new ones go after them, but for the folders already there.
    pub(crate) fn keep_unsaved(&mut self, session: &Session) {
        let Some(kept) = self.unsaved.as_mut() else {
            self.unsaved = (!session.tabs.is_empty()).then(|| Session {
                workspace: None,
                ..session.clone()
            });
            return;
        };
        // On the left of two sides, as every tab without a side of its own.
        let mut at = (kept.split.as_ref()).map_or(kept.tabs.len(), |split| split.right_from);
        for tab in &session.tabs {
            let there = |t: &SessionTab| {
                t.shows_same(tab) && (tab.searches.is_empty() || t.searches == tab.searches)
            };
            if kept.tabs.iter().any(there) {
                continue;
            }
            kept.tabs.insert(at, tab.clone());
            let moved = |ix: usize| ix + usize::from(ix >= at);
            kept.active += usize::from(kept.active >= at);
            if let Some(split) = kept.split.as_mut() {
                split.right_from += 1;
                split.shown = split.shown.map(moved);
            }
            at += 1;
        }
    }

    /// Takes the kept tabs out: a window opens them, or they are deleted.
    pub(crate) const fn take_unsaved(&mut self) -> Option<Session> {
        self.unsaved.take()
    }

    /// Puts the kept tabs back after they were deleted (Undo), with any kept since.
    pub(crate) fn put_back_unsaved(&mut self, session: Session) {
        let since = self.unsaved.replace(session);
        if let Some(since) = since {
            self.keep_unsaved(&since);
        }
    }

    /// The window showing the workspace `name` has these tabs now: kept in it when it keeps up
    /// with its window. Returns whether it changed.
    pub(crate) fn follow(&mut self, name: &str, session: &Session) -> bool {
        !session.tabs.is_empty()
            && (self.list.iter_mut())
                .find(|w| w.auto && same_name(&w.name, name))
                .is_some_and(|w| w.take_tabs(session))
    }

    /// Changes the workspace called `name`, for its icon and whether it keeps up.
    pub(crate) fn change(&mut self, name: &str, f: impl FnOnce(&mut SavedWorkspace)) {
        if let Some(w) = self.list.iter_mut().find(|w| same_name(&w.name, name)) {
            f(w);
        }
    }

    /// The tabs pinned when Arke still kept them open in every workspace go into each one, so no
    /// workspace is without them now that they belong to one. Once, on reading an older file.
    fn add_pinned(&mut self, pinned: &[SessionTab]) {
        for saved in &mut self.list {
            let missing: Vec<SessionTab> = pinned
                .iter()
                .filter(|tab| !saved.has_pinned(tab))
                .cloned()
                .collect();
            put_in_front(missing, saved);
        }
    }

    /// Adds what the file holds to what was saved before it was read.
    fn add_read(&mut self, read: Self) {
        let new = std::mem::replace(self, read);
        for saved in new.list {
            match (self.list.iter_mut()).find(|w| same_name(&w.name, &saved.name)) {
                Some(old) => *old = saved,
                None => self.list.push(saved),
            }
        }
        if let Some(unsaved) = new.unsaved {
            self.keep_unsaved(&unsaved);
        }
    }

    fn to_file(&self) -> StoredFile {
        StoredFile {
            version: FILE_VERSION,
            workspaces: self.list.clone(),
            unsaved: self.unsaved.clone(),
        }
    }

    /// The workspace called `name` (any case).
    pub(crate) fn get(&self, name: &str) -> Option<&SavedWorkspace> {
        self.list.iter().find(|w| same_name(&w.name, name))
    }

    /// The color a new workspace takes: one no other has, while there is one. Those with a picture
    /// don't show theirs. The first ones are far apart, as most people have a few.
    pub(crate) fn free_color(&self) -> TagColor {
        const ORDER: [TagColor; TagColor::SET.len()] = [
            TagColor::Blue,
            TagColor::Orange,
            TagColor::Purple,
            TagColor::Teal,
            TagColor::Green,
            TagColor::Red,
            TagColor::Yellow,
            TagColor::Gray,
        ];
        let shown = |color: TagColor| {
            (self.list.iter())
                .filter(|w| !matches!(w.icon, Some(WorkspaceIcon::Picture(_))))
                .filter(|w| w.color() == color)
                .count()
        };
        ORDER
            .into_iter()
            .min_by_key(|color| shown(*color))
            .unwrap_or_default()
    }

    /// Saves `tabs` under `name`. An existing workspace of that name (any case) is replaced in
    /// place, keeping its spot in the list, its icon and color and whether it keeps up with its
    /// window; a new one does. Tabs without a folder are not saved.
    pub(crate) fn save(
        &mut self,
        name: &str,
        tabs: Vec<SessionTab>,
        active: usize,
    ) -> Result<String, NameProblem> {
        let name = clean_name(name);
        if name.is_empty() {
            return Err(NameProblem::Empty);
        }
        let tabs: Vec<SessionTab> = tabs.into_iter().filter(|t| !t.panes.is_empty()).collect();
        let saved = SavedWorkspace {
            active: active.min(tabs.len().saturating_sub(1)),
            name: name.clone(),
            tabs,
            split: None,
            auto: true,
            icon: None,
            color: Some(self.free_color()),
        };
        match self.list.iter_mut().find(|w| same_name(&w.name, &name)) {
            Some(old) => {
                *old = SavedWorkspace {
                    auto: old.auto,
                    color: Some(old.color()),
                    icon: old.icon.take(),
                    ..saved
                }
            }
            None => self.list.push(saved),
        }
        Ok(name)
    }

    /// [`Self::save`] of a window's `session`, its two sides with it.
    pub(crate) fn save_window(
        &mut self,
        name: &str,
        session: &Session,
    ) -> Result<String, NameProblem> {
        let name = self.save(name, session.tabs.clone(), session.active)?;
        if let Some(saved) = self.list.iter_mut().find(|w| same_name(&w.name, &name)) {
            saved.split.clone_from(&session.split);
        }
        Ok(name)
    }

    /// Renames `from` to `to`, whose color stays. Changing only the case of a name is allowed.
    pub(crate) fn rename(&mut self, from: &str, to: &str) -> Result<String, NameProblem> {
        let to = clean_name(to);
        if to.is_empty() {
            return Err(NameProblem::Empty);
        }
        if self
            .list
            .iter()
            .any(|w| same_name(&w.name, &to) && !same_name(&w.name, from))
        {
            return Err(NameProblem::Taken);
        }
        if let Some(w) = self.list.iter_mut().find(|w| same_name(&w.name, from)) {
            w.color = Some(w.color());
            w.name.clone_from(&to);
        }
        Ok(to)
    }

    /// Takes the workspace called `name` (any case) out of the list: where it was and what it
    /// held, so Undo can put it back ([`Self::restore`]).
    pub(crate) fn take(&mut self, name: &str) -> Option<(usize, SavedWorkspace)> {
        let ix = self.list.iter().position(|w| same_name(&w.name, name))?;
        Some((ix, self.list.remove(ix)))
    }

    /// Puts back a workspace [`Self::take`] took out, at `ix` (the end if the list got shorter).
    /// Not when one of its name was saved meanwhile: that one is newer and stays. Returns whether
    /// it went back.
    pub(crate) fn restore(&mut self, ix: usize, saved: SavedWorkspace) -> bool {
        if self.get(&saved.name).is_some() {
            return false;
        }
        let ix = ix.min(self.list.len());
        self.list.insert(ix, saved);
        true
    }

    /// Puts back what a workspace held before it was updated (#445), in its place. Not when no
    /// workspace has its name any more (deleted or renamed meanwhile): that change is newer.
    /// Returns whether it went back.
    pub(crate) fn put_back(&mut self, saved: SavedWorkspace) -> bool {
        match self
            .list
            .iter_mut()
            .find(|w| same_name(&w.name, &saved.name))
        {
            Some(old) => {
                *old = saved;
                true
            }
            None => false,
        }
    }

    /// A name for a new workspace that isn't taken: `base`, then `base (2)`, `base (3)`, ...
    pub(crate) fn free_name(&self, base: &str) -> String {
        arke_core::path::unique_name(base, |n| self.get(n).is_some())
    }
}

/// The file as written.
#[derive(Serialize)]
pub(crate) struct StoredFile {
    version: u32,
    workspaces: Vec<SavedWorkspace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unsaved: Option<Session>,
}

/// What the file held.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Read {
    workspaces: Workspaces,
    /// Written before pinned tabs belonged to a workspace: they are to be added to each.
    without_pinned: bool,
}

/// `%APPDATA%\Arke\workspaces.json`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("workspaces.json")
}

/// The app-wide list. Windows read it to draw the workspaces' icons; it saves itself.
pub(crate) struct WorkspaceStore {
    workspaces: Workspaces,
    file: JsonFile<StoredFile>,
    /// Until the settings are read, which say what was pinned ([`Workspaces::add_pinned`]).
    waiting: Option<Subscription>,
}

struct GlobalWorkspaces(Entity<WorkspaceStore>);

impl Global for GlobalWorkspaces {}

impl JsonStore for WorkspaceStore {
    const NAME: &'static str = "workspaces";
    const SAVE_DELAY: Option<Duration> = Some(SAVE_DELAY);
    type Read = Read;
    type Written = StoredFile;

    /// Entries that can't be read (a mangled hand edit) are skipped one by one, and a name listed
    /// twice keeps its first entry.
    fn parse(mut file: serde_json::Map<String, serde_json::Value>) -> Parsed<Read> {
        let saved: Parsed<Vec<SavedWorkspace>> = json_store::entries(&mut file, "workspaces");
        let mut whole = saved.whole;
        let mut out = Workspaces::default();
        for saved in saved.value {
            let name = clean_name(&saved.name);
            if name.is_empty() || out.get(&name).is_some() {
                whole = false;
                continue;
            }
            // Drawn from the first frame on, so decoded here.
            if let Some(WorkspaceIcon::Picture(picture)) = &saved.icon {
                picture.decode();
            }
            out.list.push(SavedWorkspace { name, ..saved });
        }
        if let Some(kept) = file.remove("unsaved") {
            match serde_json::from_value::<Session>(kept) {
                Ok(kept) => out.unsaved = Some(kept).filter(|kept| !kept.tabs.is_empty()),
                Err(_) => whole = false,
            }
        }
        let version = file.get("version").and_then(serde_json::Value::as_u64);
        Parsed {
            value: Read {
                without_pinned: version.is_none_or(|v| v < 2) && !out.list.is_empty(),
                workspaces: out,
            },
            whole,
        }
    }

    fn file(&mut self) -> &mut JsonFile<StoredFile> {
        &mut self.file
    }

    fn to_write(&self) -> StoredFile {
        self.workspaces.to_file()
    }

    /// A file from before pinned tabs belonged to a workspace waits for the settings, which come
    /// with the last session's tabs.
    fn was_read(&mut self, read: Read, cx: &mut Context<Self>) {
        let settings = SettingsStore::global(cx);
        if read.without_pinned && !settings.read(cx).loaded {
            let mut waiting = Some(read);
            self.waiting = Some(cx.observe(&settings, move |store, settings, cx| {
                if settings.read(cx).loaded
                    && let Some(read) = waiting.take()
                {
                    store.was_read(read, cx);
                }
            }));
            return;
        }
        let Read {
            mut workspaces,
            without_pinned,
        } = read;
        if without_pinned {
            let pinned = settings.read(cx).state.get().last_pinned_tabs();
            workspaces.add_pinned(&pinned.tabs);
        }
        self.workspaces.add_read(workspaces);
        if without_pinned {
            self.file.note_change();
        }
        json_store::loaded(self, cx);
    }
}

impl WorkspaceStore {
    /// Create the app-wide list and read the file in the background. `path` is `None` to keep it
    /// in memory only (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            workspaces: Workspaces::default(),
            file: JsonFile::default(),
            waiting: None,
        });
        cx.set_global(GlobalWorkspaces(store.clone()));
        json_store::open(&store, path, cx);
        store
    }

    /// Whether the saved workspaces are known yet.
    pub(crate) const fn loaded(&self) -> bool {
        self.file.is_loaded()
    }

    /// Has the next write wait for `first`, which runs on the writing thread.
    pub(crate) fn write_after(&mut self, first: impl FnOnce() + Send + 'static) {
        self.file.before_next_write(first);
    }

    /// The app-wide list; created in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalWorkspaces>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide list if it was set up, for what can't create it (drawing, building a menu).
    pub(crate) fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalWorkspaces>().map(|g| g.0.clone())
    }

    pub(crate) const fn workspaces(&self) -> &Workspaces {
        &self.workspaces
    }

    /// Change the list and save soon.
    pub(crate) fn update<R>(
        &mut self,
        f: impl FnOnce(&mut Workspaces) -> R,
        cx: &mut Context<Self>,
    ) -> R {
        let before = self.workspaces.clone();
        let out = f(&mut self.workspaces);
        if self.workspaces != before {
            json_store::changed(self, cx);
            cx.notify();
        }
        out
    }

    /// The window showing the workspace `name` has these tabs now ([`Workspaces::follow`]). Every
    /// folder opened comes here, so nothing is drawn again for it and it is written with the last
    /// session (`session_state::save_soon`), not each time.
    pub(crate) fn follow(&mut self, name: &str, session: &Session) {
        if self.file.is_loaded() && self.workspaces.follow(name, session) {
            self.file.note_change();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn parse(bytes: &[u8], path: &Path) -> Option<Read> {
        json_store::object(bytes, path).map(|file| WorkspaceStore::parse(file).value)
    }

    fn load(path: &Path) -> Option<Read> {
        parse(&std::fs::read(path).ok()?, path)
    }

    fn save(path: &Path, saved: &Workspaces) -> std::io::Result<()> {
        json_store::write(path, &saved.to_file())
    }

    fn tab(paths: &[&str]) -> SessionTab {
        SessionTab {
            panes: paths.iter().map(PathBuf::from).collect(),
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            name: None,
            synced: false,
            home: false,
            page: None,
            expanded: Vec::new(),
            searches: Vec::new(),
            other: serde_json::Map::new(),
        }
    }

    fn session(tabs: Vec<SessionTab>) -> Session {
        Session {
            tabs,
            ..Session::default()
        }
    }

    fn pinned(path: &str) -> SessionTab {
        SessionTab {
            pinned: true,
            ..tab(&[path])
        }
    }

    fn folders(tabs: &[SessionTab]) -> Vec<&Path> {
        tabs.iter().map(|t| t.panes[0].as_path()).collect()
    }

    /// Only a workspace that keeps up with its window takes the window's tabs: one saved now does,
    /// one saved before 0.15 stays as it was (#1064).
    #[test]
    fn only_a_workspace_that_keeps_up_takes_new_tabs() {
        let old = br#"{"version": 1, "workspaces": [
            {"name": "Old", "tabs": [{"panes": ["C:\\a"]}]}
        ]}"#;
        let mut w = parse(old, Path::new("w.json")).unwrap().workspaces;
        w.save("New", vec![tab(&[r"C:\a"])], 0).unwrap();
        let now = session(vec![tab(&[r"C:\b"]), tab(&[r"C:\c"])]);
        assert!(!w.follow("Old", &now));
        assert_eq!(folders(&w.get("Old").unwrap().tabs), [Path::new(r"C:\a")]);
        assert!(w.follow("new", &now));
        assert_eq!(w.get("New").unwrap().tabs, now.tabs);
        assert!(!w.follow("New", &now), "nothing changed");
        assert!(!w.follow("New", &session(Vec::new())), "never emptied");
        // Saved over: it stays as the user set it.
        w.save("old", now.tabs, 0).unwrap();
        assert!(!w.get("Old").unwrap().auto);
    }

    /// The tabs kept from two windows are all there, each folder once, on the side they were on.
    #[test]
    fn unsaved_tabs_add_up() {
        let mut w = Workspaces::default();
        w.keep_unsaved(&session(Vec::new()));
        assert!(w.unsaved().is_none());
        let mut two = session(vec![tab(&[r"C:\left"]), tab(&[r"C:\right"])]);
        two.active = 1;
        two.split = Some(SessionSplit {
            right_from: 1,
            shown: [0, 1],
            ratio: 0.5,
            synced: false,
            other: serde_json::Map::new(),
        });
        w.keep_unsaved(&two);
        assert_eq!(w.unsaved(), Some(&two));
        w.keep_unsaved(&session(vec![tab(&[r"C:\right"]), tab(&[r"C:\more"])]));
        let kept = w.take_unsaved().unwrap();
        assert_eq!(
            folders(&kept.tabs),
            [r"C:\left", r"C:\more", r"C:\right"].map(Path::new)
        );
        assert_eq!(kept.active, 2, "the same tab in front");
        let split = kept.split.as_ref().unwrap();
        assert_eq!((split.right_from, split.shown), (2, [0, 2]));
        assert!(w.unsaved().is_none(), "taken");

        // Deleted, and others kept before Undo: none is lost.
        w.keep_unsaved(&session(vec![tab(&[r"C:\new"])]));
        w.put_back_unsaved(kept);
        assert_eq!(w.unsaved().unwrap().tabs.len(), 4);
    }

    /// The pinned tabs go into every workspace once, in front, but for those it has pinned; its
    /// active tab and sides stay the same tabs (#1530).
    #[test]
    fn pinned_tabs_are_added_to_older_workspaces() {
        let old = br#"{"version": 1, "workspaces": [
            {"name": "A", "tabs": [{"panes": ["C:\\a"]}, {"panes": ["C:\\b"]}], "active": 1,
             "split": {"right_from": 1, "shown": [0, 1]}},
            {"name": "B", "tabs": [{"panes": ["C:\\p"], "pinned": true}]}
        ]}"#;
        let read = parse(old, Path::new("w.json")).unwrap();
        assert!(read.without_pinned);
        let mut w = read.workspaces;
        w.add_pinned(&[pinned(r"C:\p")]);
        let a = w.get("A").unwrap();
        assert_eq!(folders(&a.tabs), [r"C:\p", r"C:\a", r"C:\b"].map(Path::new));
        assert!(a.tabs[0].pinned);
        assert_eq!(a.active, 2);
        let split = a.split.as_ref().unwrap();
        assert_eq!((split.right_from, split.shown), (2, [1, 2]));
        assert_eq!(w.get("B").unwrap().tabs.len(), 1, "it has it pinned");
    }

    /// What was saved before the file was read is added to it, not written over it.
    #[test]
    fn the_file_is_added_to_what_was_saved_first() {
        let mut read = Workspaces::default();
        read.save("A", vec![tab(&[r"C:\a"])], 0).unwrap();
        read.save("B", vec![tab(&[r"C:\b"])], 0).unwrap();
        let mut now = Workspaces::default();
        now.save("b", vec![tab(&[r"C:\new"])], 0).unwrap();
        now.save("C", vec![tab(&[r"C:\c"])], 0).unwrap();
        now.add_read(read);
        let names: Vec<&str> = now.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["A", "b", "C"]);
        assert_eq!(folders(&now.get("B").unwrap().tabs), [Path::new(r"C:\new")]);
    }

    #[test]
    fn saving_under_a_taken_name_replaces_in_place() {
        let mut w = Workspaces::default();
        assert_eq!(
            w.save("  Work  ", vec![tab(&[r"C:\a"])], 0),
            Ok("Work".into())
        );
        w.save("Photos", vec![tab(&[r"D:\p"])], 0).unwrap();
        w.save("work", vec![tab(&[r"C:\b"]), tab(&[r"C:\c", r"C:\d"])], 5)
            .unwrap();
        let names: Vec<&str> = w.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["work", "Photos"], "same spot, the new spelling");
        let work = w.get("WORK").unwrap();
        assert_eq!(work.tabs.len(), 2);
        assert_eq!(work.active, 1, "active is clamped to the tabs");
        assert_eq!(
            w.save("   ", vec![tab(&[r"C:\a"])], 0),
            Err(NameProblem::Empty)
        );
    }

    #[test]
    fn tabs_without_a_folder_are_left_out() {
        let mut w = Workspaces::default();
        w.save("x", vec![tab(&[]), tab(&[r"C:\a"])], 1).unwrap();
        let x = w.get("x").unwrap();
        assert_eq!(x.tabs, vec![tab(&[r"C:\a"])]);
        assert_eq!(x.active, 0);
    }

    #[test]
    fn rename_checks_for_empty_and_taken_names() {
        let mut w = Workspaces::default();
        w.save("A", vec![tab(&[r"C:\a"])], 0).unwrap();
        w.save("B", vec![tab(&[r"C:\b"])], 0).unwrap();
        assert_eq!(w.rename("A", "b"), Err(NameProblem::Taken));
        assert_eq!(w.rename("A", " "), Err(NameProblem::Empty));
        assert_eq!(w.rename("A", "a"), Ok("a".into()), "only the case changes");
        assert_eq!(w.rename("a", "Archive"), Ok("Archive".into()));
        assert!(w.get("A").is_none());
        assert_eq!(w.get("archive").unwrap().tabs, vec![tab(&[r"C:\a"])]);
        assert!(w.take("ARCHIVE").is_some());
        assert_eq!(w.list().len(), 1);
    }

    /// One saved before workspaces had a color is drawn as it was, whatever it is called later; a
    /// new one takes a color none of the others shows.
    #[test]
    fn colors_stay_and_new_ones_differ() {
        let old = br#"{"version": 1, "workspaces": [
            {"name": "Work", "tabs": [{"panes": ["C:\\a"]}]},
            {"name": "Odd", "tabs": [{"panes": ["C:\\b"]}], "color": "ultraviolet", "icon": 7}
        ]}"#;
        let mut w = parse(old, Path::new("w.json")).unwrap().workspaces;
        let color = |w: &Workspaces, name: &str| w.get(name).unwrap().color();
        let was = color(&w, "Work");
        assert_eq!(was, workspace_icon::color_of_name("Work"));
        w.rename("Work", "Office").unwrap();
        assert_eq!(color(&w, "Office"), was);
        w.save("office", vec![tab(&[r"C:\c"])], 0).unwrap();
        assert_eq!(color(&w, "office"), was, "updated");

        let mut w = Workspaces::default();
        for ix in 0..TagColor::SET.len() {
            w.save(&format!("w{ix}"), vec![tab(&[r"C:\a"])], 0).unwrap();
        }
        for (ix, saved) in w.list().iter().enumerate() {
            let same = w.list()[..ix].iter().any(|o| o.color() == saved.color());
            assert!(!same, "{}: {}", saved.name, saved.color());
        }
        w.change("w3", |w| w.set_look((None, TagColor::Custom(0x0012_3456))));
        let freed = w.free_color();
        assert!(!w.list().iter().any(|o| o.color() == freed));
    }

    #[test]
    fn a_taken_workspace_goes_back_where_it_was_unless_its_name_was_reused() {
        let mut w = Workspaces::default();
        for name in ["A", "B", "C"] {
            w.save(name, vec![tab(&[r"C:\a"])], 0).unwrap();
        }
        assert!(w.take("x").is_none());
        let (ix, b) = w.take("b").unwrap();
        assert_eq!(ix, 1);
        assert_eq!(b.name, "B");
        assert!(w.restore(ix, b));
        let names: Vec<&str> = w.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "C"], "back in its place");

        // Saved again under its name meanwhile: the newer one stays.
        let (ix, b) = w.take("B").unwrap();
        w.save("b", vec![tab(&[r"C:\new"])], 0).unwrap();
        assert!(!w.restore(ix, b));
        assert_eq!(w.get("B").unwrap().tabs, vec![tab(&[r"C:\new"])]);
        assert_eq!(w.list().len(), 3);

        // The list got shorter meanwhile: it goes at the end.
        let (_, c) = w.take("C").unwrap();
        assert!(w.restore(10, c));
        assert_eq!(w.list().last().map(|s| s.name.as_str()), Some("C"));
    }

    /// Updating a workspace with the open tabs keeps its name and place, and Undo puts the old
    /// tabs back unless the workspace was renamed or deleted meanwhile (#445).
    #[test]
    fn an_updated_workspace_can_be_put_back() {
        let mut w = Workspaces::default();
        w.save("A", vec![tab(&[r"C:\a"])], 0).unwrap();
        w.save("Work", vec![tab(&[r"C:\old"])], 0).unwrap();
        let before = w.get("work").cloned().unwrap();
        w.save(&before.name, vec![tab(&[r"C:\new"]), tab(&[r"C:\more"])], 1)
            .unwrap();
        let names: Vec<&str> = w.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["A", "Work"], "same name, same place");
        assert_eq!(w.get("Work").unwrap().tabs.len(), 2);

        assert!(w.put_back(before.clone()));
        assert_eq!(w.get("Work").unwrap(), &before);

        w.rename("Work", "Office").unwrap();
        assert!(!w.put_back(before), "renamed meanwhile: left alone");
        assert!(w.get("Work").is_none());
    }

    /// The folders expanded in a saved tab's panes are kept (#760); files written before they
    /// were have none, and a list this version can't read is dropped, not the workspace.
    #[test]
    fn expanded_folders_are_kept_and_old_files_still_load() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("workspaces.json");
        let mut split = tab(&[r"C:\left", r"D:\right"]);
        split.expanded = vec![vec!["src".into(), r"src\app".into()], Vec::new()];
        let mut w = Workspaces::default();
        w.save("Tree", vec![split.clone()], 0).unwrap();
        save(&path, &w).unwrap();
        let read = load(&path).unwrap().workspaces;
        assert_eq!(read.get("Tree").unwrap().tabs, [split]);

        let parsed = parse(
            br#"{"version": 1, "workspaces": [
                {"name": "Old", "tabs": [{"panes": ["C:\\a"]}]},
                {"name": "Odd", "tabs": [{"panes": ["C:\\b"], "expanded": 3}]}
            ]}"#,
            &path,
        )
        .unwrap()
        .workspaces;
        assert!(parsed.get("Old").unwrap().tabs[0].expanded.is_empty());
        let odd = parsed.get("Odd").expect("the workspace still loads");
        assert!(odd.tabs[0].expanded.is_empty());
        assert_eq!(odd.tabs[0].panes, [PathBuf::from(r"C:\b")]);
    }

    #[test]
    fn names_are_trimmed_and_capped() {
        let long = "x".repeat(NAME_MAX + 10);
        assert_eq!(clean_name(&long).chars().count(), NAME_MAX);
        assert_eq!(clean_name("  two  words "), "two  words");
        let mut w = Workspaces::default();
        assert_eq!(w.free_name("Workspace"), "Workspace");
        w.save("Workspace", vec![tab(&[r"C:\a"])], 0).unwrap();
        assert_ne!(w.free_name("Workspace"), "Workspace");
    }

    #[test]
    fn file_round_trip_and_odd_files() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("workspaces.json");
        let mut w = Workspaces::default();
        let mut split = tab(&[r"C:\left", r"D:\right"]);
        split.pinned = true;
        split.synced = true;
        split.active_pane = 1;
        w.save("Both", vec![split, tab(&[r"C:\x"])], 1).unwrap();
        w.change("Both", |w| {
            let icon = WorkspaceIcon::Glyph("camera".into());
            w.set_look((Some(icon), TagColor::Custom(0x0012_3456)));
        });
        w.keep_unsaved(&session(vec![tab(&[r"C:\loose"])]));
        save(&path, &w).unwrap();
        let read = load(&path).unwrap();
        assert_eq!(read.workspaces, w);
        assert!(!read.without_pinned, "written by this version");

        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            br#"{"version": 1, "workspaces": [
                {"name": "One", "tabs": [{"panes": ["C:\\a"]}]},
                {"name": 7},
                {"name": "one", "tabs": []},
                {"name": "  ", "tabs": []},
                {"name": "Two", "tabs": [], "active": 3}
            ]}"#,
        );
        let parsed = parse(&bytes, &path).unwrap().workspaces;
        let names: Vec<&str> = parsed.list().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["One", "Two"]);
        assert!((parsed.get("one").unwrap().tabs[0].ratio - 0.5).abs() < f32::EPSILON);
        assert!(parse(b"{not json", &path).is_none());
    }

    /// A workspace that is left out, or unsaved tabs that can't be read, make the file one to keep
    /// a copy of: the next save wouldn't have them.
    #[test]
    fn a_file_with_something_left_out_is_not_whole() {
        let whole = |json: &str| {
            let file = json_store::object(json.as_bytes(), Path::new("w.json")).unwrap();
            WorkspaceStore::parse(file).whole
        };
        assert!(whole("{}"));
        assert!(whole(
            r#"{"workspaces": [{"name": "A", "tabs": []}], "unsaved": {"tabs": []}}"#
        ));
        for lossy in [
            r#"{"workspaces": [{"name": 7}]}"#,
            r#"{"workspaces": [{"name": "A", "tabs": []}, {"name": "a", "tabs": []}]}"#,
            r#"{"workspaces": {}}"#,
            r#"{"unsaved": 3}"#,
        ] {
            assert!(!whole(lossy), "{lossy}");
        }
    }
}
