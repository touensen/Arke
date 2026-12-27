// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! User settings: pins, favorite tiles, tab layout, density, and the Settings page toggles.
//!
//! Stored in `%APPDATA%\Arke\settings.json`, never the registry. Reads and writes happen on background
//! threads. Startup renders with defaults and updates once the file is read. Writes are debounced to
//! coalesce bursts, and go to a temp file that is then renamed so a crash cannot leave a broken file.
//! The file is written only when a setting changes: the recent folders, the last session's windows
//! and the windows' places are kept beside it, in `session.json` (`session_state.rs`).
//!
//! One app-wide copy (`Global`) shared by all windows.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::sort::{SortColumn, SortSpec};
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task};
use serde::{Deserialize, Serialize};

use crate::explorer::groups::Grouping;
use crate::explorer::{IconSize, ViewMode};
use crate::json_store::{self, Parsed, Step};
use crate::session_state::SessionKeeper;

mod groups;
mod read;

pub(crate) use groups::FavoriteGroup;

/// Debounce for coalescing consecutive changes into one write.
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// Most windows a restored session opens: each takes a moment to open, and many at once would
/// keep a second `arke.exe` waiting.
pub(crate) const RESTORED_WINDOWS_MAX: usize = 20;
/// Number of recent folders to remember.
pub(crate) const RECENT_MAX: usize = 50;
/// Max favorite tiles; further pins go to the list below.
pub(crate) const FAVORITES_MAX: usize = 12;

/// Where a pin ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinPlace {
    Tiles,
    /// Tiles were full, so it went to the list below.
    List,
    /// Every favorite is shown as a list (`Settings::favorites_in_list`), so it joined the list
    /// too, as the user chose: nothing to tell.
    AsList,
    /// Already pinned; nothing changed.
    Already,
}

/// What was learned of the commands pinned to the menu ([`Settings::known_pins`]).
#[derive(PartialEq, Eq)]
pub(crate) struct KnownPins {
    owners: std::collections::BTreeMap<String, String>,
    verbs: std::collections::BTreeMap<String, String>,
    types: std::collections::BTreeMap<String, Vec<String>>,
    seen: std::collections::BTreeMap<String, Vec<String>>,
}

/// Drop target for a dragged pin: an index in the tiles, among the listed favorites that are in no
/// group, or in a group (past the end means last).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinSlot {
    Tile(usize),
    List(usize),
    /// Place `at` in group `group` (`Settings::favorite_groups`).
    Group {
        group: usize,
        at: usize,
    },
}

/// A favorite taken off ([`Settings::take_favorite`]): what Undo puts back.
pub(crate) struct RemovedFavorite {
    path: PathBuf,
    /// Its slot on the tiles or in the list.
    slot: PinSlot,
    /// The group it was in, with the others in it: the groups may have moved, or this one have
    /// another name, by the time it goes back.
    group: Option<FavoriteGroup>,
    /// The name the user gave it (#259), which removing forgets.
    name: Option<String>,
    /// The icon the user chose for it (#1205), the same.
    icon: Option<PathBuf>,
    /// It is a file (#348).
    file: bool,
    /// The tiles were the default folders (`Settings::favorites` unset).
    default_tiles: bool,
}

/// A sidebar section. Favorites, the Windows folders, This PC and Network collapse to their
/// heading; Home and the Recycle Bin (their rows) never collapse, nor do the tabs. Every one but
/// the tabs can be hidden (#323); the tiles belong to Favorites. The Shelf hides but doesn't
/// collapse here: its own row opens and closes its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SidebarSection {
    Home,
    Favorites,
    ThisPc,
    Network,
    /// Added in 0.11; 0.10 skips the name and shows the Shelf.
    Shelf,
    /// The Recycle Bin's row, a section of its own since 0.13 (#1026): hidden while it isn't
    /// pinned (`Settings::recycle_pinned`), never stored in `hidden_sections`.
    RecycleBin,
}

/// A part of the Home page that can be hidden on its own (#1551), in the order Home draws them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomePart {
    Favorites,
    Drives,
    Network,
    Recent,
}

impl HomePart {
    const ALL: [Self; 4] = [Self::Favorites, Self::Drives, Self::Network, Self::Recent];

    /// Its name in `Settings::home_hidden`. The recent files are never stored there: their
    /// switch is `Settings::home_recent_files`, which keeps working as it did.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Favorites => "favorites",
            Self::Drives => "drives",
            Self::Network => "network",
            Self::Recent => "recent",
        }
    }
}

/// Reads a setting a later version may add values to (an enum): a value this version doesn't
/// know falls back to the type's default, which is the field's default in [`Settings::default`],
/// with a warning naming `field`. Without this one such value failed the whole file, the defaults
/// were used, and the next change saved them over the user's settings (a later version's file
/// after going back through the update channel, or its backup imported).
fn lenient_field<'de, D, T>(deserializer: D, field: &str) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(&raw).unwrap_or_else(|err| {
        log::warn!(
            "settings: {field} is {raw}, which this version doesn't know; using the default ({err})"
        );
        T::default()
    }))
}

/// [`lenient_field`] for the enum-typed fields of a saved tab (`deserialize_with =
/// "lenient::<field>"`), so its warning names the field: serde doesn't tell a `deserialize_with`
/// function which field it reads. The settings' own are read in `settings/read.rs`.
mod lenient {
    macro_rules! fields {
        ($($field:ident),* $(,)?) => {$(
            pub(super) fn $field<'de, D, T>(deserializer: D) -> Result<T, D::Error>
            where
                D: serde::Deserializer<'de>,
                T: serde::de::DeserializeOwned + Default,
            {
                super::lenient_field(deserializer, stringify!($field))
            }
        )*};
    }

    fields!(page, expanded, searches, scope, split);
}

/// 0.10 fails to parse a settings file whose `material` it doesn't know and then uses every
/// default. So the file never holds `acrylic` there: it is written as `"material": "mica"` plus
/// `"backdrop": "acrylic"`, which 0.10 ignores.
const BACKDROP_KEY: &str = "backdrop";
const BACKDROP_ACRYLIC: &str = "acrylic";

/// Keys that are not fields but are read or written by code of their own, so they are never kept
/// in [`Settings::other`] and written back: `backdrop` is written by [`downgrade_material`] only
/// for Acrylic, and a kept one would bring Acrylic back after it was turned off (or be written
/// twice); the old switches the migrations read are dropped on the next save, as before; the
/// export marker belongs in backups only.
const HANDLED_KEYS: [&str; 6] = [
    BACKDROP_KEY,
    OLD_TAB_SWITCH,
    OLD_THIS_PC_COLLAPSED,
    // Read by `legacy_tools::migrate` (Windows only).
    "use_teracopy",
    "space_quicklook",
    EXPORT_MARK,
];

/// Rewrites a serialized settings object so 0.10 can read it (see [`BACKDROP_KEY`]).
fn downgrade_material(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if object.get("material").and_then(serde_json::Value::as_str) == Some("acrylic") {
        object.insert("material".into(), "mica".into());
        object.insert(BACKDROP_KEY.into(), BACKDROP_ACRYLIC.into());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TabLayout {
    /// Tabs in the sidebar (Arc).
    #[default]
    Vertical,
    /// Tabs on top (browsers, Windows 11 Explorer).
    Horizontal,
}

/// Where the navigation group (back, forward, refresh, edit layout) is drawn (#707). Not in the
/// title bar: there it would take the tabs' room, and the sidebar's top row is in that band
/// already.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NavPlace {
    /// The sidebar's top row, beside the logo.
    #[default]
    SidebarTop,
    /// The start of each pane's bar, before "Up".
    PaneBar,
}

/// Where the tab strip is drawn while the tabs are on top ([`TabLayout::Horizontal`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TabStripPlace {
    /// A row of its own under the title bar.
    #[default]
    OwnRow,
    /// In the title bar; the search moves into the active pane's path box.
    TitleBar,
}

/// What Ctrl+T and the New tab buttons do (#90).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NewTabAction {
    /// The "Go to folder" box.
    #[default]
    GoToFolder,
    /// A new tab with Home.
    Home,
    /// A new tab on the current folder, as in File Explorer.
    CurrentFolder,
    /// A new tab on a folder of the user's choice, `Settings::new_tab_folder` (#781).
    Folder,
}

/// What closing the last tab does (#253, #255).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LastTabAction {
    /// The window closes, as in File Explorer and browsers (#98).
    #[default]
    CloseWindow,
    /// The tab stays and shows Home.
    Home,
}

/// Dark, light, or follow the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Accent color for selection, focus and buttons. Stored as a string: `"arke"` (default orange),
/// `"windows"` (system accent) or `"#rrggbb"`. Anything else falls back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub(crate) enum Accent {
    #[default]
    Arke,
    Windows,
    /// 0xRRGGBB
    Color(u32),
}

impl Accent {
    /// Parses `#rrggbb`, `rrggbb` or `#rgb`, case-insensitive.
    pub(crate) fn parse_hex(text: &str) -> Option<u32> {
        let digits = text.trim().trim_start_matches('#');
        if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        match digits.len() {
            6 => Some(value),
            3 => {
                let (r, g, b) = ((value >> 8) & 0xf, (value >> 4) & 0xf, value & 0xf);
                Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
            }
            _ => None,
        }
    }

    pub(crate) fn hex(color: u32) -> String {
        format!("#{:06X}", color & 0x00ff_ffff)
    }
}

impl From<String> for Accent {
    fn from(text: String) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "windows" => Self::Windows,
            other => Self::parse_hex(other).map_or(Self::Arke, Self::Color),
        }
    }
}

impl From<Accent> for String {
    fn from(accent: Accent) -> Self {
        match accent {
            Accent::Arke => "arke".into(),
            Accent::Windows => "windows".into(),
            Accent::Color(color) => Accent::hex(color).to_ascii_lowercase(),
        }
    }
}

/// Tint applied to the frame (sidebar, top bar). Stored as a string: `"none"` (neutral gray),
/// `"accent"` (follow accent), `"paper"` (the file list's color, #576), `"white"` (the frame
/// untinted, the file list opaque white in the light theme) or `"#rrggbb"`. A version that doesn't
/// know a value reads it as `"none"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub(crate) enum Tint {
    #[default]
    None,
    Accent,
    /// The paper's color, as the file list: its white in the light theme, its dark in the dark
    /// one (#576).
    Paper,
    /// No tint, and the file list in pure white in the light theme instead of its near-white over
    /// the material; the dark theme is as `None`.
    White,
    Color(u32),
}

impl From<String> for Tint {
    fn from(text: String) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "accent" => Self::Accent,
            "paper" => Self::Paper,
            "white" => Self::White,
            other => Accent::parse_hex(other).map_or(Self::None, Self::Color),
        }
    }
}

impl From<Tint> for String {
    fn from(tint: Tint) -> Self {
        match tint {
            Tint::None => "none".into(),
            Tint::Accent => "accent".into(),
            Tint::Paper => "paper".into(),
            Tint::White => "white".into(),
            Tint::Color(color) => Accent::hex(color).to_ascii_lowercase(),
        }
    }
}

/// Background of the dark theme: near-black (since 0.5), the gray of Arke 0.4 and earlier, or pure
/// black for OLED screens (#2402).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DarkShade {
    #[default]
    Black,
    Gray,
    Pure,
}

/// Whose icons files, folders and drives have (#500).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileIcons {
    #[default]
    Arke,
    /// The system's, as in File Explorer.
    System,
}

/// How "Copy path" writes a path to the clipboard (#408 #391).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CopyPathStyle {
    /// `"C:\a\b"`: in quotes, as File Explorer's "Copy as path" writes it.
    #[default]
    Quoted,
    /// `C:\a\b`: as it is, without quotes.
    Plain,
    /// `C:/a/b`: without quotes, with forward slashes.
    Slash,
}

impl CopyPathStyle {
    /// `path` as this style writes it.
    pub(crate) fn format(self, path: &str) -> String {
        match self {
            Self::Quoted => format!("\"{path}\""),
            Self::Plain => path.to_owned(),
            Self::Slash => path.replace('\\', "/"),
        }
    }
}

/// Window background material. Mica, Mica Alt and Acrylic need Windows 11; everything else is
/// solid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Material {
    #[default]
    Mica,
    MicaAlt,
    /// The desktop and the windows behind, blurred (`DWMSBT_TRANSIENTWINDOW`).
    Acrylic,
    Solid,
}

/// Where a new window opens when no path is given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StartLocation {
    /// User profile folder.
    #[default]
    Home,
    /// The last folder visited.
    LastFolder,
    /// Every window open when Arke last quit, with all its tabs and splits, like a browser. If a
    /// window is already open, new windows open Home.
    LastSession,
    /// Home page (recent files, drives, network locations).
    HomePage,
    /// A folder of the user's choice, `Settings::start_folder` (#1841).
    Folder,
}

/// A saved tab: the folder of each of its one or two panes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionTab {
    pub(crate) panes: Vec<PathBuf>,
    #[serde(default)]
    pub(crate) active_pane: usize,
    #[serde(default = "half")]
    pub(crate) ratio: f32,
    /// Pinned tabs stay at the top of the list and are spared by "Close other tabs".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) pinned: bool,
    /// The name a pinned tab was given, shown instead of its folder's (older files have none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    /// Dual pane: browsing in one side repeats in the other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) synced: bool,
    /// Home was shown over this tab's folder, so it comes back on Home (#98).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) home: bool,
    /// Settings or the Recycle Bin was this tab's page, or it listed the shelf, so the tab comes
    /// back as that (#598).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient::page"
    )]
    pub(crate) page: Option<SessionPage>,
    /// The folders expanded in each pane's Details list, by their path below the pane's folder
    /// (`sub\deeper`), so a saved workspace opens them again (#760). Only saved workspaces fill
    /// it; the last session leaves it empty. Older files have none.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient::expanded"
    )]
    pub(crate) expanded: Vec<Vec<String>>,
    /// What each pane was searched for, so the search comes back with its tab (#1174): one per
    /// pane, `None` for one showing its folder; empty when no pane was searched. Older files have
    /// none, and older versions keep it as a key they don't know.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "lenient::searches"
    )]
    pub(crate) searches: Vec<Option<SessionSearch>>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// What a pane of a saved tab was searched for: the conditions only, never what was found, which
/// the search finds again once the tab is shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionSearch {
    /// The search box's text: its filters (`type:image`) and the words typed.
    pub(crate) text: String,
    #[serde(default, deserialize_with = "lenient::scope")]
    pub(crate) scope: crate::explorer::scope::Scope,
    /// The folder "Search in this folder" searched, when it isn't the pane's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) within: Option<PathBuf>,
}

/// A page other than Home that a saved tab was showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionPage {
    Settings,
    Recycle,
    /// The list of what is on the shelf.
    Shelf,
}

const fn half() -> f32 {
    0.5
}

/// The tabs of one window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Session {
    pub(crate) tabs: Vec<SessionTab>,
    pub(crate) active: usize,
    /// The saved workspace the window showed (#269), so its name comes back with the tabs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workspace: Option<SessionWorkspace>,
    /// Tabs on top: the window's two sides, when it had them. Older versions show all its tabs
    /// on one strip.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient::split"
    )]
    pub(crate) split: Option<SessionSplit>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is. In a [`SessionWindow`] these are the window's own unknown
    /// keys too, since the session is flattened into it.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// A window split into two sides, each with tabs of its own (tabs on top). The left side's tabs
/// come first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionSplit {
    /// The first tab of the right side, an index into the saved tabs.
    pub(crate) right_from: usize,
    /// The tab each side showed.
    pub(crate) shown: [usize; 2],
    /// Width fraction of the left side.
    #[serde(default = "half")]
    pub(crate) ratio: f32,
    /// Browsing in one side repeats in the other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) synced: bool,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// The saved workspace a window showed: its name and which of the session's tabs came from it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionWorkspace {
    pub(crate) name: String,
    /// Indices into [`Session::tabs`].
    pub(crate) tabs: Vec<usize>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// One window of the last session: its tabs and where it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SessionWindow {
    /// Holds the window's unknown keys too ([`Session::other`]): a flattened map takes every key
    /// the fields don't, so a second one here would get the session's keys over again.
    #[serde(flatten)]
    pub(crate) session: Session,
    pub(crate) place: Option<WindowPlace>,
    /// Its place in the taskbar, which is the order the windows opened in; the list itself goes by
    /// last use. Older files have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) taskbar: Option<u32>,
}

impl SessionTab {
    /// Whether the two show the same: the same page or none, over the same folders, however they
    /// are spelled.
    pub(crate) fn shows_same(&self, other: &Self) -> bool {
        (self.home, self.page) == (other.home, other.page)
            && self.panes.len() == other.panes.len()
            && (self.panes.iter())
                .zip(&other.panes)
                .all(|(a, b)| arke_core::path::same(a, b))
    }
}

impl Session {
    /// Whether the window showed two folders beside each other: its two sides, or its tab in
    /// front was split.
    pub(crate) fn shows_two(&self) -> bool {
        let front = self.tabs.get(self.active);
        self.split.is_some() || front.is_some_and(|t| t.panes.len() > 1)
    }
}

impl SessionWindow {
    /// The folder its first tab opens on; `None` for a window with nothing to restore.
    pub(crate) fn first_folder(&self) -> Option<&PathBuf> {
        self.session.tabs.first().and_then(|t| t.panes.first())
    }

    /// The indices of `windows` (the session's, the one used last first) in the order they had
    /// in the taskbar (#1730). Those saved by older versions keep the order of the list.
    pub(crate) fn taskbar_order(windows: &[Self]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..windows.len()).collect();
        order.sort_by_key(|&ix| windows[ix].taskbar.unwrap_or(u32::MAX));
        order
    }

    /// The index of the first of `windows` in the taskbar; 0 when there are none.
    pub(crate) fn first_in_taskbar(windows: &[Self]) -> usize {
        Self::taskbar_order(windows).first().copied().unwrap_or(0)
    }

    /// Takes the unknown keys of the saved windows these were restored from. A window is matched
    /// to the first saved one not yet taken that shares a tab with it (the same folders), and then
    /// keeps its session's keys ([`Session::keep_unknown_keys_of`]) and its place's.
    pub(crate) fn keep_unknown_keys_of(windows: &mut [Self], saved: &[Self]) {
        let mut taken = vec![false; saved.len()];
        for window in windows {
            let shares_a_tab = |old: &Self| {
                window
                    .session
                    .tabs
                    .iter()
                    .any(|tab| old.session.tabs.iter().any(|t| t.panes == tab.panes))
            };
            let Some(ix) = (0..saved.len()).find(|&ix| !taken[ix] && shares_a_tab(&saved[ix]))
            else {
                continue;
            };
            taken[ix] = true;
            window.session.keep_unknown_keys_of(&saved[ix].session);
            if let Some(place) = &mut window.place {
                place.keep_unknown_keys_of(saved[ix].place.as_ref());
            }
        }
    }
}

impl Session {
    /// Takes the unknown keys `saved` had, when this session was built from the tabs on screen to
    /// replace it: its own, each tab's from the first saved tab not yet taken on the same folders,
    /// and the workspace's when it has the same name.
    pub(crate) fn keep_unknown_keys_of(&mut self, saved: &Self) {
        keep_unknown_keys(&saved.other, &mut self.other);
        let mut taken = vec![false; saved.tabs.len()];
        for tab in &mut self.tabs {
            let Some(ix) =
                (0..saved.tabs.len()).find(|&ix| !taken[ix] && saved.tabs[ix].panes == tab.panes)
            else {
                continue;
            };
            taken[ix] = true;
            tab.keep_unknown_keys_of(Some(&saved.tabs[ix]));
        }
        if let Some(split) = &mut self.split {
            split.keep_unknown_keys_of(saved.split.as_ref());
        }
        if let Some(workspace) = &mut self.workspace {
            workspace.keep_unknown_keys_of(
                saved
                    .workspace
                    .as_ref()
                    .filter(|w| w.name == workspace.name),
            );
        }
    }
}

/// A saved object that keeps the keys this version doesn't know in its `other` map.
pub(crate) trait KeepsUnknownKeys {
    fn unknown_keys(&self) -> &serde_json::Map<String, serde_json::Value>;
    fn unknown_keys_mut(&mut self) -> &mut serde_json::Map<String, serde_json::Value>;

    /// Takes the unknown keys `saved` had that this one lacks: an object rebuilt from what is on
    /// screen keeps them when it replaces the saved one.
    fn keep_unknown_keys_of(&mut self, saved: Option<&Self>) {
        if let Some(saved) = saved {
            keep_unknown_keys(saved.unknown_keys(), self.unknown_keys_mut());
        }
    }
}

macro_rules! keeps_unknown_keys {
    ($($kind:ty),* $(,)?) => {$(
        impl KeepsUnknownKeys for $kind {
            fn unknown_keys(&self) -> &serde_json::Map<String, serde_json::Value> {
                &self.other
            }
            fn unknown_keys_mut(&mut self) -> &mut serde_json::Map<String, serde_json::Value> {
                &mut self.other
            }
        }
    )*};
}

keeps_unknown_keys!(
    SessionTab,
    SessionWorkspace,
    SessionSplit,
    WindowPlace,
    PropertiesPlace,
    RemotePlace,
    ColumnViewWidths,
    TableTime,
);

/// Adds the entries of `from` whose key `into` doesn't have.
fn keep_unknown_keys(
    from: &serde_json::Map<String, serde_json::Value>,
    into: &mut serde_json::Map<String, serde_json::Value>,
) {
    for (key, value) in from {
        if !into.contains_key(key) {
            into.insert(key.clone(), value.clone());
        }
    }
}

/// Where the Properties window was last, in logical pixels. The height is only kept when the user
/// sized the window; otherwise it fits its content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PropertiesPlace {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    #[serde(default)]
    pub(crate) height: Option<f32>,
    /// Scale of the monitor the size was saved on; absent in older files (then used as is).
    #[serde(default)]
    pub(crate) scale: Option<f32>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// Last window position and size in logical pixels. When maximized this is the restored size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct WindowPlace {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    #[serde(default)]
    pub(crate) maximized: bool,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// What back and forward move through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NavScope {
    /// Every step in the order it happened, switching tabs when needed (`core::timeline`).
    #[default]
    AcrossTabs,
    /// Only the current tab's folders, as in File Explorer.
    WithinTab,
}

/// Default sort column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SortBy {
    #[default]
    Name,
    Modified,
    Type,
    Size,
    Created,
    Extension,
    Attributes,
    Dimensions,
    Length,
    Bitrate,
}

impl SortBy {
    /// The list column this sorts by.
    pub(crate) const fn column(self) -> SortColumn {
        match self {
            Self::Name => SortColumn::Name,
            Self::Modified => SortColumn::Modified,
            Self::Type => SortColumn::Type,
            Self::Size => SortColumn::Size,
            Self::Created => SortColumn::Created,
            Self::Extension => SortColumn::Extension,
            Self::Attributes => SortColumn::Attributes,
            Self::Dimensions => SortColumn::Dimensions,
            Self::Length => SortColumn::Length,
            Self::Bitrate => SortColumn::Bitrate,
        }
    }

    /// The stored name for a list column (`SortColumn` lives in core and has no serde).
    pub(crate) const fn from_column(column: SortColumn) -> Self {
        match column {
            SortColumn::Name => Self::Name,
            SortColumn::Modified => Self::Modified,
            SortColumn::Type => Self::Type,
            SortColumn::Size => Self::Size,
            SortColumn::Created => Self::Created,
            SortColumn::Extension => Self::Extension,
            SortColumn::Attributes => Self::Attributes,
            SortColumn::Dimensions => Self::Dimensions,
            SortColumn::Length => Self::Length,
            SortColumn::Bitrate => Self::Bitrate,
        }
    }
}

/// A saved SFTP or WebDAV location.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RemotePlace {
    /// Canonical URL (`sftp://user@host:port/path`, `https://host/path`).
    pub(crate) url: PathBuf,
    /// SFTP private key file; `None` signs in with a password or an SSH agent.
    pub(crate) key_file: Option<PathBuf>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// User-resized column widths in pixels (`None` is the default). For Name this is a cap; it still shrinks in narrow windows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ColumnWidths {
    pub(crate) name: Option<u16>,
    pub(crate) modified: Option<u16>,
    pub(crate) created: Option<u16>,
    #[serde(rename = "type")]
    pub(crate) kind: Option<u16>,
    pub(crate) size: Option<u16>,
    pub(crate) extension: Option<u16>,
    pub(crate) attributes: Option<u16>,
    pub(crate) link_target: Option<u16>,
    pub(crate) dimensions: Option<u16>,
    pub(crate) length: Option<u16>,
    pub(crate) bitrate: Option<u16>,
    pub(crate) location: Option<u16>,
    /// Those of a zip, written once the user sized them: most files never have them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) packed: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ratio: Option<u16>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

impl ColumnWidths {
    pub(crate) const fn get(&self, col: crate::prefs::Col) -> Option<u16> {
        use crate::prefs::Col;
        match col {
            Col::Name => self.name,
            Col::Modified => self.modified,
            Col::Created => self.created,
            Col::Type => self.kind,
            Col::Size => self.size,
            Col::Extension => self.extension,
            Col::Attributes => self.attributes,
            Col::LinkTarget => self.link_target,
            Col::Dimensions => self.dimensions,
            Col::Length => self.length,
            Col::Bitrate => self.bitrate,
            Col::Location => self.location,
            Col::Packed => self.packed,
            Col::Ratio => self.ratio,
        }
    }

    pub(crate) const fn set(&mut self, col: crate::prefs::Col, width: Option<u16>) {
        use crate::prefs::Col;
        let slot = match col {
            Col::Name => &mut self.name,
            Col::Modified => &mut self.modified,
            Col::Created => &mut self.created,
            Col::Type => &mut self.kind,
            Col::Size => &mut self.size,
            Col::Extension => &mut self.extension,
            Col::Attributes => &mut self.attributes,
            Col::LinkTarget => &mut self.link_target,
            Col::Dimensions => &mut self.dimensions,
            Col::Length => &mut self.length,
            Col::Bitrate => &mut self.bitrate,
            Col::Location => &mut self.location,
            Col::Packed => &mut self.packed,
            Col::Ratio => &mut self.ratio,
        };
        *slot = width;
    }
}

/// Column view widths the user dragged or fitted, in pixels (`None`: the default). One set for
/// every folder, so the columns don't jump while browsing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ColumnViewWidths {
    /// The parent folder's column.
    pub(crate) parent: Option<u16>,
    /// The current folder's column; the preview takes the rest. `None`: it fills what the
    /// preview leaves.
    pub(crate) current: Option<u16>,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// Where folders sort.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FolderOrder {
    /// Before files, as in File Explorer: first when ascending, last when descending.
    #[default]
    First,
    /// Always first: on top in both directions (#499).
    AlwaysFirst,
    /// Mixed with files.
    Mixed,
}

impl FolderOrder {
    /// `spec` with its folders placed this way.
    pub(crate) const fn apply(self, mut spec: SortSpec) -> SortSpec {
        spec.mixed = matches!(self, Self::Mixed);
        spec.always_first = matches!(self, Self::AlwaysFirst);
        spec
    }

    /// How `spec` places its folders.
    pub(crate) const fn of(spec: &SortSpec) -> Self {
        if spec.mixed {
            Self::Mixed
        } else if spec.always_first {
            Self::AlwaysFirst
        } else {
            Self::First
        }
    }
}

/// UI language: the system's, or one of the languages of `arke_lang`. In settings.json it is
/// `system` or the language's [`arke_lang::Lang::setting`] (`zh_tw`, `pt_br`, `ja`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Language {
    #[default]
    System,
    Is(&'static arke_lang::Lang),
}

impl Language {
    /// The language whose locale code is `code`.
    #[cfg(test)]
    pub(crate) fn of(code: &str) -> Option<Self> {
        arke_lang::find(code).map(Self::Is)
    }

    /// Locale for this option. `ARKE_LANG` always wins (tests, debugging).
    pub(crate) fn locale(self) -> String {
        if std::env::var_os("ARKE_LANG").is_some() {
            return crate::platform::sys::ui_locale();
        }
        match self {
            Self::System => crate::platform::sys::ui_locale(),
            Self::Is(lang) => lang.code.into(),
        }
    }
}

impl Serialize for Language {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::System => serializer.serialize_str("system"),
            Self::Is(lang) => serializer.serialize_str(&lang.setting()),
        }
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        if name == "system" {
            return Ok(Self::System);
        }
        arke_lang::from_setting(&name)
            .map(Self::Is)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown language `{name}`")))
    }
}

// The density setting is the theme's: it sets row heights and the room around the paper.
pub(crate) use arke_ui::theme::Density;

/// How long reading a drive's whole file table through the index service took (Properties).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TableTime {
    pub(crate) ms: u64,
    /// Read to the end. Otherwise it was stopped: a walk that had run `ms` (the read starting
    /// part way through) was done first, so the table isn't worth starting before `ms`. That is
    /// under twice the table's time: the read started no later than the table takes, and hadn't
    /// ended.
    pub(crate) done: bool,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

impl TableTime {
    /// Keeps what is known best: a read to the end replaces anything, a stopped read only raises
    /// a lower bound.
    pub(crate) fn learn(
        times: &mut std::collections::BTreeMap<String, Self>,
        volume: String,
        new: Self,
    ) {
        let known = times.get(&volume);
        if new.done || known.is_none_or(|k| !k.done && new.ms > k.ms) {
            let mut new = new;
            new.keep_unknown_keys_of(known);
            times.insert(volume, new);
        }
    }
}

/// Every setting. Written by serde, read by `settings/read.rs`, which names each one.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one bool per on/off setting in settings.json"
)]
pub(crate) struct Settings {
    /// Schema version of the file (see [`SETTINGS_VERSION`]); 0 when the file has none, while
    /// new settings are of this version.
    pub(crate) version: u32,
    /// Pinned folders that do not fit on the tiles: the list under the tiles, in user order. The
    /// ones in no group first, then each group's (`settings/groups.rs`).
    pub(crate) pinned: Vec<PathBuf>,
    /// The groups favorites of the list are in, in order (#1272, #1026). Added in 0.15; older
    /// versions show their favorites in the list.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) favorite_groups: Vec<FavoriteGroup>,
    /// Favorites that are files (#348, #375), in `pinned` with the folders: their rows open the
    /// file instead of listing a folder, and they stay in the list, off the tiles. Kept apart so
    /// the sidebar never asks the disk which favorite is a file.
    pub(crate) favorite_files: Vec<PathBuf>,
    /// Pinned folders on the tiles (at most [`FAVORITES_MAX`]). `None` means the defaults
    /// (Desktop, Downloads, Documents, Pictures, Music, Videos).
    pub(crate) favorites: Option<Vec<PathBuf>>,
    /// Folders pinned to Quick Access in File Explorer as of the last sync into the favorites
    /// (#45). `None` until the first sync. Kept so a folder removed from the favorites here is not
    /// added back while it stays pinned in Windows.
    pub(crate) quick_access_seen: Option<Vec<PathBuf>>,
    /// Recycle Bin row at the end of the pinned list.
    pub(crate) recycle_pinned: bool,
    pub(crate) tab_layout: TabLayout,
    /// Where the tab strip is drawn with the tabs on top (layout edit mode).
    pub(crate) tab_strip_place: TabStripPlace,
    /// Opening a folder in a new tab switches to a tab already showing it instead.
    pub(crate) one_tab_per_folder: bool,
    /// A double click on a tab closes it, but for a pinned one (#471).
    pub(crate) double_click_closes_tab: bool,
    /// What Ctrl+T does (#90).
    pub(crate) new_tab: NewTabAction,
    /// The folder of [`NewTabAction::Folder`]; kept while another action is chosen.
    pub(crate) new_tab_folder: Option<PathBuf>,
    /// What closing the last tab does (#253, #255).
    pub(crate) last_tab: LastTabAction,
    pub(crate) density: Density,
    /// Preview pane on the right.
    pub(crate) preview_pane: bool,
    /// External preview program: Space hands the item to this command line instead of opening
    /// Arke's Quick Look (`external.rs`). Empty: off. Before 0.10 `space_quicklook` (see
    /// `legacy_tools::migrate`).
    pub(crate) external_preview: String,
    /// What the external preview program is sent when the selection moves to another item while
    /// its preview is open: a line for the pipe of `external_preview`, with `{file}` and `{sid}`
    /// (`external.rs`). Empty: nothing is sent (#145).
    pub(crate) external_preview_switch: String,
    /// Where the search box searches when Ctrl+F opens it (#513).
    pub(crate) search_default: crate::explorer::scope::Scope,
    /// Ctrl+T searches the whole PC. Needs an index, off by default.
    pub(crate) global_search: bool,
    /// Global search skips build and package cache folders (`node_modules`, Rust `target`, ...).
    pub(crate) search_skip_build_dirs: bool,
    /// Remember opened files and visited folders to rank "This PC" results
    /// (`search_history.rs`). Local only.
    pub(crate) search_history: bool,
    /// Remember the folders visited, for the path bar's list, the palette and the jump list; off
    /// stops recording them (#977).
    pub(crate) remember_folders: bool,
    /// Remember the commands run from the palette, which it lists first; off stops recording
    /// them (#977).
    pub(crate) remember_commands: bool,
    /// Home lists the files recently used (Windows' own list), unless this is off (#710 #1021).
    pub(crate) home_recent_files: bool,
    /// The parts of Home taken off it by the user (`HomePart::key`: `favorites`, `drives`,
    /// `network`; the recent files have their own switch above, #1551). Unknown keys are kept.
    pub(crate) home_hidden: Vec<String>,
    /// The parts of Home folded to their heading (`HomePart::key`, the recent files too).
    /// Unknown keys are kept.
    pub(crate) home_folded: Vec<String>,
    /// Network locations added to global search by the user. One index each; the last index is used when offline.
    pub(crate) search_network: Vec<PathBuf>,
    /// Also add network drives and recently opened shares to global search automatically.
    pub(crate) search_network_auto: bool,
    /// Auto-added network locations the user removed.
    pub(crate) search_network_excluded: Vec<PathBuf>,
    /// Local drives global search does not index (`D:\`).
    pub(crate) search_skipped_drives: Vec<PathBuf>,
    /// Folders global search does not index. The folder itself is still found, its contents are not.
    pub(crate) search_excluded: Vec<PathBuf>,
    /// The default exclusions the user added back to global search, by their ids
    /// ([`arke_core::index::DefaultRule::id`]).
    pub(crate) search_defaults_added_back: Vec<String>,
    /// Shares the user took out of the Network list: opening one no longer puts it back. The
    /// list itself, the shares opened lately, is kept with the session (`session_state.rs`): it
    /// changes as shares are opened.
    pub(crate) net_places_removed: Vec<PathBuf>,
    /// Saved SFTP, WebDAV and FTP locations (sidebar Network section). Never holds a password:
    /// those stay in Windows Credential Manager.
    pub(crate) remote_places: Vec<RemotePlace>,
    /// Origins (`http://user@host:port`, `ftp://user@host`) the user allowed to connect to
    /// without encryption (plain http, FTP), where the password crosses the network as it is, and
    /// SFTP servers that sign with SHA-1 only (#2465). Per location and per user, never per
    /// network. (Named for http, which came first.)
    pub(crate) insecure_http: Vec<String>,
    /// By location (origin, as [`Self::insecure_http`]), the other servers (`https://host:port`)
    /// the user allowed its requests to be sent on to, without the sign-in (#381, #1404).
    pub(crate) dav_redirects: std::collections::BTreeMap<String, Vec<String>>,
    /// Names the user gave mapped drives, network places and saved remote locations, shown
    /// instead of the default ones (`place_names.rs`). Windows' own labels are never changed.
    pub(crate) place_names: crate::place_names::Names,
    /// Names the user gave favorites (#259), shown on their tile or row in the sidebar only.
    pub(crate) favorite_names: crate::place_names::Names,
    /// The pictures the user chose as favorites' icons (#1205), by the key their names have
    /// (`media/chosen.rs`).
    pub(crate) favorite_icons: std::collections::BTreeMap<String, PathBuf>,
    pub(crate) theme: ThemeMode,
    /// Background of the dark theme.
    pub(crate) dark_shade: DarkShade,
    /// Whose icons files, folders and drives have.
    pub(crate) file_icons: FileIcons,
    /// The sidebar is collapsed to a column of icons (Ctrl+B).
    pub(crate) sidebar_collapsed: bool,
    /// The collapsed sidebar opens over the content while the pointer rests on it (#122).
    pub(crate) sidebar_peek: bool,
    /// This PC's tree opens down to the current folder and scrolls to it (#241); off, the tree
    /// only opens where the user opens it (#299). Off for new installs, as in File Explorer
    /// (#416); a settings file that stores a value keeps it.
    pub(crate) sidebar_follow: bool,
    /// Sidebar sections collapsed to their heading. Before 0.8 only This PC could collapse
    /// (`this_pc_collapsed`, see [`Settings::migrate_this_pc_collapsed`]).
    pub(crate) collapsed_sections: Vec<SidebarSection>,
    /// Sidebar sections hidden from their heading's menu, shown again from the menu of the
    /// sidebar's empty space (#323).
    pub(crate) hidden_sections: Vec<SidebarSection>,
    /// Places taken off the sidebar one by one from their menu (#670, #688, #855, #947, #376): a
    /// drive, the user folder, a cloud folder, a WSL distribution, a Windows folder. Shown again
    /// from "Show hidden items" in the sidebar's menus; Home and the path bar still list them.
    pub(crate) hidden_places: Vec<PathBuf>,
    /// The drives and folders under This PC and Network in the order arranged (`layout/places.rs`,
    /// #1262), empty for the built-in order.
    pub(crate) place_order: Vec<PathBuf>,
    /// The sidebar's sections in the order arranged (`layout.rs` keys: `home`, `favorites`,
    /// `this_pc`, `network`, `tabs`), empty for the built-in order. Unknown keys are skipped and a
    /// section it doesn't name keeps its built-in place, as in [`Settings::menu_order`].
    pub(crate) sidebar_order: Vec<String>,
    /// The sections drawn in the sidebar's bottom row instead of its list (`layout.rs` keys:
    /// `shelf`, `recycle_bin`), once one was moved. `None` until then: those that were not
    /// arranged elsewhere (`layout::foot`).
    pub(crate) sidebar_foot: Option<Vec<String>>,
    /// The pane bar's buttons in the order arranged, the actions' and the view tools' together
    /// (`layout.rs` keys), empty for the built-in order.
    pub(crate) pane_bar_order: Vec<String>,
    /// The pane bar's buttons taken off it (`layout.rs` keys): their keys, menus and commands
    /// still work.
    pub(crate) pane_bar_hidden: Vec<String>,
    /// The navigation group's buttons taken off it (`refresh`, `edit_layout`); Back and Forward
    /// always show.
    pub(crate) nav_hidden: Vec<String>,
    /// The navigation group's buttons in the sidebar's top row, in their order (`layout.rs`
    /// keys: `back`, `forward`, `refresh`, `edit_layout`); one in neither list goes here after
    /// the one before it in the built-in order. Both lists empty: all four here, as built
    /// (`layout::nav_order`).
    pub(crate) nav_sidebar_top: Vec<String>,
    /// The navigation group's buttons at the start of each pane's bar, in their order.
    pub(crate) nav_pane_bar: Vec<String>,
    /// The layout editor has shown, once, the tip on how it works (`workspace/edit_layout.rs`).
    pub(crate) layout_tip_seen: bool,
    pub(crate) accent: Accent,
    pub(crate) tint: Tint,
    /// Stored as `mica` plus `backdrop: "acrylic"` for Acrylic, see [`downgrade_material`].
    pub(crate) material: Material,
    /// UI font name; empty means default.
    pub(crate) font: String,
    /// The weight of ordinary text (400 is regular), one the font has.
    pub(crate) font_weight: u16,
    /// Text size in percent, the text alone; `None` follows the system's.
    pub(crate) text_size: Option<u32>,
    /// Image drawn under the file list.
    pub(crate) background_image: Option<PathBuf>,
    /// Background image opacity in percent.
    pub(crate) background_opacity: u8,
    /// Interface scale in percent (80..=150), on top of the Windows DPI scale.
    pub(crate) ui_scale: u32,
    /// Dragged sidebar width at 100% scale; 0 is the default width.
    pub(crate) sidebar_width: f32,
    /// Height of the sidebar's places (favorites, This PC, Network) above the tabs, dragged on the
    /// line between them, at 100% scale; 0 shares the room by itself (the tabs give way first).
    pub(crate) sidebar_split: f32,
    /// Show hidden items (Ctrl+H, applies to all tabs).
    pub(crate) show_hidden: bool,
    pub(crate) start_location: StartLocation,
    /// The folder of [`StartLocation::Folder`]; kept while another place is chosen.
    pub(crate) start_folder: Option<PathBuf>,
    /// The saved workspace the first window goes to when Arke starts, whatever the start location
    /// is (#1759); chosen in the workspace's menu.
    pub(crate) start_workspace: Option<String>,
    /// Show file extensions. When off the list shows only the stem; rename still edits the full name.
    pub(crate) show_extensions: bool,
    /// Thumbnails for images in grid view; type icons when off.
    pub(crate) show_thumbnails: bool,
    /// Thumbnails on network locations too (shares and mapped drives; never SFTP, WebDAV, FTP or
    /// phones). Reads the files from the server, through the network lane (`media.rs`). On by
    /// default since settings version 4 ([`Settings::migrate_to_4`] switched it on once for older
    /// files); off before.
    pub(crate) network_thumbnails: bool,
    /// Mark the files Git or Subversion says were changed or are new, and what other programs'
    /// icon overlays say of a file.
    pub(crate) status_marks: bool,
    /// The tags the user made, in their order (#312). What is tagged with them is not here but in
    /// a file of its own (`tags.rs`).
    pub(crate) tags: Vec<arke_core::tags::Tag>,
    /// Tags are shown and offered. Off, everything of them is hidden and nothing forgotten.
    pub(crate) tags_on: bool,
    /// An item's tags are written out after its name, not only drawn.
    pub(crate) tag_names: bool,
    /// Default sort for new tabs; changes also apply to tabs that have not picked their own sort.
    pub(crate) sort_by: SortBy,
    pub(crate) sort_descending: bool,
    pub(crate) folders: FolderOrder,
    /// View mode for new tabs.
    pub(crate) default_view: ViewMode,
    /// Icon size of the Icons view for new tabs and folders with no view of their own (#477).
    /// Older files and older versions have none: it stays the size Icons always had.
    pub(crate) default_icon_size: IconSize,
    /// Remember the view and sort for each folder (`folder_views.rs`), like Windows File Explorer.
    /// Off: every tab keeps its own view and sort, following the defaults until changed.
    pub(crate) remember_folder_views: bool,
    /// Keep running in the background after the last window closes, for faster reopening.
    pub(crate) keep_running: bool,
    /// Show folders opened from anywhere in Arke instead of File Explorer (`platform/src/windows/takeover.rs`).
    /// Only while Arke runs in the background; needs `keep_running`.
    pub(crate) open_folders_in_arke: bool,
    /// With `open_folders_in_arke`, Win+E and File Explorer started from the taskbar or Start
    /// (the same verb) open Arke too. Off: File Explorer started on purpose stays File Explorer.
    pub(crate) win_e_opens_arke: bool,
    /// One window: folders from other programs (#11), Win+E and Arke started again open as a tab
    /// in the window used last instead of a window of their own. "Open in new window" still opens
    /// one. Before 0.7 `open_external_in_tab` (see [`Settings::migrate_single_window`]).
    pub(crate) single_window: bool,
    /// What back and forward move through.
    pub(crate) nav_scope: NavScope,
    /// A two-finger swipe left or right on a precision touchpad goes back or forward (#70).
    pub(crate) swipe_nav: bool,
    /// Same-drive Recycle Bin moves done directly instead of through the Windows
    /// engine (`platform/src/windows/fast_recycle.rs`).
    pub(crate) fast_recycle: bool,
    /// Copies of new items on local SSDs done by Arke, several files at once, instead of the
    /// Windows engine (`platform/src/windows/fast_copy.rs`).
    pub(crate) fast_copy: bool,
    pub(crate) language: Language,
    /// What a drag of files with no key held does: File Explorer's rule (a move on the same
    /// drive, a copy to another) or always a copy, as in Total Commander and Double Commander
    /// (`explorer/drop_policy.rs`). No row in Settings yet; the setup guide's preset sets it.
    pub(crate) drag_default: crate::explorer::drop_policy::DragDefault,
    /// Ask before moving to the Recycle Bin. Permanent deletes are always confirmed by Windows.
    pub(crate) confirm_recycle: bool,
    /// Ask when a rename changes the extension.
    pub(crate) warn_extension_change: bool,
    /// Copies, moves and deletes on the same physical drive run one after another.
    pub(crate) queue_same_drive: bool,
    /// Read copies back and compare them with their sources.
    pub(crate) verify_copies: bool,
    /// External copy program: copies and moves go to this command line instead of Arke's engine
    /// (`external.rs`). Empty: off. Before 0.10 `use_teracopy` (see
    /// `legacy_tools::migrate`).
    pub(crate) external_copy: String,
    /// Double click on empty list space goes up one level.
    pub(crate) double_click_up: bool,
    /// Compute folder sizes in the background (local disks only).
    pub(crate) folder_sizes: bool,
    /// Treat dot-prefixed items (`.git`, `.vscode`) as hidden.
    pub(crate) hide_dotfiles: bool,
    /// Show protected system files (hidden + system). Hidden by default even when hidden items are shown.
    pub(crate) show_protected: bool,
    /// Open with a single click instead of double.
    pub(crate) single_click: bool,
    /// With [`single_click`](Self::single_click): resting the pointer on an item selects it, as
    /// Windows' "Single-click to open an item (point to select)" (#46). Off: it only highlights,
    /// as File Explorer on Windows 11 does.
    pub(crate) point_to_select: bool,
    /// An archive that is opened is a folder in Arke even when another program is the default for
    /// its type (#2069).
    pub(crate) archives_as_folders: bool,
    /// Selection checkboxes to the left of items.
    pub(crate) show_checkboxes: bool,
    /// The item count and the selection's summary in a thin status row under the list (#528).
    /// On by default; files from before it load with it on.
    pub(crate) status_chip: bool,
    /// Group the folders that have no grouping of their own (the default grouping, #1748,
    /// #1749). Kept as the switch it was, so an older version reads it: on groups by the sort
    /// column there, whatever [`group_by`](Self::group_by) says. Off: no groups.
    pub(crate) group_rows: bool,
    /// With [`group_rows`](Self::group_rows) on: the column the groups follow; `None` follows the
    /// sort's own column, as the switch always did. An older version ignores it and keeps it.
    pub(crate) group_by: Option<SortBy>,
    /// Folders form a group of their own in the default grouping (#995). An older version ignores
    /// it and keeps it.
    pub(crate) group_folders_own: bool,
    /// Details view: folders get an expand arrow and list their contents indented below them.
    pub(crate) details_tree: bool,
    /// Full date and time for modified dates instead of the short form ("Today 07:49").
    pub(crate) full_dates: bool,
    /// Visible columns in details view.
    pub(crate) show_modified: bool,
    /// Created column in details view, hidden by default.
    pub(crate) show_created: bool,
    /// Resized column widths, shared app-wide.
    pub(crate) column_widths: ColumnWidths,
    /// Width the preview pane was dragged to, app-wide (`None`: follows the window).
    pub(crate) preview_width: Option<u16>,
    /// The width of the pane's room (what the list and the preview share) when the preview was
    /// dragged to `preview_width`: the width is kept as a share of it as the window changes.
    /// `None` with a width saved before this existed: the width is taken as it is.
    pub(crate) preview_room: Option<u16>,
    /// Share of the preview pane's height the dragged preview content takes above its details, in
    /// thousandths (`None`: automatic, from the content's shape).
    pub(crate) preview_split: Option<u16>,
    /// The preview pane's details under the preview are folded away, so the preview takes their
    /// room (#180).
    pub(crate) preview_info_hidden: bool,
    /// Size Quick Look's card was dragged to, app-wide (`None`: follows the window).
    pub(crate) look_width: Option<u16>,
    pub(crate) look_height: Option<u16>,
    /// The volume videos and audio files were last played at in Quick Look, in percent, and
    /// whether they were muted: the next one starts the same way (#1482).
    pub(crate) video_volume: u8,
    pub(crate) video_muted: bool,
    /// Column view: the parent and current folder columns' widths.
    pub(crate) column_view_widths: ColumnViewWidths,
    pub(crate) show_type: bool,
    pub(crate) show_size: bool,
    /// Extension, Attributes (R/H/S/A), Link target, Dimensions, Length and Bitrate columns,
    /// hidden by default.
    pub(crate) show_extension: bool,
    pub(crate) show_attributes: bool,
    pub(crate) show_link_target: bool,
    pub(crate) show_dimensions: bool,
    pub(crate) show_length: bool,
    pub(crate) show_bitrate: bool,
    /// Details columns after Name, left to right, as dragged in the header (`prefs::Col` keys).
    /// Unknown keys are ignored and missing columns keep their default place, so files from
    /// other versions still load.
    pub(crate) column_order: Vec<String>,
    /// Sizes in base 1000 instead of 1024 (the Windows default).
    pub(crate) decimal_sizes: bool,
    /// The Size column shows every size in KB, like File Explorer (#1049).
    pub(crate) kb_sizes: bool,
    /// Notification area icon while running in the background.
    pub(crate) tray_icon: bool,
    /// Arke context menu entries turned off (keys from `menu_layout::ENTRIES`), and other programs'
    /// items left out of the main menu (`menu_layout::hidden_item`). What isn't known is kept.
    pub(crate) menu_hidden: Vec<String>,
    /// Arke context menu entries in the order Arke 0.13 and earlier let them be dragged to (keys
    /// from `menu_order::DEFAULT`), empty for the built-in order (#263). Read only to make
    /// [`Settings::menu_layout`] from (`migrate_to_3`), and kept for those versions.
    pub(crate) menu_order: Vec<String>,
    /// The order of the context menus' rows, their lines and the icon row, as arranged in
    /// Settings › Context menu (`menu_layout.rs` tokens), empty while the menus are as built.
    /// Unknown tokens are ignored and entries it doesn't mention keep their built-in place, so
    /// files from other versions still load (#1431, #823).
    pub(crate) menu_layout: Vec<String>,
    /// Windows commands pinned to the main menu from "More options" (`explorer_menu::pin_key` keys, in pin order).
    pub(crate) menu_pinned: Vec<String>,
    /// The user's own commands (`custom_commands.rs`), in the order the menus have them.
    pub(crate) commands: Vec<crate::custom_commands::CustomCommand>,
    /// Where each pinned command comes from, learned from the menus seen
    /// (`shell::MenuHandler::owner`): an extension's class id, `verb:<verb>` for a
    /// registry command, `command:{CLSID}` for a packaged app's, `-` for none of those (left to
    /// the whole Windows menu). Empty: learned by an older version, learned again. Lets a pinned
    /// command show before the whole Windows menu is read (#129, #278).
    pub(crate) menu_pin_owners: std::collections::BTreeMap<String, String>,
    /// Pinned commands, by pin key: the canonical verb of the row that was pinned. Two programs
    /// may name a command alike; this tells them apart when the menu's order changes (#2445).
    pub(crate) menu_pin_verbs: std::collections::BTreeMap<String, String>,
    /// Packaged apps' pinned commands (`command:{CLSID}` owners): the item kinds they are for,
    /// from the app's manifest and the menus they were seen in (`item_kind` in
    /// `platform/src/windows/menu_parts.rs`).
    pub(crate) menu_pin_types: std::collections::BTreeMap<String, Vec<String>>,
    /// Extensions' pinned commands, by pin key: the item kinds (`item_kind` in
    /// `platform/src/windows/menu_parts.rs`) the extension showed them for when last read. An
    /// extension decides for itself whether it adds an item, so its row is drawn ahead only where
    /// it showed last time (#278). For a packaged app's command, the kinds its app registered it
    /// for (`menu_pin_types`) where it wasn't there last time, each with a `!` before it.
    pub(crate) menu_pin_seen: std::collections::BTreeMap<String, Vec<String>>,
    /// "More options" has shown, once, the line saying its pins keep a command in the main menu.
    pub(crate) pin_hint_seen: bool,
    /// The Windows and other programs' items of the context menu are shown in the main menu,
    /// under a line, instead of inside "More options".
    pub(crate) expand_more_options: bool,
    /// How "Copy path" writes paths: in quotes, as they are, or with forward slashes (#408 #391).
    pub(crate) copy_path_style: CopyPathStyle,
    /// How many rows those items had when last read, by kind of target (`file`, `folder`,
    /// `background`): the main menu keeps that many empty rows for them while they are read, so
    /// it doesn't jump when they arrive.
    pub(crate) more_options_rows: std::collections::BTreeMap<String, u32>,
    /// How long reading each drive's whole file table through the index service took (`C:\`
    /// keys), as last measured by Properties: a folder walk that has taken longer than that is
    /// overtaken by a read of the table (`properties.rs`).
    pub(crate) mft_list: std::collections::BTreeMap<String, TableTime>,
    /// Shortcuts changed in Settings: command id (`commands.rs`) to its keys, empty when the
    /// command has none. Only changes are stored; a command that is absent keeps its defaults.
    pub(crate) shortcuts: std::collections::BTreeMap<String, Vec<String>>,
    /// Commands run from the command palette, newest first.
    pub(crate) recent_commands: Vec<String>,
    /// Auto update: channel (`None` follows this build's channel), whether to check automatically,
    /// and the last check time (Unix seconds).
    pub(crate) update_channel_choice: Option<crate::build_info::Channel>,
    pub(crate) update_auto: bool,
    pub(crate) update_checked: Option<u64>,
    /// The update whose notice bar was closed (`Some("0.4.0")`): it doesn't come back for that
    /// version, only for a newer one.
    pub(crate) update_dismissed: Option<String>,
    /// Download route for updates (`update_route.rs`): empty for GitHub directly, an https prefix
    /// or an HTTP proxy `host:port`. Only update checks and downloads use it.
    pub(crate) update_route: String,
    /// Windows' RedirectionGuard is on for every program on this PC (a policy): the copy Arke
    /// started again through the desktop shell still had it, so later starts don't try that
    /// (`platform/src/windows/redirection_guard.rs`). Cleared by a start without it. Per machine:
    /// not exported.
    pub(crate) redirection_guard_by_policy: bool,
    /// The AppUserModelID Arke last gave the user's pinned shortcuts to it (#589,
    /// `platform/src/windows/app_id.rs`); done again only for another ID. Per machine: not
    /// exported.
    pub(crate) taskbar_pins_id: Option<String>,
    /// What's new (`whats_new.rs`): open it after an update, and the version it last saw (`None`
    /// before Arke 0.4 recorded it).
    pub(crate) whats_new_auto: bool,
    pub(crate) whats_new_seen: Option<String>,
    /// The update whose page was read before it was installed (`Some("0.12.0")`, from its
    /// notice, the Updates card or the tray): after restarting into it, only a notice says so.
    pub(crate) whats_new_previewed: Option<String>,
    /// "Open with": the apps (exe paths) the user added.
    pub(crate) open_with_extra: Vec<PathBuf>,
    /// Start in the background at Windows sign-in, via a shortcut in the Startup folder (no registry).
    pub(crate) autostart: bool,
    /// A shortcut in the Start menu (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Arke.lnk`),
    /// rewritten at every start so it follows a moved exe. No registry.
    pub(crate) start_menu: bool,
    /// The first-run card offering the Start menu shortcut was answered or dismissed.
    pub(crate) start_menu_offered: bool,
    /// The welcome page (`workspace/welcome.rs`) was finished or left, so it isn't offered again;
    /// it still opens from Settings › About and the command palette.
    pub(crate) onboarding_done: bool,
    /// What's new has shown, once, the entry offering the welcome page to someone who updated.
    pub(crate) onboarding_offered: bool,
    // The recent folders, the last session's windows and the places of the windows are kept
    // apart, in `session.json` (`session_state.rs`): they change with every folder opened.
    /// Keys this version doesn't know, such as a later version's settings: kept and written back
    /// as they were, so those settings survive going back to this version and forward again.
    /// Never holds [`HANDLED_KEYS`].
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
    /// The entries of the lists above this version can't read (a later version's, a slip in an
    /// edit by hand), by setting, each with its place in the list: written back there as they were
    /// ([`to_file`]).
    #[serde(skip)]
    pub(crate) kept: std::collections::BTreeMap<String, Vec<(usize, serde_json::Value)>>,
}

impl Default for Settings {
    #[expect(clippy::too_many_lines, reason = "one line per setting")]
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            pinned: Vec::new(),
            favorites: None,
            quick_access_seen: None,
            recycle_pinned: true,
            tab_layout: TabLayout::default(),
            tab_strip_place: TabStripPlace::default(),
            one_tab_per_folder: true,
            double_click_closes_tab: false,
            new_tab: NewTabAction::default(),
            new_tab_folder: None,
            last_tab: LastTabAction::default(),
            density: Density::default(),
            preview_pane: false,
            external_preview: String::new(),
            external_preview_switch: String::new(),
            search_default: crate::explorer::scope::Scope::Subfolders,
            global_search: false,
            search_network: Vec::new(),
            search_network_auto: true,
            search_network_excluded: Vec::new(),
            search_skipped_drives: Vec::new(),
            search_excluded: Vec::new(),
            search_defaults_added_back: Vec::new(),
            search_skip_build_dirs: false,
            search_history: true,
            remember_folders: true,
            remember_commands: true,
            home_recent_files: true,
            home_hidden: Vec::new(),
            home_folded: Vec::new(),
            net_places_removed: Vec::new(),
            remote_places: Vec::new(),
            insecure_http: Vec::new(),
            dav_redirects: std::collections::BTreeMap::new(),
            place_names: crate::place_names::Names::new(),
            favorite_names: crate::place_names::Names::new(),
            favorite_icons: std::collections::BTreeMap::new(),
            favorite_files: Vec::new(),
            favorite_groups: Vec::new(),
            theme: ThemeMode::default(),
            accent: Accent::default(),
            tint: Tint::default(),
            material: Material::default(),
            dark_shade: DarkShade::default(),
            file_icons: FileIcons::default(),
            sidebar_collapsed: false,
            sidebar_peek: false,
            sidebar_follow: false,
            collapsed_sections: Vec::new(),
            hidden_sections: Vec::new(),
            hidden_places: Vec::new(),
            place_order: Vec::new(),
            sidebar_order: Vec::new(),
            sidebar_foot: None,
            pane_bar_order: Vec::new(),
            pane_bar_hidden: Vec::new(),
            nav_hidden: Vec::new(),
            nav_sidebar_top: Vec::new(),
            nav_pane_bar: Vec::new(),
            layout_tip_seen: false,
            font: String::new(),
            font_weight: 400,
            text_size: None,
            background_image: None,
            background_opacity: 20,
            ui_scale: 100,
            sidebar_width: 0.,
            sidebar_split: 0.,
            show_hidden: false,
            start_location: StartLocation::default(),
            start_folder: None,
            start_workspace: None,
            show_extensions: true,
            show_thumbnails: true,
            network_thumbnails: true,
            status_marks: true,
            tags: Vec::new(),
            tags_on: true,
            tag_names: false,
            sort_by: SortBy::default(),
            sort_descending: false,
            folders: FolderOrder::default(),
            default_view: ViewMode::default(),
            default_icon_size: IconSize::default(),
            remember_folder_views: true,
            keep_running: true,
            open_folders_in_arke: false,
            win_e_opens_arke: false,
            single_window: true,
            nav_scope: NavScope::AcrossTabs,
            swipe_nav: true,
            fast_recycle: true,
            fast_copy: true,
            language: Language::default(),
            drag_default: crate::explorer::drop_policy::DragDefault::Explorer,
            confirm_recycle: false,
            warn_extension_change: true,
            queue_same_drive: true,
            verify_copies: false,
            external_copy: String::new(),
            double_click_up: false,
            folder_sizes: true,
            // As every Linux file manager does: the home folder is full of them.
            hide_dotfiles: cfg!(unix),
            show_protected: false,
            single_click: false,
            point_to_select: true,
            archives_as_folders: false,
            full_dates: false,
            show_modified: true,
            show_created: false,
            column_widths: ColumnWidths::default(),
            preview_width: None,
            preview_room: None,
            preview_split: None,
            preview_info_hidden: false,
            look_width: None,
            look_height: None,
            video_volume: 100,
            video_muted: false,
            column_view_widths: ColumnViewWidths::default(),
            show_type: true,
            show_size: true,
            show_extension: false,
            show_attributes: false,
            show_link_target: false,
            show_dimensions: false,
            show_length: false,
            show_bitrate: false,
            column_order: Vec::new(),
            decimal_sizes: false,
            kb_sizes: false,
            tray_icon: true,
            menu_hidden: Vec::new(),
            menu_order: Vec::new(),
            menu_layout: Vec::new(),
            menu_pinned: Vec::new(),
            commands: Vec::new(),
            menu_pin_owners: std::collections::BTreeMap::new(),
            menu_pin_verbs: std::collections::BTreeMap::new(),
            menu_pin_types: std::collections::BTreeMap::new(),
            menu_pin_seen: std::collections::BTreeMap::new(),
            pin_hint_seen: false,
            expand_more_options: false,
            copy_path_style: CopyPathStyle::default(),
            more_options_rows: std::collections::BTreeMap::new(),
            mft_list: std::collections::BTreeMap::new(),
            shortcuts: std::collections::BTreeMap::new(),
            recent_commands: Vec::new(),
            update_channel_choice: None,
            update_auto: true,
            update_checked: None,
            update_dismissed: None,
            update_route: String::new(),
            redirection_guard_by_policy: false,
            taskbar_pins_id: None,
            whats_new_auto: true,
            whats_new_seen: None,
            whats_new_previewed: None,
            open_with_extra: Vec::new(),
            show_checkboxes: false,
            status_chip: true,
            group_rows: false,
            group_by: None,
            group_folders_own: false,
            details_tree: false,
            autostart: false,
            start_menu: false,
            start_menu_offered: false,
            onboarding_done: false,
            onboarding_offered: false,
            other: serde_json::Map::new(),
            kept: std::collections::BTreeMap::new(),
        }
    }
}

/// Max entries in the sidebar Network section.
pub(crate) const NET_PLACES_MAX: usize = 6;
/// Most removed shares remembered; the oldest removal is forgotten first.
const NET_PLACES_REMOVED_MAX: usize = 100;

impl Settings {
    /// Default sort from settings.
    pub(crate) fn default_sort(&self) -> SortSpec {
        SortSpec::by(
            self.sort_by.column(),
            !self.sort_descending,
            self.folders == FolderOrder::Mixed,
        )
        .with_always_first(self.folders == FolderOrder::AlwaysFirst)
    }

    /// The grouping of a folder that has none of its own (#1748, #1749). Off, the column is
    /// left out: it only counts while grouped.
    pub(crate) fn default_grouping(&self) -> Grouping {
        Grouping {
            on: self.group_rows,
            by: self
                .group_rows
                .then_some(self.group_by)
                .flatten()
                .map(SortBy::column),
            folders_own: self.group_folders_own,
        }
    }

    /// A share typed in the path bar: no longer removed, so opening it lists it again. Only
    /// visits by other ways (a link, history) leave a removed share out.
    pub(crate) fn unforget_share(&mut self, path: &Path) {
        if let Some(share) = arke_core::net::share_root(path) {
            self.net_places_removed
                .retain(|p| !arke_core::path::same(p, &share));
        }
    }

    /// Keeps a share out of the Network list for good (the list itself is the session's,
    /// [`SettingsStore::forget_share`] takes it out of both): visiting it later does not add it
    /// again, unless it is typed in the path bar (`unforget_share`).
    pub(crate) fn forget_share(&mut self, share: &Path) {
        if !self
            .net_places_removed
            .iter()
            .any(|p| arke_core::path::same(p, share))
        {
            self.net_places_removed.push(share.to_path_buf());
            let extra = self
                .net_places_removed
                .len()
                .saturating_sub(NET_PLACES_REMOVED_MAX);
            self.net_places_removed.drain(..extra);
        }
        self.place_names.remove(&crate::place_names::key(share));
    }

    /// Adds or updates a saved remote location (same URL replaces), newest first.
    pub(crate) fn save_remote_place(&mut self, mut place: RemotePlace) {
        let saved = self.remote_places.iter().position(|p| p.url == place.url);
        let saved = saved.map(|ix| self.remote_places.remove(ix));
        place.keep_unknown_keys_of(saved.as_ref());
        self.remote_places.retain(|p| p.url != place.url);
        self.remote_places.insert(0, place);
    }

    /// The web page `typed` is the address of, as typed, for the browser to open as it does from
    /// File Explorer's address bar (#1627). `None` for anything else, and for an address on a
    /// WebDAV server the user has: a saved one, or the one `current` is on. A new WebDAV server is
    /// added in the dialog for it, or typed as `davs://`.
    pub(crate) fn web_page(&self, typed: &str, current: Option<&Path>) -> Option<String> {
        let typed = arke_core::path::unquote(typed);
        let page = arke_core::remote::web_address(typed)?;
        let same_server = |place: &Path| {
            arke_core::remote::RemoteUrl::from_path(place).is_some_and(|url| {
                url.scheme.is_dav() && url.host == page.host && url.port == page.port
            })
        };
        let known = current.is_some_and(same_server)
            || self.remote_places.iter().any(|p| same_server(&p.url));
        (!known).then(|| typed.to_owned())
    }

    pub(crate) fn forget_remote_place(&mut self, url: &Path) {
        self.remote_places.retain(|p| p.url != url);
        self.place_names.remove(&crate::place_names::key(url));
    }

    /// Allows or takes back plain-http sign-in for a server (`origin`, see `RemoteUrl::origin`).
    pub(crate) fn set_insecure_http(&mut self, origin: &str, allowed: bool) {
        self.insecure_http.retain(|o| o != origin);
        if allowed {
            self.insecure_http.push(origin.to_owned());
        }
    }

    /// Allows or takes back a location's (`origin`) requests being sent on to `server`.
    pub(crate) fn set_dav_redirect(&mut self, origin: &str, server: &str, allowed: bool) {
        let servers = self.dav_redirects.entry(origin.to_owned()).or_default();
        servers.retain(|s| s != server);
        if allowed {
            servers.push(server.to_owned());
        }
        if servers.is_empty() {
            self.dav_redirects.remove(origin);
        }
    }

    /// Folders on the tiles: the custom list, or the known folders (excluding the profile folder itself).
    pub(crate) fn tiles(&self, places: &[crate::shell::Place]) -> Vec<PathBuf> {
        use crate::shell::{KnownFolder, PlaceKind};
        match &self.favorites {
            Some(list) => list.clone(),
            None => places
                .iter()
                .filter(|p| matches!(p.kind, PlaceKind::Folder(kf) if kf != KnownFolder::Profile))
                .map(|p| p.path.clone())
                .take(FAVORITES_MAX)
                .collect(),
        }
    }

    /// The favorites Home shows as cards: the tiles. With every favorite shown as a list
    /// ([`Self::favorites_in_list`]) there are none, so the folders that would be the tiles: how
    /// the sidebar shows them doesn't change Home (#1602).
    pub(crate) fn home_favorites(&self, places: &[crate::shell::Place]) -> Vec<PathBuf> {
        if !self.favorites_in_list() {
            return self.tiles(places);
        }
        let folders = self.pinned.iter().filter(|p| !self.is_favorite_file(p));
        folders.take(FAVORITES_MAX).cloned().collect()
    }

    /// Where the favorite at `path`, moved to place `to` of [`Self::home_favorites`], goes: into
    /// the group of the one there, which Home doesn't show.
    pub(crate) fn home_slot(&self, path: &Path, to: usize) -> PinSlot {
        if !self.favorites_in_list() {
            return PinSlot::Tile(to);
        }
        let mut folders =
            (0..self.pinned.len()).filter(|&ix| !self.is_favorite_file(&self.pinned[ix]));
        let Some(ix) = folders.nth(to) else {
            return PinSlot::List(self.pinned.len());
        };
        let from = self.pinned.iter().position(|p| p == path);
        // Taken out of a zone before, it leaves the places in this one as they are, so it goes
        // behind the one there to stand where it was put.
        let zone = |ix| self.row_slot(ix, false).group();
        let behind = from.is_some_and(|from| from < ix && zone(from) != zone(ix));
        self.row_slot(ix, behind)
    }

    /// What is known of the commands pinned to the menu.
    pub(crate) fn known_pins(&self) -> KnownPins {
        KnownPins {
            owners: self.menu_pin_owners.clone(),
            verbs: self.menu_pin_verbs.clone(),
            types: self.menu_pin_types.clone(),
            seen: self.menu_pin_seen.clone(),
        }
    }

    pub(crate) fn set_known_pins(&mut self, known: KnownPins) {
        self.menu_pin_owners = known.owners;
        self.menu_pin_verbs = known.verbs;
        self.menu_pin_types = known.types;
        self.menu_pin_seen = known.seen;
    }

    /// Forgets what was learned of the command `key`, unpinned from the menu.
    pub(crate) fn forget_pin(&mut self, key: &str) {
        self.menu_pin_seen.remove(key);
        self.menu_pin_verbs.remove(key);
        if let Some(owner) = self.menu_pin_owners.remove(key)
            && !self.menu_pin_owners.values().any(|o| *o == owner)
        {
            self.menu_pin_types.remove(&owner);
        }
    }

    /// Whether the folder is pinned, on the tiles or in the list.
    pub(crate) fn is_pinned(&self, path: &Path, places: &[crate::shell::Place]) -> bool {
        self.pinned.iter().any(|p| p == path) || self.tiles(places).iter().any(|p| p == path)
    }

    /// Pins to the tiles if there is room, otherwise to the list. Already pinned folders stay put. Returns where it went.
    /// With every favorite shown as a list ([`Self::favorites_in_list`]) it joins the list, which
    /// stays the way the user chose.
    pub(crate) fn pin(&mut self, path: &Path, places: &[crate::shell::Place]) -> PinPlace {
        if self.is_pinned(path, places) {
            return PinPlace::Already;
        }
        if self.favorites_in_list() {
            self.add_row(path);
            return PinPlace::AsList;
        }
        let mut tiles = self.tiles(places);
        if tiles.len() < FAVORITES_MAX {
            tiles.push(path.to_path_buf());
            self.favorites = Some(tiles);
            PinPlace::Tiles
        } else {
            self.add_row(path);
            PinPlace::List
        }
    }

    /// Drags a pinned folder to `slot`: reorders within an area, moves across areas.
    /// Dropping a list entry on full tiles swaps it with that tile (the displaced tile takes its
    /// list slot, but none in a group, which only takes what is put there).
    pub(crate) fn place_pin(&mut self, path: &Path, slot: PinSlot, places: &[crate::shell::Place]) {
        // A file stays in the list (#348).
        if matches!(slot, PinSlot::Tile(_)) && self.is_favorite_file(path) {
            return;
        }
        let mut tiles = self.tiles(places);
        let in_tiles = tiles.iter().position(|p| p == path);
        match (slot, in_tiles) {
            (PinSlot::Tile(to), Some(from)) => {
                let moved = tiles.remove(from);
                tiles.insert(to.min(tiles.len()), moved);
            }
            (PinSlot::Tile(to), None) => {
                // Unpinned folders cannot be added by dragging.
                let Some(from) = self.take_row(path) else {
                    return;
                };
                let moved = path.to_path_buf();
                if tiles.len() >= FAVORITES_MAX {
                    let to = to.min(tiles.len() - 1);
                    let bumped = std::mem::replace(&mut tiles[to], moved);
                    let from = from.group().map_or(from, |_| PinSlot::List(0));
                    self.insert_row(bumped, from);
                } else {
                    tiles.insert(to.min(tiles.len()), moved);
                }
            }
            (PinSlot::List(_) | PinSlot::Group { .. }, _) => {
                if self.take_row(path).is_none() {
                    let Some(from) = in_tiles else {
                        return;
                    };
                    tiles.remove(from);
                }
                self.insert_row(path.to_path_buf(), slot);
            }
        }
        self.favorites = Some(tiles);
    }

    /// Puts a folder in at `slot`, an insertion point (a tile or list index, past the end means
    /// last), whether or not it was pinned: one already on the tiles or in the list moves there.
    /// On full tiles the last other tile makes room, going to the top of the list. Returns where
    /// the folder ended up.
    pub(crate) fn insert_pin(
        &mut self,
        path: &Path,
        slot: PinSlot,
        places: &[crate::shell::Place],
    ) -> PinSlot {
        // A file stays where it is in the list (#348): a tile is a folder's.
        if matches!(slot, PinSlot::Tile(_))
            && self.is_favorite_file(path)
            && let Some(at) = self.listed_slot(path)
        {
            return at;
        }
        let mut tiles = self.tiles(places);
        let tile = tiles.iter().position(|p| p == path);
        tiles.retain(|p| p != path);
        // `at` counted with the folder still there, at `from`.
        let without = |at: usize, from: usize| if from < at { at - 1 } else { at };
        let landed = match (slot, self.take_row(path)) {
            (PinSlot::Tile(at), _) => {
                let at = tile.map_or(at, |from| without(at, from)).min(tiles.len());
                tiles.insert(at, path.to_path_buf());
                if tiles.len() > FAVORITES_MAX
                    && let Some(last) = tiles.iter().rposition(|p| p != path)
                {
                    self.insert_row(tiles.remove(last), PinSlot::List(0));
                }
                PinSlot::Tile(tiles.iter().position(|p| p == path).unwrap_or(at))
            }
            (PinSlot::List(at), Some(PinSlot::List(from))) => {
                self.insert_row(path.to_path_buf(), PinSlot::List(without(at, from)))
            }
            (
                PinSlot::Group { group, at },
                Some(PinSlot::Group {
                    group: was,
                    at: from,
                }),
            ) if group == was => {
                let at = without(at, from);
                self.insert_row(path.to_path_buf(), PinSlot::Group { group, at })
            }
            (slot, _) => self.insert_row(path.to_path_buf(), slot),
        };
        self.favorites = Some(tiles);
        landed
    }

    /// Puts dragged `items` (each with whether it is a folder) in at `slot`, in their order
    /// ([`Self::insert_pin`]). A file has no tile (#348): at the tiles it goes to the end of the
    /// list, as from its menu ([`Self::pin_file`]).
    pub(crate) fn insert_pins(
        &mut self,
        items: &[(PathBuf, bool)],
        slot: PinSlot,
        places: &[crate::shell::Place],
    ) {
        let mut at = slot;
        for (path, folder) in items {
            if !folder {
                if matches!(at, PinSlot::Tile(_)) {
                    self.pin_file(path);
                    continue;
                }
                if !self.is_favorite_file(path) {
                    self.favorite_files.push(path.clone());
                }
            }
            let landed = self.insert_pin(path, at, places);
            // A file that stayed in its group doesn't take the ones after it there.
            if landed.group().is_none() || landed.group() == at.group() {
                at = landed.after();
            }
        }
    }

    /// Unpins, from the tiles or the list. The name and the icon the user gave it go with it.
    pub(crate) fn unpin(&mut self, path: &Path, places: &[crate::shell::Place]) {
        let tiles = self.tiles(places);
        if tiles.iter().any(|p| p == path) {
            self.favorites = Some(tiles.into_iter().filter(|p| p != path).collect());
        }
        self.take_row(path);
        self.favorite_files.retain(|p| p != path);
        self.favorite_names.remove(&crate::place_names::key(path));
        self.set_favorite_icon(path, None);
    }

    /// The picture the user chose as the icon of the favorite at `path` (#1205).
    pub(crate) fn favorite_icon(&self, path: &Path) -> Option<&Path> {
        if self.favorite_icons.is_empty() {
            return None;
        }
        self.favorite_icons
            .get(&crate::place_names::key(path))
            .map(PathBuf::as_path)
    }

    /// What the icon of the favorite at `path` is made from.
    pub(crate) fn favorite_look<'a>(&self, path: &'a Path) -> crate::media::Favorite<'a> {
        crate::media::Favorite {
            path,
            file: self.is_favorite_file(path),
            chose: self.favorite_icon(path).map(Path::to_path_buf),
        }
    }

    /// Gives a favorite an icon of its own; `None` brings back the one it has without.
    pub(crate) fn set_favorite_icon(&mut self, path: &Path, picture: Option<PathBuf>) {
        let key = crate::place_names::key(path);
        match picture {
            Some(picture) => self.favorite_icons.insert(key, picture),
            None => self.favorite_icons.remove(&key),
        };
    }

    /// [`Self::unpin`], returning what [`Self::put_back_favorite`] puts back. `None` when `path`
    /// isn't a favorite.
    pub(crate) fn take_favorite(
        &mut self,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> Option<RemovedFavorite> {
        let tile = self.tiles(places).iter().position(|p| p == path);
        let removed = RemovedFavorite {
            slot: tile.map(PinSlot::Tile).or_else(|| self.listed_slot(path))?,
            group: self.favorite_group(path).cloned(),
            path: path.to_path_buf(),
            name: self.favorite_name(path).map(str::to_owned),
            icon: self.favorite_icon(path).map(Path::to_path_buf),
            file: self.is_favorite_file(path),
            default_tiles: self.favorites.is_none(),
        };
        self.unpin(path, places);
        Some(removed)
    }

    /// Undoes [`Self::take_favorite`]: the favorite goes back to its slot as it was, a file or a
    /// folder, with its name. Tiles that were the defaults, and hold the same again, are unset
    /// again.
    pub(crate) fn put_back_favorite(
        &mut self,
        removed: &RemovedFavorite,
        places: &[crate::shell::Place],
    ) {
        // First: a file never goes on the tiles.
        if removed.file && !self.is_favorite_file(&removed.path) {
            self.favorite_files.push(removed.path.clone());
        }
        let slot = match (removed.slot, &removed.group) {
            (PinSlot::Group { at, .. }, Some(was)) => self
                .group_without(was, &removed.path)
                .map_or(PinSlot::List(usize::MAX), |group| PinSlot::Group {
                    group,
                    at,
                }),
            (slot, _) => slot,
        };
        self.insert_pin(&removed.path, slot, places);
        if removed.default_tiles {
            let tiles = self.favorites.take();
            if tiles.as_ref() != Some(&self.tiles(places)) {
                self.favorites = tiles;
            }
        }
        if let Some(name) = removed.name.clone() {
            self.favorite_names
                .insert(crate::place_names::key(&removed.path), name);
        }
        self.set_favorite_icon(&removed.path, removed.icon.clone());
    }

    /// Pins or unpins. Returns where the pin went, or `None` when unpinned.
    pub(crate) fn toggle_pin(
        &mut self,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> Option<PinPlace> {
        if self.is_pinned(path, places) {
            self.unpin(path, places);
            None
        } else {
            Some(self.pin(path, places))
        }
    }

    /// Moves a tile to the front of the list below.
    pub(crate) fn move_to_list(&mut self, path: &Path, places: &[crate::shell::Place]) {
        let tiles = self.tiles(places);
        if !tiles.iter().any(|p| p == path) {
            return;
        }
        self.favorites = Some(tiles.into_iter().filter(|p| p != path).collect());
        self.take_row(path);
        self.insert_row(path.to_path_buf(), PinSlot::List(0));
    }

    /// Moves a list entry to the last tile. Returns `false` and does nothing if the tiles are full.
    pub(crate) fn move_to_tiles(&mut self, path: &Path, places: &[crate::shell::Place]) -> bool {
        let mut tiles = self.tiles(places);
        if tiles.iter().any(|p| p == path) {
            return true;
        }
        // A file has no tile (#348).
        if tiles.len() >= FAVORITES_MAX || self.is_favorite_file(path) {
            return false;
        }
        self.take_row(path);
        tiles.push(path.to_path_buf());
        self.favorites = Some(tiles);
        true
    }

    /// Every favorite is a row of the list, none a tile: "Show all as list" in the Favorites
    /// heading's menu (#924, #522), the compact look that was there all along but hard to find.
    /// The default tiles (`favorites` unset) are tiles, whatever places they are made of.
    pub(crate) fn favorites_in_list(&self) -> bool {
        !self.pinned.is_empty() && self.favorites.as_ref().is_some_and(Vec::is_empty)
    }

    /// "Show all as list": the tiles go to the top of the list, in their order; picked again, the
    /// first of the list go back to the tiles, as many as they hold. Names and order are kept, and
    /// so are the groups: only the ungrouped ones go.
    pub(crate) fn set_favorites_in_list(&mut self, list: bool, places: &[crate::shell::Place]) {
        let mut tiles = self.tiles(places);
        if list {
            tiles.retain(|p| !self.pinned.contains(p));
            tiles.append(&mut self.pinned);
            self.pinned = tiles;
            self.favorites = Some(Vec::new());
        } else {
            // Files stay in the list: a tile is a folder's.
            let mut room = FAVORITES_MAX.saturating_sub(tiles.len());
            let mut ungrouped = 0..self.ungrouped();
            let files = &self.favorite_files;
            self.pinned.retain(|p| {
                if ungrouped.next().is_none() || room == 0 || files.contains(p) {
                    return true;
                }
                room -= 1;
                tiles.push(p.clone());
                false
            });
            self.favorites = Some(tiles);
        }
    }

    /// Whether [`Self::set_favorites_in_list`] has a row to put on the tiles again: a folder that
    /// is in no group.
    pub(crate) fn has_row_for_tiles(&self) -> bool {
        let ungrouped = self.pinned.iter().take(self.ungrouped());
        ungrouped.into_iter().any(|p| !self.is_favorite_file(p))
    }

    /// Whether the favorite at `path` is a file (#348).
    pub(crate) fn is_favorite_file(&self, path: &Path) -> bool {
        self.favorite_files.iter().any(|p| p == path)
    }

    /// Adds a file to the favorites (#348): at the end of the list, never on the tiles.
    pub(crate) fn pin_file(&mut self, path: &Path) -> PinPlace {
        if self.pinned.iter().any(|p| p == path) {
            return PinPlace::Already;
        }
        self.add_row(path);
        if !self.is_favorite_file(path) {
            self.favorite_files.push(path.to_path_buf());
        }
        PinPlace::AsList
    }

    /// Arke renamed items: the favorites that are one of them, or inside one, go on to the new
    /// path, in their place and with the names and icons they were given. Where the new path is a
    /// favorite already (of an item long gone), one stays. A picture chosen as an icon is
    /// followed too.
    pub(crate) fn follow_renames(&mut self, renames: &crate::workspace::Renames) {
        use crate::place_names::key;
        for picture in self.favorite_icons.values_mut() {
            if let Some(new) = renames.rebased(picture) {
                *picture = new;
            }
        }
        let (mut names, mut icons) = (Vec::new(), Vec::new());
        let mut moved = false;
        let members = self.favorite_groups.iter_mut().flat_map(|g| &mut g.items);
        for path in members {
            if let Some(new) = renames.rebased(path) {
                *path = new;
            }
        }
        let tiles = self.favorites.iter_mut().flatten();
        for path in tiles.chain(&mut self.pinned) {
            let Some(new) = renames.rebased(path) else {
                continue;
            };
            if let Some(name) = self.favorite_names.remove(&key(path)) {
                names.push((key(&new), name));
            }
            if let Some(icon) = self.favorite_icons.remove(&key(path)) {
                icons.push((key(&new), icon));
            }
            *path = new;
            moved = true;
        }
        if !moved {
            return;
        }
        for path in &mut self.favorite_files {
            if let Some(new) = renames.rebased(path) {
                *path = new;
            }
        }
        // Put back once all are read: one may take the name another gave up.
        self.favorite_names.extend(names);
        self.favorite_icons.extend(icons);
        let mut seen = std::collections::HashSet::new();
        if let Some(tiles) = &mut self.favorites {
            tiles.retain(|path| seen.insert(key(path)));
        }
        self.pinned.retain(|path| seen.insert(key(path)));
        self.tidy_favorite_groups();
    }
}

pub(crate) struct SettingsStore {
    pub(crate) settings: Settings,
    /// The recent folders, the last session's windows and the windows' places, kept in their own
    /// file (`session_state.rs`): read with the settings, but never written with them, and
    /// changing them notifies no one.
    pub(crate) state: SessionKeeper,
    /// The settings file has been read; defaults are used until then.
    pub(crate) loaded: bool,
    /// Last folder before the previous exit (first recent entry at load time), for "Open at last location".
    pub(crate) last_session_folder: Option<PathBuf>,
    /// There was no settings file at startup: Arke runs for the first time with this profile.
    pub(crate) first_run: bool,
    path: Option<PathBuf>,
    /// Asks for another try at once at reading the file, while it can't be read.
    again: Option<flume::Sender<()>>,
    /// The file couldn't be read for some time, so no change is saved: the windows say so until it
    /// is read or the note is closed (`workspace/welcome.rs`).
    pub(crate) unsaved_note: bool,
    save_task: Option<Task<()>>,
    /// Changes made so far; each write says which change it holds (see [`save_change`]).
    changes: u64,
    /// What the file holds so far (see [`save_change`]).
    written: Arc<parking_lot::Mutex<Written>>,
    _quit: Option<Subscription>,
    /// The system going to sleep saves the session ([`crate::session_state::save_soon`]).
    _sleep: Option<Subscription>,
}

/// What writing the settings has to know of the file.
#[derive(Default)]
struct Written {
    /// The newest change in it.
    change: u64,
    /// See [`json_store::Loaded::uncopied`].
    uncopied: bool,
}

/// What the settings-load thread hands over.
struct LoadedFiles {
    settings: Settings,
    /// There was no settings file: a first run.
    first_run: bool,
    /// See [`json_store::Loaded::uncopied`].
    uncopied: bool,
    state: crate::session_state::Loaded,
}

/// Reads the settings file and the session file at startup, off the UI thread, by the rules of
/// `json_store.rs`: an error is a file that can't be read now, to be tried again. The settings
/// don't wait for the session's for `long`. A settings file that still held the session state (an
/// older version's) is written again without it once the session file has it.
fn read_files_at_start(path: &Path, long: bool) -> std::io::Result<LoadedFiles> {
    let bytes = json_store::bytes(path)?;
    let session_path = crate::session_state::path_beside(path);
    let session = match json_store::bytes(&session_path) {
        Err(err) if !long => return Err(err),
        session => session,
    };
    let read = json_store::understood(path, bytes.as_deref(), |bytes| {
        parse_noting(bytes, path).map(|(settings, unread)| Parsed {
            value: settings,
            whole: unread.is_empty(),
        })
    });
    let state = crate::session_state::from_contents(&session_path, session, bytes.as_deref());
    if state.moved_out_of_settings
        && !read.uncopied
        && let Err(err) = save(path, &read.value)
    {
        // The settings file keeps it: the next start finds it there and moves it again.
        log::warn!("failed to write settings {}: {err}", path.display());
    }
    Ok(LoadedFiles {
        settings: read.value,
        first_run: read.first,
        uncopied: read.uncopied,
        state,
    })
}

pub(crate) struct GlobalSettings(pub(crate) Entity<SettingsStore>);

impl Global for GlobalSettings {}

impl SettingsStore {
    /// Creates the global settings and reads the file in the background. With `path` `None` it is memory only (tests).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = Self::unread(path.clone(), cx);
        // Tests compare whole menus: the one-time line in More options is left to its own test.
        #[cfg(test)]
        store.update(cx, |s, _| s.settings.pin_hint_seen = true);
        if let Some(path) = path {
            // No file (first run) still has to report "loaded" with defaults, otherwise nothing is
            // saved until the next launch.
            let reading = json_store::read_on_thread("settings-load", move |long| {
                read_files_at_start(&path, long)
            });
            let again = reading.again();
            store.update(cx, |store, _| store.again = Some(again));
            // Waits for the first window's devices (`startup_wait.rs`), no longer: if the file
            // arrives in time the first window opens with the saved size, tabs and language;
            // otherwise defaults are used and the file is applied when it arrives (e.g. %APPDATA%
            // on a slow network). The UI thread does not touch the file, it only waits for the
            // background result.
            reading.follow(&store, true, Self::reading_went, cx);
        }
        store
    }

    /// How reading the files goes: they were read, or can't be for now.
    fn reading_went(&mut self, step: Step<LoadedFiles>, cx: &mut Context<Self>) {
        match step {
            Step::Read(files) => self.merge_loaded(files, cx),
            Step::Unreadable => {
                self.unsaved_note = true;
                cx.notify();
            }
        }
    }

    /// Tries a file that couldn't be read again now.
    pub(crate) fn read_again(&self) {
        if let Some(again) = &self.again {
            // Full: it is asked for already.
            let _ = again.try_send(());
        }
    }

    /// The global settings on `path`, at the defaults until the file is read.
    fn unread(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let state = SessionKeeper::new(path.as_deref().map(crate::session_state::path_beside));
        if path.is_some() {
            // A panic about to end the process saves what changed of the session.
            let keeper = state.clone();
            crate::crashlog::on_panic(move || keeper.save_after_panic());
        }
        let store = cx.new(|cx| Self {
            settings: Settings::default(),
            state,
            loaded: false,
            last_session_folder: None,
            first_run: false,
            _quit: path
                .is_some()
                .then(|| cx.on_app_quit(Self::save_before_quit)),
            _sleep: path
                .is_some()
                .then(|| cx.on_system_sleep(crate::session_state::save_soon)),
            path,
            again: None,
            unsaved_note: false,
            save_task: None,
            changes: 0,
            written: Arc::default(),
        });
        cx.set_global(GlobalSettings(store.clone()));
        store
    }

    /// Settings on `path` whose file is read only when the test calls [`Self::finish_reading`]
    /// (a slow disk).
    #[cfg(test)]
    pub(crate) fn reading_slowly(path: PathBuf, cx: &mut App) -> Entity<Self> {
        Self::unread(Some(path), cx)
    }

    /// The file read at last for [`Self::reading_slowly`].
    #[cfg(test)]
    pub(crate) fn finish_reading(&mut self, path: &Path, cx: &mut Context<Self>) {
        let mut files = read_files_at_start(path, true).unwrap();
        files.first_run = self.first_run;
        self.merge_loaded(files, cx);
    }

    /// Global settings. Creates a memory-only copy when not initialized (unit tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalSettings>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// Global settings if they were set up, for callers that can't create them.
    pub(crate) fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalSettings>().map(|g| g.0.clone())
    }

    /// Applies the loaded files, keeping folders visited in the few milliseconds since startup
    /// (saved with the session, at its next save), and writes the settings if this start changed
    /// them.
    fn merge_loaded(&mut self, files: LoadedFiles, cx: &mut Context<Self>) {
        let LoadedFiles {
            settings: mut loaded,
            first_run,
            uncopied,
            state,
        } = files;
        self.loaded = true;
        self.first_run = first_run;
        self.again = None;
        self.unsaved_note = false;
        self.written.lock().uncopied = uncopied;
        self.last_session_folder = state.state.recent.first().cloned();
        self.state.set_loaded(state, loaded.remember_folders);
        self.state
            .change_if(|st| st.tidy_shares(&loaded.net_places_removed));
        let file = loaded.clone();
        // What this start found out about RedirectionGuard, written like any change.
        loaded.redirection_guard_by_policy =
            crate::platform::sys::remembered_redirection_policy(loaded.redirection_guard_by_policy);
        let merged = loaded != file;
        self.settings = loaded;
        cx.notify();
        if merged {
            self.schedule_save(cx);
        }
    }

    /// Whether the file was read; until then the settings are the defaults.
    pub(crate) const fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Pretends the settings file was read (tests use memory-only settings).
    #[cfg(test)]
    pub(crate) fn mark_loaded(&mut self, cx: &mut Context<Self>) {
        self.loaded = true;
        self.state.mark_loaded();
        cx.notify();
    }

    /// Changes settings: applies now, writes the file in the background shortly after. Until the
    /// file is read only memory changes: a write then would replace the user's settings with the
    /// defaults. The session state (recent folders, windows) changes through [`Self::state`]
    /// instead, which writes nothing and notifies no one.
    pub(crate) fn update(&mut self, f: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let before = self.settings.clone();
        f(&mut self.settings);
        if self.settings == before {
            return;
        }
        cx.notify();
        if self.loaded {
            self.schedule_save(cx);
        } else {
            self.read_again();
        }
    }

    /// A network location was opened: its share goes first in the Network list, in the session
    /// state (written with the session, not now). What draws the list or follows it (the sidebar,
    /// Home, global search's auto mode) is notified when it changed, which is only when another
    /// share than the one used last is opened.
    pub(crate) fn remember_share(&mut self, path: &Path, cx: &mut Context<Self>) {
        let on = self.settings.remember_folders;
        let removed = &self.settings.net_places_removed;
        if self
            .state
            .change_if(|st| st.remember_share(path, on, removed))
        {
            cx.notify();
        }
    }

    /// Takes a share out of the Network list for good: out of the list (the session's) and into
    /// the removed ones (a setting, written as any).
    pub(crate) fn forget_share(&mut self, share: &Path, cx: &mut Context<Self>) {
        if self.state.change_if(|st| st.forget_share(share)) {
            cx.notify();
        }
        self.update(|st| st.forget_share(share), cx);
    }

    /// Writes the settings shortly, as one write with any change that follows.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.changes += 1;
        let written = Arc::clone(&self.written);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok((snapshot, change)) =
                this.read_with(cx, |store, _| (store.settings.clone(), store.changes))
            else {
                return;
            };
            let _ = std::thread::Builder::new()
                .name("settings-save".into())
                .spawn(move || save_change(&path, &snapshot, change, &written));
        });
        // A newer change replaces the pending write.
        self.save_task = Some(task);
    }

    /// Quitting (the notification area's Quit, the last window closing, Windows ending the
    /// session) within the write delay of a change, such as a window closed just before: write it
    /// now instead of losing it. Nothing before the file is read, which would write the defaults.
    /// The session is written too, when it changed since it was last.
    fn save_before_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let pending = self
            .path
            .clone()
            .filter(|_| self.loaded && self.save_task.take().is_some())
            .map(|path| (path, self.settings.clone(), self.changes));
        let written = Arc::clone(&self.written);
        let background = cx.background_executor().clone();
        let state = self.state.clone();
        async move {
            let session = background.spawn(async move { state.save_blocking() });
            if let Some((path, settings, change)) = pending {
                background
                    .spawn(async move { save_change(&path, &settings, change, &written) })
                    .await;
            }
            session.await;
        }
    }
}

/// Writes the settings as of change number `change`, unless a newer change is already written
/// (`written`): a write of an older one that finishes later is skipped, so the write at quit is
/// never overwritten by one that started before it. One that fails is written with the next change,
/// or at quit.
fn save_change(
    path: &Path,
    settings: &Settings,
    change: u64,
    written: &parking_lot::Mutex<Written>,
) {
    let mut written = written.lock();
    if change <= written.change {
        return;
    }
    let saved = json_store::copy_first(path, &mut written.uncopied);
    match saved.and_then(|()| save(path, settings)) {
        Ok(()) => written.change = change,
        Err(err) => log::warn!("failed to write settings {}: {err}", path.display()),
    }
}

/// `%APPDATA%\Arke\settings.json` (string handling only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::settings_file()
}

/// Turns "Open folders in Arke" off in the settings file (for `--restore-explorer`, which runs
/// without the UI). A missing file counts as off; an unreadable one is left untouched.
pub(crate) fn turn_off_takeover(path: &Path) -> bool {
    let bytes = match json_store::bytes(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return true,
        Err(_) => return false,
    };
    let Some((mut settings, unread)) = parse_noting(&bytes, path) else {
        return false;
    };
    if !settings.open_folders_in_arke {
        return true;
    }
    settings.open_folders_in_arke = false;
    // What can't be read of it isn't in what is written.
    if !unread.is_empty() && json_store::keep_aside(path).is_err() {
        return false;
    }
    // The write leaves out what an older version kept of the session in the file: it goes to
    // the session file first, as at a start.
    crate::session_state::read_at_start(&crate::session_state::path_beside(path), Some(&bytes));
    save(path, &settings).is_ok()
}

/// The "Win+E opens Arke too" switch, read straight from the settings
/// file before anything else starts (the folder handler deciding where Home goes). Off when the
/// file is missing or unreadable; nothing is written.
pub(crate) fn home_opens_arke() -> bool {
    file_switch("win_e_opens_arke")
}

/// `redirection_guard_by_policy`, read straight from the settings file like [`home_opens_arke`]:
/// startup decides with it before the settings are loaded, and only when RedirectionGuard is on.
pub(crate) fn redirection_guard_by_policy() -> bool {
    file_switch("redirection_guard_by_policy")
}

/// One on/off setting from the settings file, without loading the rest. Off when the file is
/// missing or unreadable.
fn file_switch(key: &str) -> bool {
    default_path()
        .and_then(|path| std::fs::read(path).ok())
        .is_some_and(|bytes| switch(&bytes, key))
}

fn switch(bytes: &[u8], key: &str) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| v.get(key).and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// The settings in the file at `path`; `None` when it is missing or can't be read. Not for the UI
/// thread.
pub(crate) fn load(path: &Path) -> Option<Settings> {
    let bytes = std::fs::read(path).ok()?;
    parse_settings(&bytes, path)
}

/// Parses the settings file ([`parse_noting`]).
fn parse_settings(bytes: &[u8], path: &Path) -> Option<Settings> {
    parse_noting(bytes, path).map(|(settings, _)| settings)
}

/// Parses the settings file: the settings, and the keys of the ones that can't be read. Strips a
/// leading BOM first: Notepad and PowerShell add one for UTF-8 and serde_json rejects it, which
/// would fall back to defaults and overwrite the user's settings on next save.
fn parse_noting(bytes: &[u8], path: &Path) -> Option<(Settings, Vec<String>)> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match decode_noting(bytes) {
        Ok(read) => Some(read),
        Err(err) => {
            // A broken file must not stop startup: keep it for the user and use defaults.
            log::warn!(
                "invalid settings file, using defaults {}: {err}",
                path.display()
            );
            None
        }
    }
}

/// Schema version of the settings file, written in it as `version`. A file without one is version
/// 0: written by 0.11.0 or earlier, or by any version that doesn't know the key and so drops it.
/// Raising it means adding the step to [`MIGRATIONS`].
const SETTINGS_VERSION: u32 = 4;

/// The migrations, in order: `MIGRATIONS[n]` brings a version-n file to version n + 1. Each gets
/// the file's bytes (without a BOM) for keys that are no longer fields.
const MIGRATIONS: [fn(&mut Settings, &[u8]); SETTINGS_VERSION as usize] = [
    Settings::migrate_to_1,
    Settings::migrate_to_2,
    Settings::migrate_to_3,
    Settings::migrate_to_4,
];

/// Reads a settings file's contents (without a BOM): the fields, leniently, then the migrations
/// from the file's version up to this one. Shared by the settings file and imported backups.
fn decode(bytes: &[u8]) -> serde_json::Result<Settings> {
    decode_noting(bytes).map(|(settings, _)| settings)
}

/// [`decode`], and the keys of the settings that can't be read.
fn decode_noting(bytes: &[u8]) -> serde_json::Result<(Settings, Vec<String>)> {
    let (mut settings, unread) = read::from_slice(bytes)?;
    // Not a migration: every version writes Acrylic this way, for 0.10's sake.
    settings.read_backdrop(bytes);
    settings.keep_folders_opening(bytes);
    let from = usize::try_from(settings.version).unwrap_or(usize::MAX);
    for migrate in MIGRATIONS.iter().skip(from) {
        migrate(&mut settings, bytes);
    }
    settings.check_favorite_groups();
    // A file from a later version (a higher number) loads as this version understands it and
    // keeps its number when saved here, so that version doesn't run its migrations again on
    // settings it already migrated (its own are kept in `other`). The fields this version knows
    // are written as it understands them: a later version's migration must not change what an
    // existing key means, only move it to a new key.
    settings.version = settings.version.max(SETTINGS_VERSION);
    Ok((settings, unread))
}

fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    let value = to_file(settings).map_err(std::io::Error::other)?;
    json_store::write(path, &value)
}

/// The settings as a file holds them, with the list entries this version can't read back in their
/// places ([`Settings::kept`]) and in a form 0.10 can read.
fn to_file(settings: &Settings) -> serde_json::Result<serde_json::Value> {
    let mut value = serde_json::to_value(settings)?;
    if let Some(object) = value.as_object_mut() {
        for (key, kept) in &settings.kept {
            // Some lists aren't written while they are empty.
            let list = object
                .entry(key.as_str())
                .or_insert_with(|| serde_json::Value::Array(Vec::new()));
            // Not a list any more: the setting is back at its default, without entries.
            if let serde_json::Value::Array(list) = list {
                for (at, entry) in kept {
                    list.insert((*at).min(list.len()), entry.clone());
                }
            }
        }
    }
    downgrade_material(&mut value);
    Ok(value)
}

/// "Open folders from other apps in a tab" before 0.7 (see [`Settings::migrate_single_window`]).
const OLD_TAB_SWITCH: &str = "open_external_in_tab";
/// This PC collapsed, before 0.8 (see [`Settings::migrate_this_pc_collapsed`]).
const OLD_THIS_PC_COLLAPSED: &str = "this_pc_collapsed";

/// Keys a map of custom names saved by settings version 1 or earlier again, in the form
/// [`crate::place_names::key`] saves (see [`Settings::migrate_to_2`]).
fn rekey_paths<V>(names: &mut std::collections::BTreeMap<String, V>) {
    // New keys whose entry came from an old key without `\\?\`.
    let mut plain = std::collections::HashSet::new();
    for (old, value) in std::mem::take(names) {
        // An old drive root `z:` stays `z:`, which is also the saved form.
        let new = crate::place_names::key(Path::new(&old));
        let is_plain = !old.starts_with(r"\\?\");
        if names.contains_key(&new) && (!is_plain || plain.contains(&new)) {
            continue;
        }
        if is_plain {
            plain.insert(new.clone());
        }
        names.insert(new, value);
    }
}

/// `D:\` for a drive written bare (`D:`, any letter case), which older versions took as the
/// drive's root. Windows only: elsewhere `D:` is a name like any other.
fn bare_drive_root(text: &str) -> Option<PathBuf> {
    let bytes = text.as_bytes();
    (cfg!(windows) && bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        .then(|| PathBuf::from(format!(r"{text}\")))
}

impl Settings {
    /// Version 0 to 1: the conversions every file got when files had no version (0.11.0 and
    /// earlier), unchanged, so such a file loads as before.
    fn migrate_to_1(&mut self, bytes: &[u8]) {
        // The one window's tabs of before 0.7 become the last session, and the WSL paths older
        // versions remembered as network shares are left out, where the session is read now
        // (`session_state.rs`).
        self.migrate_single_window(bytes);
        self.migrate_this_pc_collapsed(bytes);
        self.migrate_pin_owners(bytes);
        // The TeraCopy and QuickLook switches of 0.9, which ran only on Windows.
        #[cfg(windows)]
        crate::legacy_tools::migrate(self, bytes);
    }

    /// Version 1 to 2: paths compare by one rule, [`arke_core::path::key`], where each feature
    /// had its own. The custom names are keyed again in the form they are now saved under
    /// ([`crate::place_names::key`]): the old key kept a `\\?\` prefix, and a hand-edited file
    /// may hold `/` or capitals. A drive root stays `z:`, the form older versions read, so a
    /// downgrade still finds the name. Two old keys of one place keep the entry of the one
    /// without `\\?\` (what a lookup found before), else the first.
    ///
    /// Lists of folders keep their paths as written, except a drive written bare (`D:`): the old
    /// rules took it as the drive's root, the new one as the current folder on the drive, so it
    /// becomes `D:\`.
    fn migrate_to_2(&mut self, _bytes: &[u8]) {
        rekey_paths(&mut self.place_names);
        rekey_paths(&mut self.favorite_names);
        let lists = [
            &mut self.pinned,
            &mut self.search_skipped_drives,
            &mut self.search_excluded,
        ]
        .into_iter()
        .chain(self.favorites.as_mut())
        .chain(self.quick_access_seen.as_mut());
        for path in lists.flatten() {
            if let Some(root) = path.to_str().and_then(bare_drive_root) {
                *path = root;
            }
        }
    }

    /// Version 2 to 3: the order of Arke's own entries (`menu_order`) becomes the layout of the
    /// whole menu (`menu_layout`, #1431), which draws the menus as before: the same order, and
    /// the lines where Settings' preview of a folder's menu had them. `menu_order` stays as it
    /// was, for the versions that read it. "Compress" turned off took "Extract here" with it, which
    /// is an entry of its own now, and stays off.
    fn migrate_to_3(&mut self, _bytes: &[u8]) {
        if self.menu_layout.is_empty() {
            self.menu_layout = crate::menu_layout::from_old_order(&self.menu_order);
        }
        let off = |key: &str| self.menu_hidden.iter().any(|k| k == key);
        if off("archive") && !off("extract") {
            self.menu_hidden.push("extract".to_owned());
        }
    }

    /// Version 3 to 4: thumbnails on network locations are on by default (#1606), and a file
    /// written while they were off, by choice or not, has them switched on once. After this the
    /// file is of version 4, so turning them off stays; an older version reads the same switch and
    /// keeps the number, so it doesn't switch them on again when the file comes back to this one.
    fn migrate_to_4(&mut self, _bytes: &[u8]) {
        self.network_thumbnails = true;
    }

    /// "Open folders from other apps in a tab" (`open_external_in_tab`, before 0.7) became single
    /// window mode: a file that has only the old switch keeps its choice. The old key is read here
    /// rather than as an alias, which would fail the whole file (and so fall back to the defaults)
    /// when both keys are in it.
    fn migrate_single_window(&mut self, bytes: &[u8]) {
        const OLD: &str = OLD_TAB_SWITCH;
        if !bytes.windows(OLD.len()).any(|w| w == OLD.as_bytes()) {
            return;
        }
        let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(bytes) else {
            return;
        };
        if !map.contains_key("single_window")
            && let Some(old) = map.get(OLD).and_then(serde_json::Value::as_bool)
        {
            self.single_window = old;
        }
    }

    /// `backdrop: "acrylic"` wins over `material` (written as `mica` for 0.10's sake). Read for
    /// every version's file, not as a migration: it is how Acrylic is stored.
    fn read_backdrop(&mut self, bytes: &[u8]) {
        let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(bytes)
        else {
            return;
        };
        if map.get(BACKDROP_KEY).and_then(serde_json::Value::as_str) == Some(BACKDROP_ACRYLIC) {
            self.material = Material::Acrylic;
        }
    }

    /// Before 0.14.2 folders opened in Arke with "Keep running" off too, when a file had the two
    /// that way; since then they need it. Such a file has it on, so they still open after the
    /// update (#2542). Told by the file rather than by its version, which 0.14.2 didn't raise: in
    /// one of its own the two are as the user left them.
    fn keep_folders_opening(&mut self, bytes: &[u8]) {
        if self.open_folders_in_arke
            && !self.keep_running
            && crate::session_state::in_old_settings(bytes)
        {
            self.keep_running = true;
        }
    }

    /// Before 0.8 only This PC could collapse (`this_pc_collapsed`): a file that has only the old
    /// switch keeps This PC collapsed. Read here like [`Self::migrate_single_window`]; the key is
    /// dropped on the next save.
    fn migrate_this_pc_collapsed(&mut self, bytes: &[u8]) {
        const OLD: &str = OLD_THIS_PC_COLLAPSED;
        if !bytes.windows(OLD.len()).any(|w| w == OLD.as_bytes()) {
            return;
        }
        let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(bytes) else {
            return;
        };
        if !map.contains_key("collapsed_sections")
            && map.get(OLD).and_then(serde_json::Value::as_bool) == Some(true)
            && !self.is_collapsed(SidebarSection::ThisPc)
        {
            self.collapsed_sections.push(SidebarSection::ThisPc);
        }
    }

    /// Before 0.8.0-rc.2 a pinned command in a cascading menu made in the registry was learned to
    /// have no source of its own (`-`, left to the whole Windows menu) and waited for it on every
    /// menu (#278). A file written before then (no `menu_pin_seen` yet) learns those again: an
    /// empty owner is learned anew at the next menu.
    fn migrate_pin_owners(&mut self, bytes: &[u8]) {
        const SINCE: &str = "menu_pin_seen";
        if bytes.windows(SINCE.len()).any(|w| w == SINCE.as_bytes()) {
            return;
        }
        for owner in self.menu_pin_owners.values_mut() {
            if owner == "-" {
                owner.clear();
            }
        }
    }

    /// Whether a sidebar section is collapsed to its heading.
    pub(crate) fn is_collapsed(&self, section: SidebarSection) -> bool {
        self.collapsed_sections.contains(&section)
    }

    /// Collapses a sidebar section, or expands it again.
    pub(crate) fn toggle_collapsed(&mut self, section: SidebarSection) {
        if let Some(ix) = self.collapsed_sections.iter().position(|s| *s == section) {
            self.collapsed_sections.remove(ix);
        } else {
            self.collapsed_sections.push(section);
        }
    }

    /// Whether a sidebar section is hidden (#323). The Recycle Bin is shown while it is pinned
    /// (`recycle_pinned`, which Settings and its page's pin button set too).
    pub(crate) fn is_hidden(&self, section: SidebarSection) -> bool {
        if section == SidebarSection::RecycleBin {
            return !self.recycle_pinned;
        }
        if section == SidebarSection::Home {
            return !self.home_on();
        }
        self.hidden_sections.contains(&section)
    }

    /// Whether folders other programs open go to Arke now: the choice, while Arke stays in the
    /// background to answer them (#2233). With "Keep running" off the choice is kept as the user
    /// made it, and the registration, the watcher and the hook stand down until it is back on.
    /// Every part that acts on the choice asks here, none reads the two switches on its own.
    pub(crate) fn folders_open_in_arke(&self) -> bool {
        self.open_folders_in_arke && self.keep_running
    }

    /// Turns [`Self::folders_open_in_arke`] on or off, as every switch for it does. On keeps Arke
    /// in the background as well, which it needs (#2542); off leaves that as it is.
    pub(crate) const fn open_folders(&mut self, on: bool) {
        self.open_folders_in_arke = on;
        self.keep_running |= on;
    }

    /// Whether Win+E and the File Explorer icon go to Arke now: [`Self::folders_open_in_arke`] and
    /// the choice of this one.
    pub(crate) fn win_e_opens_arke_now(&self) -> bool {
        self.folders_open_in_arke() && self.win_e_opens_arke
    }

    /// The folder a new window opens on when `start` names one, `last` being the last visited.
    /// `None`: it names none, or there is none yet.
    pub(crate) fn start_path(
        &self,
        start: StartLocation,
        last: Option<&PathBuf>,
    ) -> Option<PathBuf> {
        match start {
            StartLocation::LastFolder => last.cloned(),
            StartLocation::Folder => self.start_folder.clone(),
            StartLocation::Home | StartLocation::HomePage | StartLocation::LastSession => None,
        }
    }

    /// Whether there is a Home at all. Hidden in the sidebar, or with every part taken off it,
    /// nothing opens it any more: what would opens the user folder instead.
    pub(crate) fn home_on(&self) -> bool {
        !self.hidden_sections.contains(&SidebarSection::Home)
            && HomePart::ALL.iter().any(|&part| self.home_shows(part))
    }

    /// Whether the user took `part` off Home themselves: its own choice, not the sidebar's.
    pub(crate) fn home_own_hidden(&self, part: HomePart) -> bool {
        match part {
            HomePart::Recent => !self.home_recent_files,
            HomePart::Favorites | HomePart::Drives | HomePart::Network => {
                self.home_hidden.iter().any(|k| k == part.key())
            }
        }
    }

    /// Takes `part` off Home, or puts it back; the sidebar's own hiding is left as it is.
    pub(crate) fn set_home_own_hidden(&mut self, part: HomePart, hidden: bool) {
        match part {
            HomePart::Recent => self.home_recent_files = !hidden,
            HomePart::Favorites | HomePart::Drives | HomePart::Network => {
                self.home_hidden.retain(|k| k != part.key());
                if hidden {
                    self.home_hidden.push(part.key().to_owned());
                }
            }
        }
    }

    /// Whether Home shows `part`: not taken off it, and for the favorites and the network, not
    /// hidden in the sidebar either (#539, #584, #1551).
    pub(crate) fn home_shows(&self, part: HomePart) -> bool {
        let sidebar = match part {
            HomePart::Favorites => Some(SidebarSection::Favorites),
            HomePart::Network => Some(SidebarSection::Network),
            HomePart::Drives | HomePart::Recent => None,
        };
        !self.home_own_hidden(part) && !sidebar.is_some_and(|s| self.is_hidden(s))
    }

    /// Shows or hides `part` on Home, as its switch in Settings does: showing one the sidebar
    /// hides shows it there again, or the switch would be on with nothing on Home.
    pub(crate) fn set_home_shows(&mut self, part: HomePart, shown: bool) {
        self.set_home_own_hidden(part, !shown);
        if shown {
            match part {
                HomePart::Favorites => self.set_hidden(SidebarSection::Favorites, false),
                HomePart::Network => self.set_hidden(SidebarSection::Network, false),
                HomePart::Drives | HomePart::Recent => {}
            }
        }
    }

    /// Whether `part` of Home is folded to its heading.
    pub(crate) fn home_folded(&self, part: HomePart) -> bool {
        self.home_folded.iter().any(|k| k == part.key())
    }

    /// Folds `part` of Home to its heading, or opens it again.
    pub(crate) fn set_home_folded(&mut self, part: HomePart, folded: bool) {
        self.home_folded.retain(|k| k != part.key());
        if folded {
            self.home_folded.push(part.key().to_owned());
        }
    }

    /// Whether the place at `path` (a drive, a folder of This PC) was taken off the sidebar.
    pub(crate) fn is_place_hidden(&self, path: &Path) -> bool {
        self.hidden_places
            .iter()
            .any(|p| arke_core::path::same(p, path))
    }

    /// Takes the place at `path` off the sidebar, or puts it back.
    pub(crate) fn set_place_hidden(&mut self, path: &Path, hidden: bool) {
        self.hidden_places
            .retain(|p| !arke_core::path::same(p, path));
        if hidden {
            self.hidden_places.push(path.to_path_buf());
        }
    }

    /// Hides a sidebar section, or shows it again.
    pub(crate) fn set_hidden(&mut self, section: SidebarSection, hidden: bool) {
        if section == SidebarSection::RecycleBin {
            self.recycle_pinned = !hidden;
            return;
        }
        let at = self.hidden_sections.iter().position(|s| *s == section);
        match (hidden, at) {
            (true, None) => self.hidden_sections.push(section),
            (false, Some(ix)) => {
                self.hidden_sections.remove(ix);
            }
            _ => {}
        }
        // Home turned on with no part left on it: all of them come back, or it would stay off.
        if section == SidebarSection::Home && !hidden && !self.home_on() {
            for part in HomePart::ALL {
                self.set_home_own_hidden(part, false);
            }
        }
    }

    /// Whether auto mode adds `path` to global search: it is a network drive in `drives` or a recent
    /// share (`shares`, the session's network list), and not on a WebDAV server (`unc` says where
    /// a mapped drive points). Walking one of those whole gets the connection throttled and
    /// dropped (#1592); the user can still add it by hand. The one place that decides what auto
    /// mode covers.
    pub(crate) fn auto_covers(
        &self,
        path: &Path,
        drives: &[PathBuf],
        shares: &[PathBuf],
        unc: impl Fn(&Path) -> Option<PathBuf>,
    ) -> bool {
        self.search_network_auto
            && (drives.iter().chain(shares).any(|p| p == path))
            && !arke_core::net::is_webdav_location(path, unc)
    }

    /// Network locations global search actually indexes: user-added ones plus, when auto is on, network
    /// drives `drives` and recent shares `shares` (see [`Self::auto_covers`]), minus exclusions.
    pub(crate) fn searched_network(
        &self,
        drives: &[PathBuf],
        shares: &[PathBuf],
        unc: impl Fn(&Path) -> Option<PathBuf>,
    ) -> Vec<PathBuf> {
        let mut out = self.search_network.clone();
        for p in drives.iter().chain(shares) {
            if !out.contains(p) && self.auto_covers(p, drives, shares, &unc) {
                out.push(p.clone());
            }
        }
        out.retain(|p| !self.search_network_excluded.contains(p));
        out
    }

    pub(crate) fn update_channel(&self) -> crate::build_info::Channel {
        self.update_channel_choice
            .or_else(crate::build_info::built_channel)
            .unwrap_or_default()
    }
}

// --- Export and import ---

/// Why exporting or importing a settings backup failed. Display is the reason shown in the
/// Backup card.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BackupError {
    /// Settings could not be serialized.
    #[error("{0}")]
    Serialize(#[source] serde_json::Error),
    /// The file to import does not exist.
    #[error("{}", rust_i18n::t!("backup.missing"))]
    Missing {
        /// The file that was asked for.
        path: PathBuf,
    },
    /// The file to import could not be read.
    #[error("{source}")]
    Read {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The export could not be written.
    #[error("{source}")]
    Write {
        /// The file being written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not JSON.
    #[error("{}", rust_i18n::t!("backup.not_json"))]
    NotJson(#[source] serde_json::Error),
    /// The file is JSON but not Arke settings.
    #[error("{}", rust_i18n::t!("backup.not_arke"))]
    NotArke,
    /// The file looks like Arke settings but a field does not fit.
    #[error("{}", rust_i18n::t!("backup.broken", error = .0))]
    Broken(#[source] serde_json::Error),
}

/// What imported settings would have Arke run that the user's own don't: only taken over once they
/// were shown it and said so ([`Settings::offered_by`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Programs {
    pub(crate) commands: Vec<crate::custom_commands::CustomCommand>,
    pub(crate) external_copy: Option<String>,
    /// The external preview program, and what it is sent as the selection moves.
    pub(crate) external_preview: Option<(String, String)>,
    /// Programs for "Open with".
    pub(crate) open_with: Vec<PathBuf>,
}

/// Marker in exported files so import only accepts Arke settings, not arbitrary JSON.
const EXPORT_MARK: &str = "arke_settings_export";

impl Settings {
    /// Strips per-machine state for export. The tabs, window places and recent folders aren't
    /// settings at all (`session_state.rs`), so neither exported nor imported.
    fn for_export(&self) -> Self {
        let mut out = self.clone();
        out.redirection_guard_by_policy = false;
        out.taskbar_pins_id = None;
        out
    }

    /// Applies imported settings while keeping this machine's own. What would run a program stays
    /// as it is too: the file's are only taken over when the user says so, having seen them
    /// ([`Self::offered_by`], `settings_panel/backup.rs`).
    pub(crate) fn imported(&self, mut from: Self) -> Self {
        let offered = self.offered_by(&from);
        from.commands.clone_from(&self.commands);
        from.open_with_extra.clone_from(&self.open_with_extra);
        if offered.external_copy.is_some() {
            from.external_copy.clone_from(&self.external_copy);
        }
        if offered.external_preview.is_some() {
            from.external_preview.clone_from(&self.external_preview);
            from.external_preview_switch
                .clone_from(&self.external_preview_switch);
        }
        from.redirection_guard_by_policy = self.redirection_guard_by_policy;
        from.taskbar_pins_id.clone_from(&self.taskbar_pins_id);
        from.tags = self.with_tags_of(std::mem::take(&mut from.tags));
        // The entries that can't be read belong to the lists that stay.
        for key in ["commands", "open_with_extra", "tags"] {
            from.kept.remove(key);
            if let Some(own) = self.kept.get(key) {
                from.kept.insert(key.to_owned(), own.clone());
            }
        }
        from
    }

    /// What of `from`, imported settings, runs a program and isn't here.
    pub(crate) fn offered_by(&self, from: &Self) -> Programs {
        let preview = |s: &Self| {
            (
                s.external_preview.clone(),
                s.external_preview_switch.clone(),
            )
        };
        // Without a program nothing is run: turned off as any setting is.
        let some = |line: &str| !line.trim().is_empty();
        Programs {
            commands: (from.commands.iter())
                .filter(|theirs| !self.commands.iter().any(|own| own.same_as(theirs)))
                .cloned()
                .collect(),
            external_copy: Some(from.external_copy.clone())
                .filter(|theirs| some(theirs) && *theirs != self.external_copy),
            external_preview: Some(preview(from))
                .filter(|theirs| some(&theirs.0) && *theirs != preview(self)),
            open_with: (from.open_with_extra.iter())
                .filter(|theirs| !self.open_with_extra.contains(theirs))
                .cloned()
                .collect(),
        }
    }

    /// Takes over what an imported file offered, once the user said so.
    pub(crate) fn take_programs(&mut self, offered: Programs) {
        for mut command in offered.commands {
            // Its own id keeps its shortcut and place in the menus from the file.
            if self.commands.iter().any(|c| c.id == command.id) {
                command.id = crate::custom_commands::new_id(&self.commands);
            }
            self.commands.push(command);
        }
        if let Some(line) = offered.external_copy {
            self.external_copy = line;
        }
        if let Some((line, switch)) = offered.external_preview {
            self.external_preview = line;
            self.external_preview_switch = switch;
        }
        for program in offered.open_with {
            if !self.open_with_extra.contains(&program) {
                self.open_with_extra.push(program);
            }
        }
    }

    /// Undoes an import: the settings as they were `before` it, what runs programs too.
    pub(crate) fn before_import(&self, before: Self) -> Self {
        let own = before.clone();
        Self {
            commands: own.commands,
            external_copy: own.external_copy,
            external_preview: own.external_preview,
            external_preview_switch: own.external_preview_switch,
            open_with_extra: own.open_with_extra,
            kept: own.kept,
            ..self.imported(before)
        }
    }

    /// This PC's tags with the `imported` ones: what is tagged here refers to them by number, and
    /// the numbers of another PC are its own. One there is here too takes the imported color, the
    /// others are added.
    fn with_tags_of(&self, imported: Vec<arke_core::tags::Tag>) -> Vec<arke_core::tags::Tag> {
        use arke_core::tags::{Tag, TagId, same_name};
        let mut tags = self.tags.clone();
        for new in imported {
            if let Some(own) = tags.iter_mut().find(|own| same_name(&own.name, &new.name)) {
                own.color = new.color;
                continue;
            }
            let id = tags.iter().map(|tag| tag.id.0).max().map_or(1, |id| id + 1);
            tags.push(Tag {
                id: TagId(id),
                ..new
            });
        }
        tags
    }
}

/// Serializes settings for export (pure).
pub(crate) fn export_json(settings: &Settings) -> Result<Vec<u8>, BackupError> {
    let mut value = to_file(&settings.for_export()).map_err(BackupError::Serialize)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(EXPORT_MARK.into(), serde_json::Value::from(1));
    }
    serde_json::to_vec_pretty(&value).map_err(BackupError::Serialize)
}

/// Parses an exported file (pure). Also accepts Arke's own `settings.json` (marker present, or settings-only fields).
pub(crate) fn parse_export(bytes: &[u8]) -> Result<Settings, BackupError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(BackupError::NotJson)?;
    let arke = value.get(EXPORT_MARK).is_some()
        || (value.get("tab_layout").is_some() && value.get("density").is_some());
    if !value.is_object() || !arke {
        return Err(BackupError::NotArke);
    }
    decode(bytes).map_err(BackupError::Broken)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.10's enum: three variants, same rename rule. It must read what this version saves.
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Material010 {
        Mica,
        MicaAlt,
        Solid,
    }

    /// The part of 0.10's settings that a file it can't read would fail on. Like 0.10's, it
    /// ignores keys it doesn't know, such as `version` and the keys kept unread.
    #[derive(Deserialize)]
    struct Look010 {
        material: Material010,
    }

    /// The language setting is written as it was when the languages were enum variants, for
    /// every language of the list, and each name reads back as the same language; a name the
    /// version doesn't know is an error, which the lenient read turns into the default.
    #[test]
    fn the_language_setting_keeps_its_names() {
        let json = |language: Language| serde_json::to_value(language).unwrap();
        assert_eq!(json(Language::System), "system");
        for (code, name) in [
            ("zh-TW", "zh_tw"),
            ("zh-CN", "zh_cn"),
            ("en", "en"),
            ("ja", "ja"),
            ("de", "de"),
            ("es", "es"),
            ("pt-BR", "pt_br"),
            ("ru", "ru"),
            ("fr", "fr"),
            ("ko", "ko"),
            ("th", "th"),
        ] {
            let language = Language::of(code).unwrap();
            assert_eq!(json(language), name, "{code}");
            assert_eq!(
                serde_json::from_value::<Language>(json(language)).unwrap(),
                language
            );
        }
        for lang in arke_lang::LANGS {
            let language = Language::Is(lang);
            let back = serde_json::from_value::<Language>(json(language)).unwrap();
            assert_eq!(back, language, "{}", lang.code);
        }
        assert!(serde_json::from_value::<Language>(serde_json::json!("klingon")).is_err());
    }

    /// Global search network locations: user-added plus, when auto is on, network drives and recent shares,
    /// minus exclusions, without duplicates.
    #[test]
    fn searched_network_merges_auto_and_exclusions() {
        let p = PathBuf::from;
        let mut s = Settings {
            search_network: vec![p(r"\\nas\manual")],
            search_network_excluded: vec![p(r"\\nas\recent")],
            ..Settings::default()
        };
        let shares = [p(r"\\nas\recent"), p(r"\\nas\manual")];
        assert_eq!(
            s.searched_network(&[p(r"X:\"), p(r"Y:\")], &shares, |_| None),
            [p(r"\\nas\manual"), p(r"X:\"), p(r"Y:\")]
        );
        s.search_network_auto = false;
        assert_eq!(
            s.searched_network(&[p(r"X:\")], &shares, |_| None),
            [p(r"\\nas\manual")]
        );
    }

    /// Auto mode leaves WebDAV locations out (mapped drives and recent shares alike), while one the
    /// user added by hand is indexed as before (#1592).
    #[test]
    fn auto_mode_skips_webdav_locations() {
        let p = PathBuf::from;
        let dav_drive = p(r"W:\");
        let unc = |path: &Path| {
            (path == Path::new(r"W:\")).then(|| p(r"\\corp.sharepoint.com@SSL\DavWWWRoot\docs"))
        };
        let s = Settings {
            search_network: vec![p(r"\\h@SSL\DavWWWRoot\mine")],
            ..Settings::default()
        };
        let shares = [p(r"\\nas\recent"), p(r"\\h@SSL\DavWWWRoot\recent")];
        let drives = [p(r"X:\"), dav_drive.clone()];
        assert_eq!(
            s.searched_network(&drives, &shares, unc),
            [p(r"\\h@SSL\DavWWWRoot\mine"), p(r"X:\"), p(r"\\nas\recent")]
        );
        assert!(!s.auto_covers(&dav_drive, &drives, &shares, unc));
        assert!(s.auto_covers(Path::new(r"X:\"), &drives, &shares, unc));
        assert!(!s.auto_covers(
            Path::new(r"\\h@SSL\DavWWWRoot\recent"),
            &drives,
            &shares,
            unc
        ));
    }

    /// A UTF-8 BOM from Notepad or PowerShell still loads instead of falling back to defaults,
    /// which would overwrite the settings on the next save.
    #[test]
    fn settings_with_a_byte_order_mark_still_load() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(br#"{"global_search": true, "show_hidden": true}"#);
        let s = parse_settings(&bytes, Path::new("settings.json")).unwrap();
        assert!(s.global_search && s.show_hidden);
    }

    /// #499: "first", as 0.10 saved it, now means "before files" (File Explorer); "always_first" is
    /// the new choice, and each gives its own sort spec.
    #[test]
    fn folder_order_is_read_and_reaches_the_sort_spec() {
        let path = Path::new("settings.json");
        let load = |json: &[u8]| parse_settings(json, path).unwrap();
        let before = load(br#"{"folders": "first"}"#);
        assert_eq!(before.folders, FolderOrder::First);
        let spec = before.default_sort();
        assert!(!spec.mixed && !spec.always_first);
        assert!(
            !SortSpec {
                ascending: false,
                ..spec
            }
            .folders_lead()
        );
        let always = load(br#"{"folders": "always_first"}"#);
        assert_eq!(always.folders, FolderOrder::AlwaysFirst);
        let spec = always.default_sort();
        assert!(!spec.mixed && spec.always_first);
        assert!(
            SortSpec {
                ascending: false,
                ..spec
            }
            .folders_lead()
        );
        let mixed = load(br#"{"folders": "mixed"}"#);
        assert!(mixed.default_sort().mixed);
        assert_eq!(
            load(b"{}").folders,
            FolderOrder::First,
            "File Explorer's by default"
        );
    }

    /// Changed shortcuts are written to the file and read back; files from before have none.
    #[test]
    fn changed_shortcuts_survive_a_save() {
        let mut s = Settings::default();
        s.shortcuts
            .insert("go_up".to_owned(), vec!["ctrl-alt-u".to_owned()]);
        s.shortcuts.insert("refresh".to_owned(), Vec::new());
        s.recent_commands = vec!["refresh".to_owned()];
        let bytes = serde_json::to_vec(&s).unwrap();
        let back = parse_settings(&bytes, Path::new("settings.json")).unwrap();
        assert_eq!(back.shortcuts, s.shortcuts);
        assert_eq!(back.recent_commands, s.recent_commands);
        let old = parse_settings(br#"{"show_hidden": true}"#, Path::new("settings.json")).unwrap();
        assert!(old.shortcuts.is_empty() && old.recent_commands.is_empty());
    }

    /// #604: a command cleared in Settings is stored as an empty list of keys and stays cleared
    /// after a save.
    #[test]
    fn a_cleared_shortcut_is_stored_as_an_empty_list() {
        let mut s = Settings::default();
        crate::commands::clear(&mut s.shortcuts, "refresh");
        assert_eq!(s.shortcuts.get("refresh"), Some(&Vec::new()));
        let bytes = serde_json::to_vec(&s).unwrap();
        let back = parse_settings(&bytes, Path::new("settings.json")).unwrap();
        assert_eq!(back.shortcuts, s.shortcuts);
        let refresh = crate::commands::find("refresh").unwrap();
        assert!(crate::commands::keys_of(refresh, &back.shortcuts).is_empty());
        crate::commands::clear(&mut s.shortcuts, "no_such_command");
        assert_eq!(s.shortcuts.len(), 1);
    }

    /// #278: pinned commands learned to have no source of their own before 0.8.0-rc.2 (a file
    /// without `menu_pin_seen`) are learned again; once it is written by this version, they keep it.
    #[test]
    fn ownerless_pins_are_learned_again_once() {
        let path = Path::new("settings.json");
        let old = parse_settings(
            br#"{"menu_pin_owners": {"Tools / 01_one": "-", "Edit": "verb:Edit"}}"#,
            path,
        )
        .unwrap();
        assert_eq!(old.menu_pin_owners["Tools / 01_one"], "", "learned again");
        assert_eq!(old.menu_pin_owners["Edit"], "verb:Edit", "kept");
        let saved = serde_json::to_vec(&old).unwrap();
        let mut back = parse_settings(&saved, path).unwrap();
        back.menu_pin_owners
            .insert("Tools / 01_one".into(), "-".into());
        let again = parse_settings(&serde_json::to_vec(&back).unwrap(), path).unwrap();
        assert_eq!(again.menu_pin_owners["Tools / 01_one"], "-", "only once");
    }

    /// Each kind of history can be turned off on its own, and all are on until then (#977).
    #[test]
    fn each_kind_of_history_has_its_own_switch() {
        let old = parse_settings(b"{}", Path::new("settings.json")).unwrap();
        assert!(old.remember_folders && old.remember_commands && old.home_recent_files);
        assert!(old.search_history);
        let mut s = Settings::default();
        let mut state = crate::session_state::SessionState::default();
        state.remember(Path::new(r"C:\a"), s.remember_folders);
        assert_eq!(state.recent, [PathBuf::from(r"C:\a")]);
        s.remember_folders = false;
        state.remember(Path::new(r"C:\b"), s.remember_folders);
        state.remember_share(
            Path::new(r"\\nas\share\x"),
            s.remember_folders,
            &s.net_places_removed,
        );
        assert_eq!(
            state.recent,
            [PathBuf::from(r"C:\a")],
            "nothing new while off"
        );
        assert!(state.net_places.is_empty());
        let off = parse_settings(
            br#"{"remember_folders": false, "home_recent_files": false}"#,
            Path::new("settings.json"),
        )
        .unwrap();
        assert!(!off.remember_folders && !off.home_recent_files && off.remember_commands);
    }

    /// "Copy path" keeps its quotes unless the setting says otherwise (#408 #391).
    #[test]
    fn copy_path_styles_write_paths_as_named() {
        assert_eq!(CopyPathStyle::Quoted.format(r"C:\a b\c"), r#""C:\a b\c""#);
        assert_eq!(CopyPathStyle::Plain.format(r"C:\a b\c"), r"C:\a b\c");
        assert_eq!(CopyPathStyle::Slash.format(r"C:\a b\c"), "C:/a b/c");
        let old = parse_settings(b"{}", Path::new("settings.json")).unwrap();
        assert_eq!(old.copy_path_style, CopyPathStyle::Quoted);
        let slash = parse_settings(
            br#"{"copy_path_style": "slash"}"#,
            Path::new("settings.json"),
        )
        .unwrap();
        assert_eq!(slash.copy_path_style, CopyPathStyle::Slash);
    }

    /// Settings from before 0.5 get the new near-black dark theme; the gray one is a choice.
    #[test]
    fn dark_shade_defaults_to_black() {
        let old = parse_settings(br#"{"theme": "dark"}"#, Path::new("settings.json")).unwrap();
        assert_eq!(old.dark_shade, DarkShade::Black);
        for (written, shade) in [("gray", DarkShade::Gray), ("pure", DarkShade::Pure)] {
            let file = format!(r#"{{"dark_shade": "{written}"}}"#);
            let read = parse_settings(file.as_bytes(), Path::new("settings.json")).unwrap();
            assert_eq!(read.dark_shade, shade);
        }
    }

    /// The recent folders, the last session and the window places an older version kept in the
    /// settings are no settings any more (`session_state.rs` moves them): not kept as unknown
    /// keys, so a settings file written by this version never has them, and the other settings
    /// of such a file read as before.
    #[test]
    fn the_session_an_older_version_kept_is_no_part_of_the_settings() {
        let old = br#"{
            "show_hidden": true,
            "recent": ["C:\\a"],
            "net_places": ["\\\\nas\\docs"],
            "net_places_removed": ["\\\\nas\\old"],
            "session": {"tabs": [{"panes": ["C:\\a", "C:\\b"]}, {"panes": ["C:\\c"]}], "active": 1},
            "session_windows": [{"tabs": [{"panes": ["C:\\a"]}], "active": 0, "place": null}],
            "window": {"x": 10, "y": 20, "width": 900, "height": 700},
            "properties_window": {"x": 5, "y": 6, "width": 700},
            "future_switch": true
        }"#;
        let s = parse_settings(old, Path::new("settings.json")).unwrap();
        assert!(s.show_hidden);
        assert_eq!(
            s.net_places_removed,
            [PathBuf::from(r"\\nas\old")],
            "the shares removed stay a setting"
        );
        assert_eq!(
            s.other.keys().collect::<Vec<_>>(),
            ["future_switch"],
            "only the later version's key is kept"
        );
        let text = String::from_utf8(serde_json::to_vec(&s).unwrap()).unwrap();
        for key in crate::session_state::OLD_KEYS {
            assert!(!text.contains(&format!("\"{key}\"")), "{key} in {text}");
        }
    }

    /// A start with an older version's settings file: its session goes to the session file, and
    /// the settings file is written again without it, every setting kept.
    #[test]
    fn a_start_moves_the_session_out_of_an_older_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"show_hidden": true, "recent": ["C:\\a", "C:\\b"],
                "session_windows": [{"tabs": [{"panes": ["C:\\a"]}], "active": 0, "place": null}]}"#,
        )
        .unwrap();
        let files = read_files_at_start(&path, false).unwrap();
        let state = files.state;
        assert!(!files.first_run && files.settings.show_hidden);
        assert!(state.moved_out_of_settings);
        assert_eq!(
            state.state.recent,
            [PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b")]
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("\"recent\"") && !text.contains("session_windows"),
            "{text}"
        );
        assert!(load(&path).unwrap().show_hidden, "the settings stay");
        let session = std::fs::read_to_string(crate::session_state::path_beside(&path)).unwrap();
        assert!(session.contains(r"C:\\b"), "{session}");
        // The next start finds nothing more to move, and the same session.
        let again = read_files_at_start(&path, false).unwrap().state;
        assert!(!again.moved_out_of_settings);
        assert_eq!(again.state, state.state);
    }

    /// "Open folders from other apps in a tab" turned off before 0.7 keeps single window mode off.
    #[test]
    fn the_old_tab_switch_carries_over_to_single_window() {
        let off = parse_settings(
            br#"{"open_external_in_tab": false}"#,
            Path::new("settings.json"),
        )
        .unwrap();
        assert!(!off.single_window);
        let default = parse_settings(b"{}", Path::new("settings.json")).unwrap();
        assert!(default.single_window);
        // The old key isn't written back.
        let json = serde_json::to_string(&off).unwrap();
        assert!(!json.contains("open_external_in_tab"), "{json}");
    }

    /// Before 0.8 only This PC collapsed: a file with `this_pc_collapsed: true` keeps it collapsed,
    /// the old key isn't written back, and a section name from a later version is skipped rather
    /// than failing the file.
    #[test]
    fn collapsed_this_pc_carries_over_to_the_sections() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        let old = read(br#"{"this_pc_collapsed": true, "show_hidden": true}"#);
        assert_eq!(old.collapsed_sections, vec![SidebarSection::ThisPc]);
        assert!(old.show_hidden, "the rest of the file too");
        let json = serde_json::to_string(&old).unwrap();
        assert!(!json.contains("this_pc_collapsed"), "{json}");
        assert!(
            json.contains(r#""collapsed_sections":["this_pc"]"#),
            "{json}"
        );

        assert!(
            read(br#"{"this_pc_collapsed": false}"#)
                .collapsed_sections
                .is_empty()
        );
        // The new key wins once it is there.
        let both = read(br#"{"this_pc_collapsed": true, "collapsed_sections": ["network"]}"#);
        assert_eq!(both.collapsed_sections, vec![SidebarSection::Network]);
        // The tabs collapsed for a while during 0.8's development; that's dropped.
        assert!(
            read(br#"{"collapsed_sections": ["tabs"]}"#)
                .collapsed_sections
                .is_empty()
        );
        let later = read(br#"{"collapsed_sections": ["network", "someday", "network"]}"#);
        assert_eq!(later.collapsed_sections, vec![SidebarSection::Network]);

        let mut s = Settings::default();
        s.toggle_collapsed(SidebarSection::Favorites);
        assert!(s.is_collapsed(SidebarSection::Favorites));
        assert!(!s.is_collapsed(SidebarSection::ThisPc));
        s.toggle_collapsed(SidebarSection::Favorites);
        assert!(s.collapsed_sections.is_empty());
    }

    /// The arranged regions (`layout.rs`): a file from before them loads with the built-in
    /// arrangement, one that has them keeps them as written, and a list of another shape (edited
    /// by hand, a later version's) is left out alone instead of failing the file.
    #[test]
    fn the_arranged_regions_load_from_old_and_odd_files() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        let old = read(br#"{"show_hidden": true, "hidden_sections": ["network"]}"#);
        assert!(old.show_hidden);
        assert!(old.sidebar_order.is_empty() && old.pane_bar_order.is_empty());
        assert!(old.pane_bar_hidden.is_empty() && old.nav_hidden.is_empty());
        assert_eq!(old.hidden_sections, vec![SidebarSection::Network]);

        let arranged = read(
            br#"{"sidebar_order": ["tabs", "home", "someday"], "pane_bar_order": ["delete"],
                "pane_bar_hidden": ["cut"], "nav_hidden": ["refresh"]}"#,
        );
        assert_eq!(arranged.sidebar_order, ["tabs", "home", "someday"]);
        assert_eq!(arranged.pane_bar_order, ["delete"]);
        assert_eq!(arranged.pane_bar_hidden, ["cut"]);
        assert_eq!(arranged.nav_hidden, ["refresh"]);
        let json = serde_json::to_string(&arranged).unwrap();
        assert!(json.contains(r#""pane_bar_hidden":["cut"]"#), "{json}");

        let odd = read(
            br#"{"show_hidden": true, "sidebar_order": "tabs", "pane_bar_hidden": ["cut", 3, null]}"#,
        );
        assert!(odd.show_hidden, "the rest of the file loads");
        assert!(odd.sidebar_order.is_empty());
        assert_eq!(odd.pane_bar_hidden, ["cut"]);
    }

    /// Hidden sidebar sections are kept, once each; a name from a later version is skipped.
    #[test]
    fn hidden_sections_are_kept() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        assert!(Settings::default().hidden_sections.is_empty());
        let later =
            read(br#"{"hidden_sections": ["home", "someday", "this_pc", "home", "network"]}"#);
        assert_eq!(
            later.hidden_sections,
            vec![
                SidebarSection::Home,
                SidebarSection::ThisPc,
                SidebarSection::Network
            ]
        );
        let json = serde_json::to_string(&later).unwrap();
        assert!(
            json.contains(r#""hidden_sections":["home","this_pc","network"]"#),
            "{json}"
        );
        // The Shelf (0.11) is kept; the name 0.10 doesn't know is skipped without losing the rest.
        let shelf = read(br#"{"hidden_sections": ["shelf", "someday"]}"#);
        assert_eq!(shelf.hidden_sections, vec![SidebarSection::Shelf]);
        let json = serde_json::to_string(&shelf).unwrap();
        assert!(json.contains(r#""hidden_sections":["shelf"]"#), "{json}");

        let mut s = Settings::default();
        s.set_hidden(SidebarSection::Favorites, true);
        s.set_hidden(SidebarSection::Favorites, true);
        assert_eq!(s.hidden_sections, vec![SidebarSection::Favorites]);
        assert!(s.is_hidden(SidebarSection::Favorites));
        assert!(
            !s.is_collapsed(SidebarSection::Favorites),
            "hidden isn't collapsed"
        );
        s.set_hidden(SidebarSection::Favorites, false);
        assert!(s.hidden_sections.is_empty());
    }

    /// Each part of Home hides on its own (#1551): a file from before has none hidden and keeps
    /// its recent files switch, what is hidden is written back, and the favorites and the
    /// network stay hidden where the sidebar hides them.
    #[test]
    fn home_parts_hide_on_their_own() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        let old = read(br#"{"home_recent_files": false}"#);
        assert!(old.home_hidden.is_empty());
        assert!(
            old.home_own_hidden(HomePart::Recent),
            "the old switch counts"
        );
        assert!(old.home_shows(HomePart::Drives));

        let later = read(br#"{"home_hidden": ["drives", "someday", 3, "network"]}"#);
        assert_eq!(later.home_hidden, ["drives", "someday", "network"]);
        assert!(!later.home_shows(HomePart::Drives));
        assert!(!later.home_shows(HomePart::Network));
        assert!(later.home_shows(HomePart::Favorites));
        let json = serde_json::to_string(&later).unwrap();
        assert!(
            json.contains(r#""home_hidden":["drives","someday","network"]"#),
            "{json}"
        );

        let mut s = Settings::default();
        for part in HomePart::ALL {
            assert!(s.home_shows(part), "{part:?} is shown by default");
        }
        s.set_home_shows(HomePart::Favorites, false);
        s.set_home_shows(HomePart::Favorites, false);
        assert_eq!(s.home_hidden, ["favorites"], "once");
        assert!(
            !s.is_hidden(SidebarSection::Favorites),
            "the sidebar keeps them"
        );
        s.set_home_shows(HomePart::Recent, false);
        assert!(!s.home_recent_files && s.home_hidden == ["favorites"]);
        s.set_home_shows(HomePart::Drives, false);
        s.set_home_shows(HomePart::Network, false);
        assert!(HomePart::ALL.iter().all(|&part| !s.home_shows(part)));
        s.set_home_shows(HomePart::Drives, true);
        assert!(s.home_shows(HomePart::Drives));

        // The sidebar's hiding hides on Home too, and showing it there shows it in both.
        let mut s = Settings::default();
        s.set_hidden(SidebarSection::Network, true);
        assert!(!s.home_shows(HomePart::Network));
        assert!(!s.home_own_hidden(HomePart::Network));
        s.set_home_shows(HomePart::Network, true);
        assert!(s.home_shows(HomePart::Network));
        assert!(!s.is_hidden(SidebarSection::Network));
    }

    /// Home is off while the sidebar hides it, and once no part is left on it. Turned off, it keeps
    /// its parts as they were; turned on with none left, it has all of them.
    #[test]
    fn home_is_off_when_hidden_or_empty() {
        let mut s = Settings::default();
        assert!(s.home_on() && !s.is_hidden(SidebarSection::Home));
        s.set_home_shows(HomePart::Drives, false);
        s.set_hidden(SidebarSection::Home, true);
        assert!(!s.home_on() && s.is_hidden(SidebarSection::Home));
        s.set_hidden(SidebarSection::Home, false);
        assert!(s.home_on());
        assert_eq!(s.home_hidden, ["drives"], "the parts are as they were");

        for part in HomePart::ALL {
            assert!(s.home_on(), "before {part:?}");
            s.set_home_shows(part, false);
        }
        assert!(!s.home_on() && s.is_hidden(SidebarSection::Home));
        s.set_hidden(SidebarSection::Home, false);
        assert!(HomePart::ALL.iter().all(|&part| s.home_shows(part)));

        // What the sidebar hides stays hidden there.
        s.set_hidden(SidebarSection::Network, true);
        for part in HomePart::ALL {
            s.set_home_shows(part, false);
        }
        s.set_hidden(SidebarSection::Home, false);
        assert!(s.home_on() && s.is_hidden(SidebarSection::Network));
    }

    /// A file with both the old switch and single window mode (an older Arke ran after 0.7 and
    /// kept the key it knew) is read, not replaced by the defaults; the new key wins.
    #[test]
    fn both_tab_switches_in_one_file_still_read() {
        let both =
            br#"{"single_window": false, "open_external_in_tab": true, "show_hidden": true}"#;
        let s = parse_settings(both, Path::new("settings.json")).expect("read");
        assert!(!s.single_window);
        assert!(s.show_hidden, "the rest of the file too");
        let both = br#"{"open_external_in_tab": false, "single_window": true}"#;
        assert!(
            parse_settings(both, Path::new("settings.json"))
                .unwrap()
                .single_window
        );
    }

    /// Writes finishing out of order: a write of an older change that ends after a newer one
    /// leaves the newer one in the file.
    #[test]
    fn an_older_write_never_replaces_a_newer_one() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("settings.json");
        let written = parking_lot::Mutex::new(Written::default());
        let with_pin = |p: &str| Settings {
            pinned: vec![PathBuf::from(p)],
            ..Settings::default()
        };
        save_change(&path, &with_pin(r"C:\new"), 2, &written);
        save_change(&path, &with_pin(r"C:\old"), 1, &written);
        assert_eq!(load(&path).unwrap().pinned, [PathBuf::from(r"C:\new")]);
        // The same change again is no newer either.
        save_change(&path, &with_pin(r"C:\again"), 2, &written);
        assert_eq!(load(&path).unwrap().pinned, [PathBuf::from(r"C:\new")]);
        save_change(&path, &with_pin(r"C:\newer"), 3, &written);
        assert_eq!(load(&path).unwrap().pinned, [PathBuf::from(r"C:\newer")]);
        assert_eq!(written.lock().change, 3);
    }

    /// A settings file, or the session beside it, that another program holds is no first run and
    /// no broken file: reading it is an error, to be tried again. The settings don't wait for the
    /// session's for long.
    #[test]
    fn a_file_that_cant_be_read_now_is_not_a_first_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let session = crate::session_state::path_beside(&path);
        // A folder in a file's place can be read as little as a file that is held.
        std::fs::create_dir(&path).unwrap();
        assert!(read_files_at_start(&path, false).is_err());
        assert!(read_files_at_start(&path, true).is_err());
        assert!(!turn_off_takeover(&path));
        std::fs::remove_dir(&path).unwrap();

        std::fs::write(&path, br#"{"show_hidden": true}"#).unwrap();
        std::fs::create_dir(&session).unwrap();
        assert!(read_files_at_start(&path, false).is_err());
        let files = read_files_at_start(&path, true).unwrap();
        assert!(files.settings.show_hidden && !files.first_run);
        let in_folder = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(in_folder, 2, "nothing copied, nothing written");
    }

    /// A settings file that isn't understood and can't be copied aside isn't written over until
    /// it is.
    #[test]
    fn a_broken_file_is_copied_before_the_first_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let written = parking_lot::Mutex::new(Written {
            change: 0,
            uncopied: true,
        });
        // A folder can't be copied as a file.
        std::fs::create_dir(&path).unwrap();
        save_change(&path, &Settings::default(), 1, &written);
        assert!(path.is_dir() && written.lock().change == 0);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"{ broken").unwrap();
        save_change(&path, &Settings::default(), 1, &written);
        assert!(load(&path).is_some() && written.lock().change == 1);
        let copy = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.to_string_lossy().contains(".unreadable-"))
            .unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"{ broken");
    }

    /// Entries of a list this version can't read are written back in their places, commands and
    /// names of sections too, also into a backup; the entries around them are read. A list that
    /// isn't one is what the file is copied aside for.
    #[test]
    fn list_entries_that_cant_be_read_are_kept() {
        let file = serde_json::json!({
            "version": SETTINGS_VERSION,
            "pinned": ["D:\\a", {"path": "D:\\b", "color": "red"}, "D:\\c"],
            "favorites": [7, "D:\\tile"],
            "favorite_groups": ["Work"],
            "hidden_sections": ["shelf", "someday"],
            "menu_hidden": [3, "open"],
            "commands": [
                {"id": "1", "name": "One", "run": "a.exe {file}", "icon": "star"},
                {"id": "2", "name": "Two", "run": {"later": "b.exe"}},
            ],
        });
        let (mut settings, unread) =
            parse_noting(file.to_string().as_bytes(), Path::new("settings.json")).unwrap();
        assert!(unread.is_empty(), "{unread:?}");
        assert_eq!(
            settings.pinned,
            [PathBuf::from(r"D:\a"), PathBuf::from(r"D:\c")]
        );
        assert_eq!(settings.menu_hidden, ["open"]);
        assert_eq!(settings.commands.len(), 1);

        let lists = [
            "pinned",
            "favorites",
            "favorite_groups",
            "hidden_sections",
            "menu_hidden",
        ];
        let written = to_file(&settings).unwrap();
        for key in lists {
            assert_eq!(written[key], file[key], "{key}");
        }
        assert_eq!(written["commands"][0]["icon"], "star");
        assert_eq!(written["commands"][1], file["commands"][1]);
        let backup: serde_json::Value =
            serde_json::from_slice(&export_json(&settings).unwrap()).unwrap();
        assert_eq!(backup["pinned"], file["pinned"]);

        // Fewer entries around it now, and tiles back at the defaults.
        settings.pinned.clear();
        settings.favorites = None;
        let written = to_file(&settings).unwrap();
        assert_eq!(
            written["pinned"],
            serde_json::json!([{"path": "D:\\b", "color": "red"}])
        );
        assert!(written["favorites"].is_null());

        let odd = br#"{"pinned": "D:\\a", "commands": {}, "nav_hidden": 3, "show_hidden": true}"#;
        let (odd, unread) = parse_noting(odd, Path::new("settings.json")).unwrap();
        assert!(odd.show_hidden && odd.pinned.is_empty() && odd.commands.is_empty());
        assert_eq!(unread.len(), 3, "{unread:?}");
    }

    /// Settings saved before the Recycle Bin moved into the pinned list keep it pinned.
    #[test]
    fn recycle_bin_is_pinned_unless_unpinned() {
        let old = parse_settings(br#"{"pinned": []}"#, Path::new("settings.json")).unwrap();
        assert!(old.recycle_pinned);
        let unpinned =
            parse_settings(br#"{"recycle_pinned": false}"#, Path::new("settings.json")).unwrap();
        assert!(!unpinned.recycle_pinned);
    }

    /// #416: the tree doesn't follow the folder on a new install, and a file that stores the
    /// switch keeps it, either way.
    #[test]
    fn sidebar_follow_is_off_unless_the_file_says_otherwise() {
        assert!(!Settings::default().sidebar_follow);
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        assert!(!read(b"{}").sidebar_follow, "no value stored");
        assert!(read(br#"{"sidebar_follow": true}"#).sidebar_follow);
        assert!(!read(br#"{"sidebar_follow": false}"#).sidebar_follow);
        let on = Settings {
            sidebar_follow: true,
            ..Settings::default()
        };
        let bytes = serde_json::to_vec(&on).unwrap();
        assert!(
            read(&bytes).sidebar_follow,
            "written, so stored from then on"
        );
    }

    #[test]
    fn export_and_import_round_trip() {
        let mine = Settings {
            density: Density::Compact,
            show_hidden: true,
            taskbar_pins_id: Some("mine".into()),
            ..Settings::default()
        };
        let bytes = export_json(&mine).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains(EXPORT_MARK));
        // The recent folders and tabs aren't settings: never in an export.
        for key in crate::session_state::OLD_KEYS {
            assert!(!text.contains(&format!("\"{key}\"")), "{key} in {text}");
        }
        let back = parse_export(&bytes).unwrap();
        assert_eq!(back.density, Density::Compact);
        assert!(back.show_hidden);
        assert_eq!(back.taskbar_pins_id, None, "per machine");
        // A backup an older version made has them: they are left out.
        let old = br#"{"tab_layout": "top", "density": "compact", "recent": ["C:\\work"],
            "session_windows": [{"tabs": [{"panes": ["C:\\tab"]}], "active": 0, "place": null}]}"#;
        let old = parse_export(old).unwrap();
        assert!(old.other.is_empty(), "{:?}", old.other);

        let other = Settings {
            taskbar_pins_id: Some("other".into()),
            ..Settings::default()
        };
        let applied = other.imported(back);
        assert_eq!(applied.density, Density::Compact);
        assert_eq!(applied.taskbar_pins_id.as_deref(), Some("other"));

        assert!(matches!(
            parse_export(b"{\"name\": \"package\"}"),
            Err(BackupError::NotArke)
        ));
        assert!(matches!(
            parse_export(b"not json"),
            Err(BackupError::NotJson(_))
        ));
        assert!(matches!(parse_export(b"[1, 2]"), Err(BackupError::NotArke)));
    }

    /// What an imported file would run is named in full before any of it is taken over: not what is
    /// here already, nor an entry this version can't read.
    #[test]
    fn an_import_offers_what_runs_programs() {
        let theirs = Settings {
            external_copy: "copy.exe {sources}".into(),
            external_preview: "look.exe {file}".into(),
            external_preview_switch: "Go|{file}".into(),
            open_with_extra: vec!["a.exe".into(), "b.exe".into()],
            kept: [("commands".to_owned(), vec![(0, 5.into())])].into(),
            ..Settings::default()
        };
        let mine = Settings {
            external_copy: "copy.exe {sources}".into(),
            open_with_extra: vec!["a.exe".into()],
            ..Settings::default()
        };
        let offered = mine.offered_by(&theirs);
        let expected = Programs {
            external_preview: Some(("look.exe {file}".into(), "Go|{file}".into())),
            open_with: vec!["b.exe".into()],
            ..Programs::default()
        };
        assert_eq!(offered, expected);
        let mut applied = mine.imported(theirs.clone());
        assert_eq!(applied, mine, "nothing of theirs is run");
        applied.take_programs(offered);
        assert_eq!(applied.offered_by(&theirs), Programs::default());
        assert_eq!(applied.before_import(mine.clone()), mine);
        assert_eq!(mine.offered_by(&Settings::default()), Programs::default());
    }

    /// Pinning fills the tiles first, then the list. Unpinning works from either. Entries can move
    /// between the two, but not onto full tiles.
    #[test]
    fn pin_fills_tiles_then_the_list() {
        use crate::shell::{KnownFolder, Place, PlaceKind};
        let places = vec![
            Place {
                label: "User".into(),
                path: PathBuf::from(r"C:\home"),
                kind: PlaceKind::Folder(KnownFolder::Profile),
            },
            Place {
                label: "Desktop".into(),
                path: PathBuf::from(r"C:\home\Desktop"),
                kind: PlaceKind::Folder(KnownFolder::Desktop),
            },
        ];
        let p = |n: usize| PathBuf::from(format!(r"D:\p{n}"));
        let mut s = Settings::default();
        // Default tiles (Desktop) count as pinned; the profile folder is not a tile.
        assert!(s.is_pinned(Path::new(r"C:\home\Desktop"), &places));
        assert!(!s.is_pinned(Path::new(r"C:\home"), &places));

        for n in 1..FAVORITES_MAX {
            s.pin(&p(n), &places);
        }
        assert_eq!(s.tiles(&places).len(), FAVORITES_MAX);
        assert!(s.pinned.is_empty());
        // Tiles full: further pins go to the list; pinning twice changes nothing.
        s.pin(&p(100), &places);
        s.pin(&p(100), &places);
        s.pin(&p(1), &places);
        assert_eq!(s.pinned, [p(100)]);
        assert_eq!(s.tiles(&places).len(), FAVORITES_MAX);
        assert!(s.is_pinned(&p(100), &places));

        // Tiles full, so a list entry cannot move up.
        assert!(!s.move_to_tiles(&p(100), &places));
        assert_eq!(s.pinned, [p(100)]);
        // Moving a tile down (to the front of the list) frees a slot, then the list entry can move up.
        s.move_to_list(&p(3), &places);
        assert_eq!(s.pinned, [p(3), p(100)]);
        assert!(s.move_to_tiles(&p(100), &places));
        assert_eq!(s.pinned, [p(3)]);
        assert_eq!(s.tiles(&places).last(), Some(&p(100)));

        // Unpinning works for tiles, list entries and defaults.
        s.toggle_pin(&p(3), &places);
        s.toggle_pin(&p(100), &places);
        s.unpin(Path::new(r"C:\home\Desktop"), &places);
        assert!(s.pinned.is_empty());
        assert!(!s.is_pinned(&p(100), &places));
        assert!(!s.is_pinned(Path::new(r"C:\home\Desktop"), &places));
        // Removed from the tiles: p100 and Desktop (p3 was in the list at that point).
        assert_eq!(s.tiles(&places).len(), FAVORITES_MAX - 2);
    }

    /// "Show all as list" puts the tiles at the top of the list in their order; a pin then joins
    /// the list instead of making a tile; picked again, the first of the list go back to the
    /// tiles (#924).
    #[test]
    fn favorites_can_all_be_shown_as_a_list() {
        let p = |n: usize| PathBuf::from(format!(r"D:\p{n}"));
        let mut s = Settings {
            favorites: Some(vec![p(1), p(2)]),
            pinned: vec![p(3)],
            ..Settings::default()
        };
        assert!(!s.favorites_in_list());
        s.set_favorites_in_list(true, &[]);
        assert_eq!(s.pinned, [p(1), p(2), p(3)]);
        assert_eq!(s.favorites, Some(Vec::new()));
        assert!(s.favorites_in_list());
        assert_eq!(s.pin(&p(4), &[]), PinPlace::AsList);
        assert_eq!(s.pinned, [p(1), p(2), p(3), p(4)]);
        s.set_favorites_in_list(false, &[]);
        assert_eq!(s.favorites, Some(vec![p(1), p(2), p(3), p(4)]));
        assert!(s.pinned.is_empty());
        assert!(!s.favorites_in_list());
        // The default tiles are tiles, whatever places they come from.
        let s = Settings {
            pinned: vec![p(1)],
            ..Settings::default()
        };
        assert!(!s.favorites_in_list());
    }

    /// A file is a favorite of the list (#348): never a tile, whether moved, dragged or the list
    /// shown as tiles again; unpinned, it is forgotten as a file too.
    #[test]
    fn a_favorite_file_stays_in_the_list() {
        let p = |n: &str| PathBuf::from(format!(r"D:\{n}"));
        let mut s = Settings {
            favorites: Some(vec![p("a")]),
            ..Settings::default()
        };
        assert_eq!(s.pin_file(&p("notes.txt")), PinPlace::AsList);
        assert_eq!(s.pin_file(&p("notes.txt")), PinPlace::Already);
        assert_eq!(s.pinned, [p("notes.txt")]);
        assert!(s.is_favorite_file(&p("notes.txt")));
        assert!(!s.move_to_tiles(&p("notes.txt"), &[]));
        s.place_pin(&p("notes.txt"), PinSlot::Tile(0), &[]);
        assert_eq!(
            s.insert_pin(&p("notes.txt"), PinSlot::Tile(0), &[]),
            PinSlot::List(0)
        );
        assert_eq!(s.favorites, Some(vec![p("a")]));
        s.set_favorites_in_list(true, &[]);
        s.set_favorites_in_list(false, &[]);
        assert_eq!(s.favorites, Some(vec![p("a")]));
        assert_eq!(s.pinned, [p("notes.txt")]);
        let removed = s.take_favorite(&p("notes.txt"), &[]).unwrap();
        assert!(s.pinned.is_empty() && s.favorite_files.is_empty());
        s.put_back_favorite(&removed, &[]);
        assert_eq!(s.pinned, [p("notes.txt")]);
        assert!(s.is_favorite_file(&p("notes.txt")), "still a file");
    }

    /// Folders and programs dragged in together go in where they are let go, in their order; at
    /// the tiles the programs go to the end of the list, once (#1444).
    #[test]
    fn dragged_programs_go_in_the_list() {
        let p = |n: &str| PathBuf::from(format!(r"D:\{n}"));
        let mut s = Settings {
            favorites: Some(vec![p("a")]),
            pinned: vec![p("b"), p("c")],
            ..Settings::default()
        };
        let items = [(p("tool.exe"), false), (p("d"), true), (p("e.lnk"), false)];
        s.insert_pins(&items, PinSlot::List(1), &[]);
        assert_eq!(
            s.pinned,
            [p("b"), p("tool.exe"), p("d"), p("e.lnk"), p("c")]
        );
        assert_eq!(s.favorite_files, [p("tool.exe"), p("e.lnk")]);
        let items = [(p("x.exe"), false), (p("f"), true), (p("e.lnk"), false)];
        s.insert_pins(&items, PinSlot::Tile(0), &[]);
        assert_eq!(s.favorites, Some(vec![p("f"), p("a")]));
        assert_eq!(
            s.pinned,
            [
                p("b"),
                p("tool.exe"),
                p("d"),
                p("e.lnk"),
                p("c"),
                p("x.exe")
            ]
        );
        assert_eq!(s.favorite_files, [p("tool.exe"), p("e.lnk"), p("x.exe")]);
    }

    /// A place taken off the sidebar on its own is known in any letter case, once, and comes
    /// back (#670); the Recycle Bin's section is its pin (#1026).
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn places_and_the_recycle_bin_hide_on_their_own() {
        let mut s = Settings::default();
        s.set_place_hidden(Path::new(r"D:\"), true);
        s.set_place_hidden(Path::new(r"d:\"), true);
        assert_eq!(s.hidden_places, [PathBuf::from(r"d:\")]);
        assert!(s.is_place_hidden(Path::new(r"D:\")));
        s.set_place_hidden(Path::new(r"D:\"), false);
        assert!(s.hidden_places.is_empty());
        s.set_hidden(SidebarSection::RecycleBin, true);
        assert!(!s.recycle_pinned && s.is_hidden(SidebarSection::RecycleBin));
        assert!(s.hidden_sections.is_empty(), "kept as its pin");
        s.set_hidden(SidebarSection::RecycleBin, false);
        assert!(s.recycle_pinned);
    }

    /// Dragging reorders within an area and moves across areas; onto full tiles a list entry swaps.
    #[test]
    fn dragging_pins_reorders_and_moves_between_areas() {
        let p = |n: usize| PathBuf::from(format!(r"D:\p{n}"));
        let mut s = Settings {
            favorites: Some(vec![p(0), p(1), p(2)]),
            pinned: vec![p(10), p(11)],
            ..Settings::default()
        };
        // Dragging forward within the tiles lands on that slot.
        s.place_pin(&p(0), PinSlot::Tile(2), &[]);
        assert_eq!(s.favorites, Some(vec![p(1), p(2), p(0)]));
        // List entry onto tiles with room: inserted before that slot.
        s.place_pin(&p(11), PinSlot::Tile(0), &[]);
        assert_eq!(s.favorites, Some(vec![p(11), p(1), p(2), p(0)]));
        assert_eq!(s.pinned, [p(10)]);
        // Tile to the end of the list.
        s.place_pin(&p(1), PinSlot::List(usize::MAX), &[]);
        assert_eq!(s.favorites, Some(vec![p(11), p(2), p(0)]));
        assert_eq!(s.pinned, [p(10), p(1)]);
        // Reorder within the list.
        s.place_pin(&p(1), PinSlot::List(0), &[]);
        assert_eq!(s.pinned, [p(1), p(10)]);
        // Dragging does not add unpinned folders.
        s.place_pin(&p(99), PinSlot::Tile(0), &[]);
        assert!(!s.is_pinned(&p(99), &[]));

        // Tiles full: a list entry dragged onto them swaps with that tile.
        let mut full = Settings {
            favorites: Some((0..FAVORITES_MAX).map(p).collect()),
            pinned: vec![p(50), p(51)],
            ..Settings::default()
        };
        full.place_pin(&p(51), PinSlot::Tile(3), &[]);
        let tiles = full.favorites.clone().unwrap();
        assert_eq!(tiles.len(), FAVORITES_MAX);
        assert_eq!(tiles[3], p(51));
        assert_eq!(full.pinned, [p(50), p(3)]);
    }

    /// Folders dragged onto the sidebar go in at an insertion point, whether pinned before or not.
    #[test]
    fn inserting_pins_adds_or_moves_them_to_the_insertion_point() {
        let p = |n: usize| PathBuf::from(format!(r"D:\p{n}"));
        let mut s = Settings {
            favorites: Some(vec![p(0), p(1), p(2)]),
            pinned: vec![p(10)],
            ..Settings::default()
        };
        // A new folder between the first two tiles.
        assert_eq!(s.insert_pin(&p(5), PinSlot::Tile(1), &[]), PinSlot::Tile(1));
        assert_eq!(s.favorites, Some(vec![p(0), p(5), p(1), p(2)]));
        // A tile moved forward: the point is counted with it still there.
        assert_eq!(s.insert_pin(&p(0), PinSlot::Tile(3), &[]), PinSlot::Tile(2));
        assert_eq!(s.favorites, Some(vec![p(5), p(1), p(0), p(2)]));
        // A list entry onto the tiles leaves the list; a tile into the list leaves the tiles.
        s.insert_pin(&p(10), PinSlot::Tile(0), &[]);
        assert_eq!(s.favorites, Some(vec![p(10), p(5), p(1), p(0), p(2)]));
        assert!(s.pinned.is_empty());
        s.insert_pin(&p(1), PinSlot::List(usize::MAX), &[]);
        assert_eq!(s.pinned, [p(1)]);

        // Full tiles: the last other tile makes room, to the top of the list.
        let mut full = Settings {
            favorites: Some((0..FAVORITES_MAX).map(p).collect()),
            pinned: vec![p(50)],
            ..Settings::default()
        };
        full.insert_pin(&p(99), PinSlot::Tile(usize::MAX), &[]);
        let tiles = full.favorites.clone().unwrap();
        assert_eq!(tiles.len(), FAVORITES_MAX);
        assert_eq!(tiles.last(), Some(&p(99)));
        assert_eq!(full.pinned, [p(FAVORITES_MAX - 1), p(50)]);
    }

    /// Acrylic saves so 0.10 still reads the file: `material` keeps a value 0.10 knows and the
    /// backdrop goes in a field 0.10 ignores.
    #[test]
    fn acrylic_saves_so_0_10_can_read_the_file() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        let acrylic = Settings {
            material: Material::Acrylic,
            ..Settings::default()
        };
        save(&path, &acrylic).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json["material"], "mica");
        assert_eq!(json["backdrop"], "acrylic");
        assert_eq!(load(&path).unwrap().material, Material::Acrylic);
        for material in [
            Material::Mica,
            Material::MicaAlt,
            Material::Acrylic,
            Material::Solid,
        ] {
            let saved = Settings {
                material,
                ..Settings::default()
            };
            save(&path, &saved).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let old: Look010 = serde_json::from_slice(&bytes).unwrap();
            let read_as_expected = match material {
                Material::Mica | Material::Acrylic => matches!(old.material, Material010::Mica),
                Material::MicaAlt => matches!(old.material, Material010::MicaAlt),
                Material::Solid => matches!(old.material, Material010::Solid),
            };
            assert!(read_as_expected, "0.10 reads {material:?}");
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                json.get("backdrop").is_some(),
                material == Material::Acrylic,
                "backdrop only for Acrylic"
            );
            assert_eq!(load(&path).unwrap().material, material);
        }
        // A pre-release that wrote `acrylic` into `material`, and a name nobody knows.
        std::fs::write(&path, br#"{"material":"acrylic"}"#).unwrap();
        assert_eq!(load(&path).unwrap().material, Material::Acrylic);
        std::fs::write(&path, br#"{"material":"glass","tint":"accent"}"#).unwrap();
        let odd = load(&path).unwrap();
        assert_eq!(
            (odd.material, odd.tint),
            (Material::default(), Tint::Accent)
        );
        std::fs::write(&path, br#"{"material":"solid","backdrop":"vibrant"}"#).unwrap();
        assert_eq!(load(&path).unwrap().material, Material::Solid);
    }

    /// `--restore-explorer` flips only that switch in the file.
    #[test]
    fn restoring_explorer_flips_only_its_switch() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{"pinned":["D:\\x"],"open_folders_in_arke":true}"#,
        )
        .unwrap();
        assert!(turn_off_takeover(&path));
        let off = load(&path).unwrap();
        assert!(!off.open_folders_in_arke);
        assert_eq!(off.pinned, [PathBuf::from(r"D:\x")], "other settings stay");
        // An older version's file: its recent folders go to the session file, not away.
        std::fs::write(
            &path,
            br#"{"recent":["C:\\kept"],"open_folders_in_arke":true}"#,
        )
        .unwrap();
        assert!(turn_off_takeover(&path));
        let session = crate::session_state::path_beside(&path);
        assert!(
            std::fs::read_to_string(&session)
                .unwrap()
                .contains(r"C:\\kept")
        );
        assert!(!std::fs::read_to_string(&path).unwrap().contains("kept"));
        std::fs::write(&path, b"{ broken").unwrap();
        assert!(
            !turn_off_takeover(&path),
            "an unreadable file is left alone"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
    }

    #[test]
    fn round_trips_and_tolerates_missing_fields() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.toggle_pin(Path::new(r"C:\a"), &[]);
        s.density = Density::Compact;
        save(&path, &s).unwrap();
        assert_eq!(load(&path), Some(s.clone()));
        // Old settings files with missing fields get defaults.
        std::fs::write(&path, br#"{"pinned":["D:\\x"]}"#).unwrap();
        let old = load(&path).unwrap();
        assert_eq!(old.pinned, [PathBuf::from(r"D:\x")]);
        assert_eq!(old.tab_layout, TabLayout::Vertical);
        assert!(
            old.show_extensions
                && old.show_thumbnails
                && old.keep_running
                && old.fast_recycle
                && old.fast_copy,
            "new switches default to on"
        );
        assert!(
            !old.open_folders_in_arke,
            "taking over Explorer is opt-in, never on by default"
        );
        // Accent is a string; unknown values fall back to the default and other settings still load.
        std::fs::write(&path, br##"{"accent":"#0078D4","density":"compact"}"##).unwrap();
        let blue = load(&path).unwrap();
        assert_eq!(blue.accent, Accent::Color(0x0078d4));
        assert_eq!(blue.density, Density::Compact);
        std::fs::write(&path, br#"{"accent":"sparkly","density":"compact"}"#).unwrap();
        let odd = load(&path).unwrap();
        assert_eq!(odd.accent, Accent::Arke);
        assert_eq!(odd.density, Density::Compact);
        let windows = Settings {
            accent: Accent::Windows,
            ..Settings::default()
        };
        save(&path, &windows).unwrap();
        assert_eq!(load(&path).unwrap().accent, Accent::Windows);
        std::fs::write(&path, br#"{"tint":"accent","material":"mica_alt"}"#).unwrap();
        let look = load(&path).unwrap();
        assert_eq!(
            (look.tint, look.material),
            (Tint::Accent, Material::MicaAlt)
        );
        // Acrylic is stored where 0.10 can read it: `mica` plus a `backdrop`.
        std::fs::write(&path, br##"{"tint":"#102030"}"##).unwrap();
        assert_eq!(load(&path).unwrap().tint, Tint::Color(0x10_2030));
        // The file list's color for the frame (#576) is read back as it was chosen.
        std::fs::write(&path, br#"{"tint":"paper"}"#).unwrap();
        assert_eq!(load(&path).unwrap().tint, Tint::Paper);
        // So is the white file list.
        save(
            &path,
            &Settings {
                tint: Tint::White,
                ..Settings::default()
            },
        )
        .unwrap();
        assert_eq!(load(&path).unwrap().tint, Tint::White);
        assert_eq!(Accent::parse_hex("#0af"), Some(0x00aaff));
        assert_eq!(Accent::parse_hex("0078d4"), Some(0x0078d4));
        assert_eq!(Accent::parse_hex("#0078d"), None);
        assert_eq!(Accent::parse_hex("zzzzzz"), None);
        // What a drag does with no key: read back, and a later version's value is the default.
        std::fs::write(&path, br#"{"drag_default":"copy","density":"compact"}"#).unwrap();
        let copies = load(&path).unwrap();
        assert_eq!(
            copies.drag_default,
            crate::explorer::drop_policy::DragDefault::Copy
        );
        std::fs::write(&path, br#"{"drag_default":"ask","density":"compact"}"#).unwrap();
        let later = load(&path).unwrap();
        assert_eq!(
            later.drag_default,
            crate::explorer::drop_policy::DragDefault::Explorer
        );
        assert_eq!(later.density, Density::Compact);
        // A corrupt file does not panic.
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load(&path), None);
    }

    #[test]
    fn plain_http_allowances_are_per_origin_and_persist() {
        let mut s = Settings::default();
        assert!(s.insecure_http.is_empty(), "nothing is allowed by default");
        s.set_insecure_http("http://u@nas", true);
        s.set_insecure_http("http://u@nas", true);
        s.set_insecure_http("http://u@other", true);
        assert_eq!(s.insecure_http, ["http://u@nas", "http://u@other"]);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.insecure_http, s.insecure_http);
        s.set_insecure_http("http://u@nas", false);
        assert_eq!(s.insecure_http, ["http://u@other"]);
    }

    /// The other servers a location may be sent on to (#381) are per location, kept once each,
    /// and persist.
    #[test]
    fn redirect_allowances_are_per_location_and_persist() {
        let mut s = Settings::default();
        assert!(s.dav_redirects.is_empty(), "nothing is allowed by default");
        let cdn = "https://cdn.example.net:443";
        s.set_dav_redirect("https://u@nas:443", cdn, true);
        s.set_dav_redirect("https://u@nas:443", cdn, true);
        s.set_dav_redirect("https://u@other:443", cdn, true);
        assert_eq!(s.dav_redirects["https://u@nas:443"], [cdn]);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.dav_redirects, s.dav_redirects);
        s.set_dav_redirect("https://u@nas:443", cdn, false);
        assert!(!s.dav_redirects.contains_key("https://u@nas:443"));
        assert_eq!(s.dav_redirects.len(), 1);
    }

    /// #528: the status chip is on by default, also in a settings file from before it, and
    /// turned off it stays off.
    #[test]
    fn the_status_chip_is_on_unless_turned_off() {
        assert!(Settings::default().status_chip);
        let old: Settings = serde_json::from_str(r#"{"show_checkboxes": true}"#).unwrap();
        assert!(old.status_chip && old.show_checkboxes);
        let off = Settings {
            status_chip: false,
            ..Settings::default()
        };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&off).unwrap()).unwrap();
        assert!(!back.status_chip);
    }

    #[test]
    fn saved_remote_places_replace_by_url_and_hold_no_password() {
        let mut s = Settings::default();
        let place = |url: &str, key: Option<&str>| RemotePlace {
            url: PathBuf::from(url),
            key_file: key.map(PathBuf::from),
            other: serde_json::Map::new(),
        };
        s.save_remote_place(place("sftp://a@nas", None));
        s.save_remote_place(place("https://dav.example.com/files", None));
        s.save_remote_place(place("sftp://a@nas", Some(r"C:\k\id_ed25519")));
        assert_eq!(s.remote_places.len(), 2, "same URL replaces");
        assert_eq!(
            s.remote_places[0],
            place("sftp://a@nas", Some(r"C:\k\id_ed25519"))
        );
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("remote_places") && !json.contains("password"));
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.remote_places, s.remote_places);
        s.forget_remote_place(Path::new("sftp://a@nas"));
        assert_eq!(
            s.remote_places,
            [place("https://dav.example.com/files", None)]
        );
    }

    /// A share taken out of the Network list is a setting: kept once, whatever the spelling.
    /// (The list itself, and that visiting a removed share doesn't bring it back:
    /// `session_state.rs`'s tests.)
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn a_removed_share_is_kept_once() {
        let mut s = Settings::default();
        s.forget_share(Path::new(r"\\nas\docs"));
        s.forget_share(Path::new(r"\\NAS\Docs\"));
        assert_eq!(
            s.net_places_removed.len(),
            1,
            "removed once, whatever the spelling"
        );
        s.unforget_share(Path::new(r"\\nas\docs\sub"));
        assert!(s.net_places_removed.is_empty(), "typed in the path bar");
    }

    #[test]
    fn the_win_e_switch_is_read_without_loading_the_rest() {
        assert!(switch(
            br#"{"win_e_opens_arke":true,"pinned":[]}"#,
            "win_e_opens_arke"
        ));
        assert!(switch(
            b"\xEF\xBB\xBF{\"win_e_opens_arke\":true}",
            "win_e_opens_arke"
        ));
        assert!(!switch(
            br#"{"win_e_opens_arke":false}"#,
            "win_e_opens_arke"
        ));
        assert!(
            !switch(br#"{"open_folders_in_arke":true}"#, "win_e_opens_arke"),
            "off unless set"
        );
        assert!(!switch(b"{ broken", "win_e_opens_arke"));
    }

    #[test]
    fn the_redirection_guard_policy_is_off_by_default_and_per_machine() {
        let key = "redirection_guard_by_policy";
        assert!(!Settings::default().redirection_guard_by_policy);
        let old = parse_settings(br#"{"pinned":[]}"#, Path::new("settings.json")).unwrap();
        assert!(!old.redirection_guard_by_policy, "missing in older files");
        let on = Settings {
            redirection_guard_by_policy: true,
            ..Settings::default()
        };
        let json = serde_json::to_vec(&on).unwrap();
        assert!(switch(&json, key), "read early without loading the rest");
        assert!(!switch(br#"{"pinned":[]}"#, key));
        let back: Settings = serde_json::from_slice(&json).unwrap();
        assert!(back.redirection_guard_by_policy);
        // A policy of this PC: not exported, and an import keeps this PC's.
        let exported = export_json(&on).unwrap();
        assert!(!parse_export(&exported).unwrap().redirection_guard_by_policy);
        assert!(on.imported(Settings::default()).redirection_guard_by_policy);
        assert!(!Settings::default().imported(on).redirection_guard_by_policy);
    }

    #[test]
    fn uninstall_keeps_settings_but_turns_takeover_off() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("settings.json");
        assert!(turn_off_takeover(&path), "no file, nothing to do");
        let settings = Settings {
            open_folders_in_arke: true,
            show_hidden: true,
            ..Settings::default()
        };
        save(&path, &settings).unwrap();
        assert!(turn_off_takeover(&path));
        let kept = load(&path).unwrap();
        assert!(!kept.open_folders_in_arke);
        assert!(kept.show_hidden, "other settings stay");
    }

    /// A file from a later version: unknown enum values (also nested, and a value of another
    /// shape), unknown top-level keys (one holding nested objects), unknown keys inside known
    /// structs (kept in their objects) and a higher version.
    const FUTURE: &str = r##"{
        "version": 99,
        "material": "glass",
        "theme": "sepia",
        "update_channel_choice": "beta",
        "tint": {"gradient": ["#102030", "#405060"]},
        "density": "compact",
        "show_hidden": true,
        "accent": "#0078d4",
        "pinned": ["D:\\work"],
        "hidden_sections": ["shelf", "someday"],
        "column_widths": {"name": 300, "rating": 80},
        "future_switch": true,
        "future_look": {"glow": {"strength": 3, "colors": ["#fff", "#000"]}}
    }"##;

    /// The keys of [`FUTURE`] this version doesn't know, kept as they were.
    fn future_keys() -> serde_json::Map<String, serde_json::Value> {
        object(serde_json::json!({
            "future_switch": true,
            "future_look": {"glow": {"strength": 3, "colors": ["#fff", "#000"]}}
        }))
    }

    /// The map of a JSON object, as a struct's kept keys hold it.
    fn object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        serde_json::from_value(value).unwrap()
    }

    /// A later version's file loads with every setting this version knows, falls back to the
    /// default only for the values it doesn't know, and saves back with its unknown keys and its
    /// version, in a file 0.10 still reads.
    #[test]
    fn a_later_versions_file_loads_and_keeps_what_this_version_does_not_know() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        std::fs::write(&path, FUTURE).unwrap();
        let loaded = load(&path).expect("a later version's file loads");
        let expected = Settings {
            version: 99,
            density: Density::Compact,
            show_hidden: true,
            accent: Accent::Color(0x0078d4),
            pinned: vec![PathBuf::from(r"D:\work")],
            hidden_sections: vec![SidebarSection::Shelf],
            column_widths: ColumnWidths {
                name: Some(300),
                other: object(serde_json::json!({"rating": 80})),
                ..ColumnWidths::default()
            },
            // `material`, `theme`, `update_channel_choice` and `tint`: their defaults.
            other: future_keys(),
            kept: [("hidden_sections".to_owned(), vec![(1, "someday".into())])].into(),
            ..Settings::default()
        };
        assert_eq!(loaded, expected);

        save(&path, &loaded).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["version"], 99, "a later version's number is kept");
        assert_eq!(saved["future_switch"], true);
        assert_eq!(saved["future_look"], future_keys()["future_look"]);
        assert_eq!(saved["column_widths"]["rating"], 80);
        assert_eq!(saved["show_hidden"], true);
        assert_eq!(saved["density"], "compact");
        assert_eq!(saved["material"], "mica");
        assert!(saved.get("backdrop").is_none());
        assert!(
            serde_json::from_slice::<Look010>(&bytes).is_ok(),
            "0.10 reads it"
        );
        assert_eq!(load(&path), Some(loaded), "and it reads back the same");
    }

    /// A later version's keys inside each nested object of the file: a remote place, the column
    /// widths, the column view widths and a drive's table time. (Those of the session's objects
    /// are in `session_state.rs`'s tests.)
    const FUTURE_NESTED: &str = r#"{
        "show_hidden": true,
        "remote_places": [{"url": "sftp://a@nas", "port_knock": [1, 2, 3]}],
        "column_widths": {"name": 300, "rating": 80},
        "column_view_widths": {"parent": 200, "preview": 400},
        "mft_list": {"C:\\": {"ms": 900, "done": true, "method": "usn"}}
    }"#;

    /// Where each of [`FUTURE_NESTED`]'s unknown keys is (a JSON pointer).
    const FUTURE_NESTED_KEYS: [&str; 4] = [
        "/remote_places/0/port_knock",
        "/column_widths/rating",
        "/column_view_widths/preview",
        "/mft_list/C:\\/method",
    ];

    /// A later version's keys inside nested objects load into the object they were in and are
    /// written back there when an unrelated setting changes: going back to an older version (a
    /// nightly or rc to stable) and forward again loses nothing.
    #[test]
    fn a_later_versions_keys_inside_nested_settings_are_kept() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        std::fs::write(&path, FUTURE_NESTED).unwrap();
        let mut loaded = load(&path).expect("a later version's file loads");
        let keys = |map: &serde_json::Map<String, serde_json::Value>| {
            map.keys().cloned().collect::<Vec<_>>()
        };
        assert_eq!(keys(&loaded.remote_places[0].other), ["port_knock"]);
        assert_eq!(keys(&loaded.column_widths.other), ["rating"]);
        assert_eq!(loaded.column_widths.name, Some(300));
        assert_eq!(keys(&loaded.column_view_widths.other), ["preview"]);
        assert_eq!(keys(&loaded.mft_list[r"C:\"].other), ["method"]);
        assert!(loaded.other.is_empty(), "none of them at the top level");

        // An unrelated change is saved.
        loaded.show_hidden = false;
        save(&path, &loaded).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let future: serde_json::Value = serde_json::from_str(FUTURE_NESTED).unwrap();
        for pointer in FUTURE_NESTED_KEYS {
            assert!(saved.pointer(pointer).is_some(), "{pointer} is lost");
            assert_eq!(saved.pointer(pointer), future.pointer(pointer), "{pointer}");
        }
        assert_eq!(saved["show_hidden"], false);
        assert!(
            serde_json::from_slice::<Look010>(&bytes).is_ok(),
            "0.10 reads it"
        );
        assert_eq!(load(&path), Some(loaded), "and it reads back the same");
    }

    /// A file of this version with nothing unknown in it saves byte for byte as it was, and its
    /// nested objects hold their fields and nothing more: an empty map of kept keys writes
    /// nothing.
    #[test]
    fn a_current_file_saves_byte_for_byte_as_it_was() {
        let settings = Settings {
            show_hidden: true,
            remote_places: vec![RemotePlace {
                url: PathBuf::from("sftp://a@nas"),
                key_file: Some(PathBuf::from(r"C:\k\id_ed25519")),
                other: serde_json::Map::new(),
            }],
            column_widths: ColumnWidths {
                name: Some(300),
                ..ColumnWidths::default()
            },
            column_view_widths: ColumnViewWidths {
                parent: Some(200),
                ..ColumnViewWidths::default()
            },
            mft_list: [(
                r"C:\".to_owned(),
                TableTime {
                    ms: 900,
                    done: true,
                    other: serde_json::Map::new(),
                },
            )]
            .into(),
            ..Settings::default()
        };
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        save(&path, &settings).unwrap();
        let first = std::fs::read(&path).unwrap();

        let value: serde_json::Value = serde_json::from_slice(&first).unwrap();
        let keys = |pointer: &str| -> Vec<String> {
            let mut keys: Vec<String> = value
                .pointer(pointer)
                .and_then(serde_json::Value::as_object)
                .unwrap()
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(keys("/remote_places/0"), ["key_file", "url"]);
        assert_eq!(
            keys("/column_widths"),
            [
                "attributes",
                "bitrate",
                "created",
                "dimensions",
                "extension",
                "length",
                "link_target",
                "location",
                "modified",
                "name",
                "size",
                "type"
            ]
        );
        assert_eq!(keys("/column_view_widths"), ["current", "parent"]);
        assert_eq!(keys("/mft_list/C:\\"), ["done", "ms"]);

        let loaded = load(&path).unwrap();
        assert_eq!(loaded, settings);
        save(&path, &loaded).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first, "byte for byte");
    }

    /// #2171: a file from before the Bitrate column loads with it off, and what chooses it (the
    /// column, its width, the default sort) comes back as written.
    #[test]
    fn the_bitrate_column_is_read_and_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"show_length": true}"#).unwrap();
        let mut settings = load(&path).expect("an older file reads");
        assert!(!settings.show_bitrate);
        assert_eq!(settings.column_widths.bitrate, None);

        settings.show_bitrate = true;
        settings.sort_by = SortBy::Bitrate;
        settings
            .column_widths
            .set(crate::prefs::Col::Bitrate, Some(120));
        save(&path, &settings).unwrap();
        assert_eq!(load(&path).expect("what was written reads"), settings);
    }

    /// What an older version reads of the default grouping: the switch it always had.
    #[derive(Deserialize)]
    struct GroupSwitch {
        group_rows: bool,
    }

    /// #1748, #1749: a file from before the default grouping had a column holds the switch
    /// only: on groups by the sort's column, off doesn't group, folders aren't kept apart.
    #[test]
    fn an_old_group_switch_reads_as_the_default_grouping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for on in [true, false] {
            std::fs::write(&path, format!(r#"{{"group_rows": {on}}}"#)).unwrap();
            let loaded = load(&path).expect("an older file reads");
            assert_eq!(loaded.group_rows, on);
            assert_eq!(loaded.group_by, None);
            assert!(!loaded.group_folders_own);
            assert_eq!(
                loaded.default_grouping(),
                Grouping {
                    on,
                    by: None,
                    folders_own: false
                }
            );
        }
        // A file that never had it: not grouped.
        std::fs::write(&path, "{}").unwrap();
        assert!(!load(&path).unwrap().default_grouping().on);
    }

    /// The other way: a file written with a column and folders kept apart still holds the switch
    /// as the version before had it, so that version groups by the sort's column (the two new
    /// keys are ones it keeps unread, like any later key). A column this version doesn't know
    /// reads as the sort's, without costing the rest of the file.
    #[test]
    fn the_default_grouping_is_readable_by_an_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings {
            group_rows: true,
            group_by: Some(SortBy::Created),
            group_folders_own: true,
            ..Settings::default()
        };
        save(&path, &settings).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["group_rows"], true);
        assert_eq!(value["group_by"], "created");
        assert_eq!(value["group_folders_own"], true);
        assert!(
            serde_json::from_slice::<GroupSwitch>(&bytes)
                .unwrap()
                .group_rows,
            "an older version sees the switch on"
        );
        let loaded = load(&path).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.default_grouping(),
            Grouping {
                on: true,
                by: Some(SortColumn::Created),
                folders_own: true
            }
        );
        // Saved again, byte for byte.
        save(&path, &loaded).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "byte for byte");

        // Not grouped: the switch is off there too, whatever column was left.
        let off = Settings {
            group_rows: false,
            group_by: Some(SortBy::Created),
            ..Settings::default()
        };
        save(&path, &off).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !serde_json::from_slice::<GroupSwitch>(&bytes)
                .unwrap()
                .group_rows
        );
        assert!(!load(&path).unwrap().default_grouping().on);

        // A later version's column: the sort's, and the rest of the file is kept.
        std::fs::write(
            &path,
            r#"{"group_rows": true, "group_by": "hologram", "show_hidden": true}"#,
        )
        .unwrap();
        let later = load(&path).expect("a later version's column doesn't fail the file");
        assert!(later.show_hidden);
        assert_eq!(
            later.default_grouping(),
            Grouping {
                on: true,
                by: None,
                folders_own: false
            }
        );
    }

    /// The widths of a zip's two columns are in the file once the user sized them, and gone again
    /// with the default width.
    #[test]
    fn a_zip_s_column_widths_are_written_once_sized() {
        use crate::prefs::Col;
        let mut widths = ColumnWidths::default();
        let written = |widths: &ColumnWidths| serde_json::to_value(widths).unwrap();
        for col in Col::OF_ZIP {
            assert!(written(&widths).get(col.key()).is_none());
            widths.set(col, Some(90));
            let value = written(&widths);
            assert_eq!(value[col.key()], 90);
            assert_eq!(
                serde_json::from_value::<ColumnWidths>(value).unwrap(),
                widths
            );
            widths.set(col, None);
            assert!(written(&widths).get(col.key()).is_none());
        }
    }

    /// The keys read or written by code of their own are not kept unread: `backdrop` is written
    /// once, for Acrylic only, and doesn't bring Acrylic back after it was turned off; the old
    /// switches the migrations read and the export marker are dropped.
    #[test]
    fn handled_keys_are_not_kept_or_written_twice() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        std::fs::write(
            &path,
            br#"{
                "material": "mica", "backdrop": "acrylic",
                "open_external_in_tab": false, "this_pc_collapsed": true,
                "use_teracopy": false, "space_quicklook": false,
                "arke_settings_export": 1, "future_switch": true
            }"#,
        )
        .unwrap();
        let mut s = load(&path).unwrap();
        assert_eq!(s.material, Material::Acrylic);
        assert!(!s.single_window);
        assert_eq!(s.collapsed_sections, vec![SidebarSection::ThisPc]);
        assert_eq!(
            s.other.keys().collect::<Vec<_>>(),
            ["future_switch"],
            "only the key nothing reads"
        );

        save(&path, &s).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("\"backdrop\"").count(), 1, "{text}");
        for old in HANDLED_KEYS.iter().filter(|k| **k != BACKDROP_KEY) {
            assert!(!text.contains(old), "{old} in {text}");
        }
        assert_eq!(load(&path).unwrap().material, Material::Acrylic);

        s.material = Material::Mica;
        save(&path, &s).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("backdrop"), "{text}");
        assert_eq!(
            load(&path).unwrap().material,
            Material::Mica,
            "not brought back"
        );
    }

    /// A file that exists but doesn't parse, even leniently, is copied aside when it is read at
    /// startup, before the defaults it gets can be saved over it; a missing or readable file is
    /// not copied.
    #[test]
    fn an_unreadable_file_is_copied_aside_before_anything_is_written() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        let copies = || -> Vec<PathBuf> {
            std::fs::read_dir(tmp_dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|p| {
                    p.file_name().is_some_and(|n| {
                        n.to_string_lossy().starts_with("settings.json.unreadable-")
                    })
                })
                .collect()
        };
        let read_at_start = |path: &Path| {
            let files = read_files_at_start(path, false).unwrap();
            (files.settings, files.first_run)
        };
        // A value of another type costs only its own setting.
        let rest = Settings {
            pinned: vec![PathBuf::from(r"D:\x")],
            show_extensions: false,
            ..Settings::default()
        };
        let some = br#"{"version": 4, "show_hidden": "yes", "pinned": ["D:\\x"], "show_extensions": false}"#;
        let broken: [(&[u8], &Settings); 4] = [
            (b"{ broken", &Settings::default()),
            (b"[1, 2]", &Settings::default()),
            (b"null", &Settings::default()),
            (some, &rest),
        ];
        for (bytes, expected) in broken {
            std::fs::write(&path, bytes).unwrap();
            let (settings, first_run) = read_at_start(&path);
            assert!(!first_run, "a broken file is not a first run");
            assert_eq!(settings, *expected);
            let copies = copies();
            assert_eq!(copies.len(), 1, "one copy");
            assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
            assert_eq!(
                std::fs::read(&path).unwrap(),
                bytes,
                "the file is left as it was"
            );
            // The defaults saved over it later leave the copy alone.
            save(&path, &settings).unwrap();
            assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
            std::fs::remove_file(&copies[0]).unwrap();
        }

        std::fs::remove_file(&path).unwrap();
        let (settings, first_run) = read_at_start(&path);
        assert!(first_run, "no file: a first run");
        assert_eq!(settings, Settings::default());
        std::fs::write(&path, br#"{"show_hidden": true, "material": "glass"}"#).unwrap();
        let (settings, first_run) = read_at_start(&path);
        assert!(settings.show_hidden && !first_run);
        assert!(
            copies().is_empty(),
            "nothing copied for a missing or readable file"
        );
    }

    /// What 0.11.0 wrote for `settings`: this version's file without the `version` it added (and
    /// no kept keys, which 0.11.0 didn't have).
    fn as_0_11_0_wrote(settings: &Settings) -> serde_json::Value {
        assert!(settings.other.is_empty());
        let mut value = serde_json::to_value(settings).unwrap();
        downgrade_material(&mut value);
        value.as_object_mut().unwrap().remove("version");
        // Through text, as a file is read.
        serde_json::from_slice(&serde_json::to_vec_pretty(&value).unwrap()).unwrap()
    }

    /// Files of 0.10 and of 0.11 with Acrylic load as they did, through the migrations of a file
    /// without a version, and save the same apart from the `version` now written, in a file 0.10
    /// still reads.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn files_of_0_10_and_0_11_load_and_save_as_before() {
        let p = PathBuf::from;
        // Their recent folders and windows: `session_state.rs`'s tests.
        let v0_11 = Settings {
            material: Material::Acrylic,
            tint: Tint::Paper,
            accent: Accent::Color(0x0078d4),
            theme: ThemeMode::Dark,
            dark_shade: DarkShade::Gray,
            density: Density::Comfortable,
            tab_layout: TabLayout::Horizontal,
            new_tab: NewTabAction::Home,
            last_tab: LastTabAction::Home,
            hidden_sections: vec![SidebarSection::Shelf],
            collapsed_sections: vec![SidebarSection::ThisPc],
            search_default: crate::explorer::scope::Scope::Subfolders,
            status_chip: false,
            start_location: StartLocation::LastSession,
            sort_by: SortBy::Modified,
            folders: FolderOrder::AlwaysFirst,
            default_view: ViewMode::Columns,
            nav_scope: NavScope::WithinTab,
            language: Language::of("ja").unwrap(),
            update_channel_choice: Some(crate::build_info::Channel::Rc),
            pinned: vec![p(r"D:\projects")],
            favorites: Some(vec![p(r"C:\Users\u\Desktop")]),
            net_places_removed: vec![p(r"\\nas\old")],
            column_widths: ColumnWidths {
                name: Some(320),
                ..ColumnWidths::default()
            },
            menu_pin_owners: [("Edit".to_owned(), "verb:Edit".to_owned())].into(),
            ..Settings::default()
        };
        // 0.10: no Acrylic, no Shelf, and none of the fields 0.11 added.
        let v0_10 = Settings {
            material: Material::MicaAlt,
            hidden_sections: vec![SidebarSection::Network],
            search_default: crate::explorer::scope::Scope::default(),
            status_chip: true,
            taskbar_pins_id: None,
            ..v0_11.clone()
        };
        let mut file_0_10 = as_0_11_0_wrote(&v0_10);
        for added in ["search_default", "status_chip", "taskbar_pins_id"] {
            file_0_10.as_object_mut().unwrap().remove(added);
        }
        let file_0_11 = as_0_11_0_wrote(&v0_11);
        assert_eq!(file_0_11["material"], "mica");
        assert_eq!(file_0_11["backdrop"], "acrylic");

        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        for (file, expected) in [(file_0_10, v0_10), (file_0_11, v0_11)] {
            std::fs::write(&path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
            let loaded = load(&path).unwrap();
            assert_eq!(loaded, expected);
            assert_eq!(loaded.version, SETTINGS_VERSION);
            save(&path, &loaded).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                serde_json::from_slice::<Look010>(&bytes).is_ok(),
                "0.10 reads it"
            );
            let mut saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let version = saved.as_object_mut().unwrap().remove("version");
            assert_eq!(version, Some(SETTINGS_VERSION.into()));
            assert_eq!(saved, as_0_11_0_wrote(&expected));
            assert_eq!(load(&path), Some(loaded));
        }
    }

    /// The migrations run for a file below this version only; a file of this version or later
    /// is read as it is, and a later number is kept.
    #[test]
    fn migrations_run_only_for_older_files() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        let old = read(br#"{"open_external_in_tab": false, "menu_pin_owners": {"x": "-"}}"#);
        assert!(!old.single_window);
        assert_eq!(old.menu_pin_owners["x"], "");
        assert_eq!(old.version, SETTINGS_VERSION, "migrated to this version");
        let current = read(
            br#"{"version": 2, "open_external_in_tab": false, "menu_pin_owners": {"x": "-"}}"#,
        );
        assert!(current.single_window);
        assert_eq!(current.menu_pin_owners["x"], "-");
        assert!(current.other.is_empty(), "the old key is still dropped");
        assert_eq!(read(br#"{"version": 7}"#).version, 7);
        assert_eq!(
            Settings::default().version,
            SETTINGS_VERSION,
            "new settings"
        );
        assert_eq!(MIGRATIONS.len(), SETTINGS_VERSION as usize);
    }

    /// Version 2 to 3: the order dragged to in Settings by 0.13 becomes the layout that draws the
    /// menus as before, and stays for 0.13 to read; a file that has a layout keeps it (#1431).
    #[test]
    fn the_old_menu_order_becomes_the_layout() {
        let read = |json: &[u8]| parse_settings(json, Path::new("settings.json")).unwrap();
        let old = read(br#"{"version": 2, "menu_order": ["properties", "open"]}"#);
        assert_eq!(old.menu_order, ["properties", "open"]);
        assert_eq!(
            old.menu_layout,
            crate::menu_layout::from_old_order(&old.menu_order)
        );
        assert!(old.menu_layout.iter().any(|t| t == "properties"));
        assert!(
            read(br#"{"version": 2}"#).menu_layout.is_empty(),
            "the menus as built"
        );
        let new = read(br#"{"version": 3, "menu_order": ["properties"], "menu_layout": ["open"]}"#);
        assert_eq!(new.menu_layout, ["open"]);
        // "Compress" turned off took the extract rows with it; now they are two.
        let old = read(br#"{"version": 2, "menu_hidden": ["archive"]}"#);
        assert_eq!(old.menu_hidden, ["archive", "extract"]);
        let new = read(br#"{"version": 3, "menu_hidden": ["archive"]}"#);
        assert_eq!(new.menu_hidden, ["archive"]);
    }

    /// Thumbnails on network locations are on by default, and a file written while they were off
    /// has them on once; turning them off after that stays, in the file an older version reads
    /// and saves with the same version number (#1606).
    #[test]
    fn network_thumbnails_are_switched_on_once() {
        let read =
            |json: &str| parse_settings(json.as_bytes(), Path::new("settings.json")).unwrap();
        assert!(Settings::default().network_thumbnails);
        for old in [
            r#"{"network_thumbnails": false}"#,
            r#"{"version": 1, "network_thumbnails": false}"#,
            r#"{"version": 2, "network_thumbnails": false}"#,
            r#"{"version": 3, "network_thumbnails": false}"#,
        ] {
            let loaded = read(old);
            assert!(loaded.network_thumbnails, "{old}");
            assert_eq!(loaded.version, SETTINGS_VERSION, "{old}");
        }
        assert!(
            !read(r#"{"version": 4, "network_thumbnails": false}"#).network_thumbnails,
            "turned off since: stays off"
        );
        assert!(
            !read(r#"{"version": 9, "network_thumbnails": false}"#).network_thumbnails,
            "a later version's file is read as it is"
        );

        // Turned off by the user in a migrated file, and saved: read again, it is off.
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("settings.json");
        std::fs::write(&path, br#"{"version": 2, "network_thumbnails": false}"#).unwrap();
        let mut settings = load(&path).unwrap();
        assert!(settings.network_thumbnails);
        settings.network_thumbnails = false;
        save(&path, &settings).unwrap();
        let again = load(&path).unwrap();
        assert!(!again.network_thumbnails);
        // What an older version reads: the same switch, and a number it keeps (it takes a higher
        // one as it is), so it never runs this step.
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["network_thumbnails"], false);
        assert!(saved["version"].as_u64().unwrap() >= 4);
    }

    /// #2542: a file of 0.14.1 or before with folders opening in Arke and "Keep running" off has it
    /// on, which they need since 0.14.2; one 0.14.2 wrote, where the user may have turned it off
    /// knowing that, stays as it is (#2233).
    #[test]
    fn folders_still_open_in_arke_after_an_update() {
        let read =
            |json: &str| parse_settings(json.as_bytes(), Path::new("settings.json")).unwrap();
        let old = read(
            r#"{"version": 4, "recent": [], "open_folders_in_arke": true, "keep_running": false}"#,
        );
        assert!(old.keep_running && old.folders_open_in_arke());
        let since = read(r#"{"version": 4, "open_folders_in_arke": true, "keep_running": false}"#);
        assert!(!since.keep_running && since.open_folders_in_arke);
        let unused = read(r#"{"version": 4, "recent": [], "keep_running": false}"#);
        assert!(!unused.keep_running, "nothing needs it");
    }

    /// Names saved under the path keys of version 1 (a drive root as `z:`, a `\\?\` path, letter
    /// case) are found after loading, and a drive root stays `z:` so older versions still find it;
    /// a file already at version 2 is read as it is.
    #[cfg(windows)]
    #[test]
    fn path_keyed_maps_are_keyed_again() {
        let read =
            |json: &str| parse_settings(json.as_bytes(), Path::new("settings.json")).unwrap();
        let old = read(
            r#"{
                "version": 1,
                "place_names": {
                    "z:": "Media",
                    "\\\\?\\z:": "Media (verbatim)",
                    "\\\\?\\c:\\users\\me\\nas": "Verbatim",
                    "\\\\?\\unc\\nas\\docs": "Docs (verbatim)",
                    "\\\\nas\\docs": "Docs",
                    "sftp://nas/Home": "Home"
                },
                "favorite_names": {"C:\\Work": "Work"},
                "pinned": ["D:", "C:\\Work"],
                "search_excluded": ["e:"]
            }"#,
        );
        assert_eq!(old.version, SETTINGS_VERSION);
        assert_eq!(old.place_name(Path::new(r"Z:\")), Some("Media"));
        assert_eq!(
            old.place_names["z:"], "Media",
            "a renamed drive keeps the key older versions look up"
        );
        assert!(!old.place_names.contains_key(r"z:\"));
        assert_eq!(
            old.place_name(Path::new(r"C:\Users\Me\NAS")),
            Some("Verbatim")
        );
        assert_eq!(
            old.place_name(Path::new(r"\\NAS\Docs\")),
            Some("Docs"),
            "the key a lookup found before wins"
        );
        assert_eq!(old.place_name(Path::new("sftp://nas/Home")), Some("Home"));
        assert_eq!(old.place_name(Path::new("sftp://nas/home")), None);
        assert_eq!(old.place_names.len(), 4);
        assert_eq!(old.favorite_name(Path::new(r"c:\work\")), Some("Work"));
        assert_eq!(
            old.pinned,
            [PathBuf::from(r"D:\"), PathBuf::from(r"C:\Work")]
        );
        assert_eq!(old.search_excluded, [PathBuf::from(r"e:\")]);

        let current = read(
            r#"{"version": 2, "place_names": {"z:": "Media", "Y:/": "Mixed"}, "pinned": ["D:"]}"#,
        );
        assert_eq!(
            current.place_names["z:"], "Media",
            "a version 2 file keeps a drive root under `z:`, the old key"
        );
        assert_eq!(current.place_name(Path::new(r"Z:\")), Some("Media"));
        assert_eq!(current.place_names["Y:/"], "Mixed", "not migrated again");
        assert_eq!(current.pinned, [PathBuf::from("D:")]);

        // Renaming a drive now writes the old key too.
        let mut renamed = Settings::default();
        renamed.rename_place(Path::new(r"X:\"), "Backup", "");
        assert_eq!(renamed.place_names["x:"], "Backup");
    }

    /// A backup exported from a later version's settings keeps its unknown keys and version
    /// through export and import; Acrylic survives a backup too.
    #[test]
    fn a_backup_of_a_later_versions_settings_keeps_its_unknown_keys() {
        let future = parse_settings(FUTURE.as_bytes(), Path::new("settings.json")).unwrap();
        let bytes = export_json(&future).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["future_switch"], true);
        assert_eq!(value["future_look"], future_keys()["future_look"]);
        assert_eq!(value["version"], 99);
        assert!(value.get(EXPORT_MARK).is_some());

        let back = parse_export(&bytes).unwrap();
        assert_eq!(back.other, future_keys(), "without the export marker");
        assert_eq!(back.version, 99);
        assert!(back.show_hidden && back.density == Density::Compact);
        let applied = Settings::default().imported(back);
        assert_eq!(applied.other, future_keys());
        assert_eq!(applied.version, 99);

        let acrylic = Settings {
            material: Material::Acrylic,
            ..Settings::default()
        };
        let back = parse_export(&export_json(&acrylic).unwrap()).unwrap();
        assert_eq!(back.material, Material::Acrylic);
        assert!(back.other.is_empty());
    }

    /// Reads `json` as a settings object, the way the file is read.
    fn from<T: serde::de::DeserializeOwned>(json: serde_json::Value) -> T {
        serde_json::from_value(json).unwrap()
    }

    /// A session built from the tabs on screen keeps the unknown keys of the session it replaces:
    /// its own, each tab's (found by its folders, wherever it moved), and its workspace's.
    #[test]
    fn a_rebuilt_session_keeps_the_saved_unknown_keys() {
        let saved: Session = from(serde_json::json!({
            "tabs": [
                {"panes": ["C:\\a"], "color": "red"},
                {"panes": ["C:\\b"], "group": 2},
            ],
            "active": 0,
            "workspace": {"name": "Work", "tabs": [0], "icon": "star"},
            "layout": "grid",
        }));
        let mut rebuilt: Session = from(serde_json::json!({
            "tabs": [
                {"panes": ["C:\\b"]},
                {"panes": ["C:\\c"]},
                {"panes": ["C:\\a"], "color": "blue"},
            ],
            "active": 1,
            "workspace": {"name": "Work", "tabs": [2]},
        }));
        rebuilt.keep_unknown_keys_of(&saved);
        assert_eq!(rebuilt.other["layout"], "grid");
        assert_eq!(rebuilt.tabs[0].other["group"], 2);
        assert!(rebuilt.tabs[1].other.is_empty());
        // A key the rebuilt tab has is its own.
        assert_eq!(rebuilt.tabs[2].other["color"], "blue");
        assert_eq!(rebuilt.workspace.unwrap().other["icon"], "star");
    }

    /// Two tabs on the same folder each take one saved tab's keys, and a workspace that was
    /// renamed takes none.
    #[test]
    fn saved_keys_go_to_one_tab_each_and_not_to_another_workspace() {
        let saved: Session = from(serde_json::json!({
            "tabs": [{"panes": ["C:\\a"], "n": 1}, {"panes": ["C:\\a"], "n": 2}],
            "active": 0,
            "workspace": {"name": "Old", "tabs": [0], "icon": "star"},
        }));
        let mut rebuilt: Session = from(serde_json::json!({
            "tabs": [{"panes": ["C:\\a"]}, {"panes": ["C:\\a"]}, {"panes": ["C:\\a"]}],
            "active": 0,
            "workspace": {"name": "New", "tabs": [0]},
        }));
        rebuilt.keep_unknown_keys_of(&saved);
        assert_eq!(rebuilt.tabs[0].other["n"], 1);
        assert_eq!(rebuilt.tabs[1].other["n"], 2);
        assert!(rebuilt.tabs[2].other.is_empty());
        assert!(rebuilt.workspace.unwrap().other.is_empty());
    }

    /// Each open window keeps the keys of the saved window that shares a tab with it: the
    /// window's own (kept in its session's map) and its place's.
    #[test]
    fn open_windows_keep_the_keys_of_the_saved_window_they_share_a_tab_with() {
        let saved: Vec<SessionWindow> = from(serde_json::json!([
            {
                "tabs": [{"panes": ["C:\\a"]}], "active": 0, "monitor": "left",
                "place": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0, "snapped": true},
            },
            {
                "tabs": [{"panes": ["C:\\b"], "color": "red"}], "active": 0, "monitor": "right",
                "place": {"x": 900.0, "y": 0.0, "width": 800.0, "height": 600.0, "snapped": false},
            },
        ]));
        let mut open: Vec<SessionWindow> = from(serde_json::json!([
            {
                "tabs": [{"panes": ["C:\\c"]}, {"panes": ["C:\\b"]}], "active": 0,
                "place": {"x": 10.0, "y": 0.0, "width": 800.0, "height": 600.0},
            },
            {"tabs": [{"panes": ["C:\\d"]}], "active": 0},
        ]));
        SessionWindow::keep_unknown_keys_of(&mut open, &saved);
        assert_eq!(open[0].session.other["monitor"], "right");
        assert_eq!(open[0].session.tabs[1].other["color"], "red");
        let place = open[0].place.as_ref().unwrap();
        assert_eq!(
            (place.x, &place.other["snapped"]),
            (10.0, &serde_json::json!(false))
        );
        assert!(open[1].session.other.is_empty());
    }

    /// A drive's table time learned anew keeps the keys the saved one had.
    #[test]
    fn a_learned_table_time_keeps_the_saved_unknown_keys() {
        let mut times = std::collections::BTreeMap::from([(
            "C:\\".to_owned(),
            from::<TableTime>(serde_json::json!({"ms": 50, "done": false, "disk": "ssd"})),
        )]);
        let took: TableTime = from(serde_json::json!({"ms": 40, "done": true}));
        TableTime::learn(&mut times, "C:\\".to_owned(), took);
        assert_eq!(times["C:\\"].ms, 40);
        assert_eq!(times["C:\\"].other["disk"], "ssd");
    }

    /// Signing in to a saved remote place again keeps the keys it was saved with.
    #[test]
    fn a_remote_place_saved_again_keeps_its_unknown_keys() {
        let mut settings = Settings {
            remote_places: vec![
                from(serde_json::json!({"url": "sftp://me@a/", "label": "A"})),
                from(serde_json::json!({"url": "sftp://me@b/", "port_knock": [1, 2]})),
            ],
            ..Settings::default()
        };
        settings.save_remote_place(from(serde_json::json!({"url": "sftp://me@b/"})));
        let urls: Vec<_> = settings
            .remote_places
            .iter()
            .map(|p| p.url.clone())
            .collect();
        assert_eq!(
            urls,
            [PathBuf::from("sftp://me@b/"), PathBuf::from("sftp://me@a/")]
        );
        assert_eq!(
            settings.remote_places[0].other["port_knock"],
            serde_json::json!([1, 2])
        );
        assert_eq!(settings.remote_places[1].other["label"], "A");
    }
}
