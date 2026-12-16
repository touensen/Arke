//! User settings: pins, favorite tiles, recent folders, tab layout, density, and the Settings page toggles.
//!
//! Stored in `%APPDATA%\Arke\settings.json`, never the registry. Reads and writes happen on background
//! threads. Startup renders with defaults and updates once the file is read. Writes are debounced to
//! coalesce bursts, and go to a temp file that is then renamed so a crash cannot leave a broken file.
//!
//! One app-wide copy (`Global`) shared by all windows.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::sort::{SortColumn, SortSpec};
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task};
use serde::{Deserialize, Serialize};

use crate::explorer::{IconSize, ViewMode};

mod read;

/// Debounce for coalescing consecutive changes into one write.
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How long startup waits for the settings file (read in the background, usually 1-2 ms). If it arrives
/// in time the first window opens with the saved size, tabs and language; otherwise defaults are used
/// and the file is applied when it arrives (e.g. %APPDATA% on a slow network).
const STARTUP_WAIT: Duration = Duration::from_millis(60);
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

/// Drop target for a dragged pin: an index in the tiles or the list (past the end means last).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinSlot {
    Tile(usize),
    List(usize),
}

/// A favorite taken off ([`Settings::take_favorite`]): what Undo puts back.
pub(crate) struct RemovedFavorite {
    path: PathBuf,
    /// Its slot on the tiles or in the list.
    slot: PinSlot,
    /// The name the user gave it (#259), which removing forgets.
    name: Option<String>,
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
    /// Added in 0.11; 0.10 skips the name (`known_sections`) and shows the Shelf.
    Shelf,
    /// The Recycle Bin's row, a section of its own since 0.13 (#1026): hidden while it isn't
    /// pinned (`Settings::recycle_pinned`), never stored in `hidden_sections`.
    RecycleBin,
}

/// Reads the collapsed sections, skipping names this version doesn't know (a section added later):
/// one unknown name must not fail the whole file, which would fall back to the defaults.
fn known_sections<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SidebarSection>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let mut out: Vec<SidebarSection> = Vec::new();
    for section in raw
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
    {
        if !out.contains(&section) {
            out.push(section);
        }
    }
    Ok(out)
}

/// Reads a list of keys (the arranged regions' orders and hidden items, `layout.rs`): anything
/// but a list of strings is left out, with a warning, instead of failing the whole file, which
/// would fall back to the defaults. Keys this version doesn't know are kept here and skipped
/// where they are used.
fn string_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let raw = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(values) = raw else {
        log::warn!("settings: a list of keys is {raw}; using an empty one");
        return Ok(Vec::new());
    };
    Ok(values
        .into_iter()
        .filter_map(|v| match v {
            serde_json::Value::String(key) => Some(key),
            _ => None,
        })
        .collect())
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

    fields!(page, expanded);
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

/// Background of the dark theme: near-black (since 0.5) or the gray of Arke 0.4 and earlier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DarkShade {
    #[default]
    Black,
    Gray,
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
    /// Settings or the Recycle Bin was this tab's page, so the tab comes back as that page (#598).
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
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// A page other than Home that a saved tab was showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionPage {
    Settings,
    Recycle,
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
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were, as [`Settings::other`] is. In a [`SessionWindow`] these are the window's own unknown
    /// keys too, since the session is flattened into it.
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
}

impl SessionWindow {
    /// The folder its first tab opens on; `None` for a window with nothing to restore.
    pub(crate) fn first_folder(&self) -> Option<&PathBuf> {
        self.session.tabs.first().and_then(|t| t.panes.first())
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
    pub(crate) location: Option<u16>,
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
            Col::Location => self.location,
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
            Col::Location => &mut self.location,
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

/// UI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Language {
    #[default]
    System,
    ZhTw,
    ZhCn,
    En,
    Ja,
    De,
    Es,
    PtBr,
    Ru,
    Fr,
    Ko,
    Th,
}

impl Language {
    /// Locale for this option. `ARKE_LANG` always wins (tests, debugging).
    pub(crate) fn locale(self) -> String {
        if std::env::var_os("ARKE_LANG").is_some() {
            return crate::platform::sys::ui_locale();
        }
        match self {
            Self::System => crate::platform::sys::ui_locale(),
            Self::ZhTw => "zh-TW".into(),
            Self::ZhCn => "zh-CN".into(),
            Self::En => "en".into(),
            Self::Ja => "ja".into(),
            Self::De => "de".into(),
            Self::Es => "es".into(),
            Self::PtBr => "pt-BR".into(),
            Self::Ru => "ru".into(),
            Self::Fr => "fr".into(),
            Self::Ko => "ko".into(),
            Self::Th => "th".into(),
        }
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
    /// Pinned folders that do not fit on the tiles: the list under the tiles, in user order.
    pub(crate) pinned: Vec<PathBuf>,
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
    /// Recent folders, newest first (for Ctrl+T).
    pub(crate) recent: Vec<PathBuf>,
    pub(crate) tab_layout: TabLayout,
    /// Where the tab strip is drawn with the tabs on top (layout edit mode).
    pub(crate) tab_strip_place: TabStripPlace,
    /// Opening a folder in a new tab switches to a tab already showing it instead.
    pub(crate) one_tab_per_folder: bool,
    /// What Ctrl+T does (#90).
    pub(crate) new_tab: NewTabAction,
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
    /// Recently opened network shares (`\\server\share`), newest first (sidebar Network section).
    pub(crate) net_places: Vec<PathBuf>,
    /// Shares the user took out of the Network list: opening one no longer puts it back.
    pub(crate) net_places_removed: Vec<PathBuf>,
    /// Saved SFTP and WebDAV locations (sidebar Network section). Never holds a password: those
    /// stay in Windows Credential Manager.
    pub(crate) remote_places: Vec<RemotePlace>,
    /// Origins (`http://user@host:port`) the user allowed to sign in over plain http, where the
    /// password crosses the network unencrypted. Per location and per user, never per network.
    pub(crate) insecure_http: Vec<String>,
    /// By location (origin, as [`Self::insecure_http`]), the other servers (`https://host:port`)
    /// the user allowed its requests to be sent on to, without the sign-in (#381, #1404).
    pub(crate) dav_redirects: std::collections::BTreeMap<String, Vec<String>>,
    /// Names the user gave mapped drives, network places and saved remote locations, shown
    /// instead of the default ones (`place_names.rs`). Windows' own labels are never changed.
    pub(crate) place_names: crate::place_names::Names,
    /// Names the user gave favorites (#259), shown on their tile or row in the sidebar only.
    pub(crate) favorite_names: crate::place_names::Names,
    pub(crate) theme: ThemeMode,
    /// Background of the dark theme.
    pub(crate) dark_shade: DarkShade,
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
    /// The sidebar's sections in the order arranged (`layout.rs` keys: `home`, `favorites`,
    /// `this_pc`, `network`, `tabs`), empty for the built-in order. Unknown keys are skipped and a
    /// section it doesn't name keeps its built-in place, as in [`Settings::menu_order`].
    pub(crate) sidebar_order: Vec<String>,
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
    /// Show file extensions. When off the list shows only the stem; rename still edits the full name.
    pub(crate) show_extensions: bool,
    /// Thumbnails for images in grid view; type icons when off.
    pub(crate) show_thumbnails: bool,
    /// Thumbnails on network locations too. Reads images from the server, off by default.
    pub(crate) network_thumbnails: bool,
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
    /// Selection checkboxes to the left of items.
    pub(crate) show_checkboxes: bool,
    /// The item count and the selection's summary in a thin status row under the list (#528).
    /// On by default; files from before it load with it on.
    pub(crate) status_chip: bool,
    /// Group rows in details view by the sort column.
    pub(crate) group_rows: bool,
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
    /// Extension, Attributes (R/H/S/A), Link target and Dimensions columns, hidden by default.
    pub(crate) show_extension: bool,
    pub(crate) show_attributes: bool,
    pub(crate) show_link_target: bool,
    pub(crate) show_dimensions: bool,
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
    /// Arke context menu entries turned off (keys from `workspace/menuprefs.rs`).
    pub(crate) menu_hidden: Vec<String>,
    /// Arke context menu entries in the order dragged to in Settings › Context menu (keys from
    /// `menu_order::DEFAULT`), empty for the built-in order. Unknown keys are ignored and missing
    /// entries keep their built-in place, so files from other versions still load (#263).
    pub(crate) menu_order: Vec<String>,
    /// Windows commands pinned to the main menu from "More options" (`explorer_menu::pin_key` keys, in pin order).
    pub(crate) menu_pinned: Vec<String>,
    /// Where each pinned command comes from, learned from the menus seen
    /// (`shell::MenuHandler::owner`): an extension's class id, `verb:<verb>` for a
    /// registry command, `command:{CLSID}` for a packaged app's, `-` for none of those (left to
    /// the whole Windows menu). Empty: learned by an older version, learned again. Lets a pinned
    /// command show before the whole Windows menu is read (#129, #278).
    pub(crate) menu_pin_owners: std::collections::BTreeMap<String, String>,
    /// Packaged apps' pinned commands (`command:{CLSID}` owners): the item kinds they are for,
    /// from the app's manifest and the menus they were seen in (`item_kind` in
    /// `platform/src/windows/menu_parts.rs`).
    pub(crate) menu_pin_types: std::collections::BTreeMap<String, Vec<String>>,
    /// Extensions' pinned commands, by pin key: the item kinds (`item_kind` in
    /// `platform/src/windows/menu_parts.rs`) the extension showed them for when last read. An
    /// extension decides for itself whether it adds an item, so its row is drawn ahead only where
    /// it showed last time (#278).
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
    /// The tabs of the window used last (the first of `session_windows`), which versions before
    /// 0.7 read as the whole last session.
    pub(crate) session: Session,
    /// Every window open when Arke last quit, the one used last first, for "New windows open to:
    /// Last tabs" (`session.rs`).
    pub(crate) session_windows: Vec<SessionWindow>,
    /// Last window position and size.
    pub(crate) window: Option<WindowPlace>,
    /// Last position and size of the Properties window.
    pub(crate) properties_window: Option<PropertiesPlace>,
    /// Keys this version doesn't know, such as a later version's settings: kept and written back
    /// as they were, so those settings survive going back to this version and forward again.
    /// Never holds [`HANDLED_KEYS`].
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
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
            recent: Vec::new(),
            tab_layout: TabLayout::default(),
            tab_strip_place: TabStripPlace::default(),
            one_tab_per_folder: true,
            new_tab: NewTabAction::default(),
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
            search_skip_build_dirs: false,
            search_history: true,
            remember_folders: true,
            remember_commands: true,
            home_recent_files: true,
            net_places: Vec::new(),
            net_places_removed: Vec::new(),
            remote_places: Vec::new(),
            insecure_http: Vec::new(),
            dav_redirects: std::collections::BTreeMap::new(),
            place_names: crate::place_names::Names::new(),
            favorite_names: crate::place_names::Names::new(),
            favorite_files: Vec::new(),
            theme: ThemeMode::default(),
            accent: Accent::default(),
            tint: Tint::default(),
            material: Material::default(),
            dark_shade: DarkShade::default(),
            sidebar_collapsed: false,
            sidebar_peek: false,
            sidebar_follow: false,
            collapsed_sections: Vec::new(),
            hidden_sections: Vec::new(),
            hidden_places: Vec::new(),
            sidebar_order: Vec::new(),
            pane_bar_order: Vec::new(),
            pane_bar_hidden: Vec::new(),
            nav_hidden: Vec::new(),
            nav_sidebar_top: Vec::new(),
            nav_pane_bar: Vec::new(),
            layout_tip_seen: false,
            font: String::new(),
            background_image: None,
            background_opacity: 20,
            ui_scale: 100,
            sidebar_width: 0.,
            sidebar_split: 0.,
            show_hidden: false,
            start_location: StartLocation::default(),
            show_extensions: true,
            show_thumbnails: true,
            network_thumbnails: false,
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
            full_dates: false,
            show_modified: true,
            show_created: false,
            column_widths: ColumnWidths::default(),
            preview_width: None,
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
            column_order: Vec::new(),
            decimal_sizes: false,
            kb_sizes: false,
            tray_icon: true,
            menu_hidden: Vec::new(),
            menu_order: Vec::new(),
            menu_pinned: Vec::new(),
            menu_pin_owners: std::collections::BTreeMap::new(),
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
            details_tree: false,
            autostart: false,
            start_menu: false,
            start_menu_offered: false,
            onboarding_done: false,
            onboarding_offered: false,
            session: Session::default(),
            session_windows: Vec::new(),
            window: None,
            properties_window: None,
            other: serde_json::Map::new(),
        }
    }
}

/// Max entries in the sidebar Network section.
const NET_PLACES_MAX: usize = 6;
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

    pub(crate) fn remember(&mut self, path: &Path) {
        if !self.remember_folders || self.recent.first().map(PathBuf::as_path) == Some(path) {
            return;
        }
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(RECENT_MAX);
    }

    /// Records the share root of a network location that was opened. Only real SMB servers: WSL
    /// distros and localhost already have their own place under This PC.
    pub(crate) fn remember_share(&mut self, path: &Path) {
        if !self.remember_folders || arke_core::net::server_of(path).is_none() {
            return;
        }
        let Some(share) = arke_core::net::share_root(path) else {
            return;
        };
        if self.net_places.first() == Some(&share)
            || self
                .net_places_removed
                .iter()
                .any(|p| arke_core::path::same(p, &share))
        {
            return;
        }
        self.net_places
            .retain(|p| !arke_core::path::same(p, &share));
        self.net_places.insert(0, share);
        self.net_places.truncate(NET_PLACES_MAX);
    }

    /// Drops the copies of a share a file saved by 0.11.1 holds (the same share in another letter
    /// case or with a trailing separator), keeping the newest, and the ones the user removed.
    fn dedupe_net_places(&mut self) {
        let removed = &self.net_places_removed;
        let mut seen = std::collections::HashSet::new();
        self.net_places.retain(|p| {
            let key = arke_core::path::key(p);
            !removed.iter().any(|r| arke_core::path::key(r) == key) && seen.insert(key)
        });
    }

    /// A share typed in the path bar: no longer removed, so opening it lists it again. Only
    /// visits by other ways (a link, history) leave a removed share out.
    pub(crate) fn unforget_share(&mut self, path: &Path) {
        if let Some(share) = arke_core::net::share_root(path) {
            self.net_places_removed
                .retain(|p| !arke_core::path::same(p, &share));
        }
    }

    /// Takes a share out of the Network list for good: visiting it later does not add it again,
    /// unless it is typed in the path bar (`unforget_share`).
    pub(crate) fn forget_share(&mut self, share: &Path) {
        self.net_places.retain(|p| !arke_core::path::same(p, share));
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

    /// Where a favorite moved to place `to` of [`Self::home_favorites`] goes.
    pub(crate) fn home_slot(&self, to: usize) -> PinSlot {
        if !self.favorites_in_list() {
            return PinSlot::Tile(to);
        }
        let mut folders =
            (0..self.pinned.len()).filter(|&ix| !self.is_favorite_file(&self.pinned[ix]));
        PinSlot::List(folders.nth(to).unwrap_or(self.pinned.len()))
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
            self.pinned.push(path.to_path_buf());
            return PinPlace::AsList;
        }
        let mut tiles = self.tiles(places);
        if tiles.len() < FAVORITES_MAX {
            tiles.push(path.to_path_buf());
            self.favorites = Some(tiles);
            PinPlace::Tiles
        } else {
            self.pinned.push(path.to_path_buf());
            PinPlace::List
        }
    }

    /// Drags a pinned folder to `slot`: reorders within an area, moves across areas.
    /// Dropping a list entry on full tiles swaps it with that tile (the displaced tile takes its list slot).
    pub(crate) fn place_pin(&mut self, path: &Path, slot: PinSlot, places: &[crate::shell::Place]) {
        // A file stays in the list (#348).
        if matches!(slot, PinSlot::Tile(_)) && self.is_favorite_file(path) {
            return;
        }
        let mut tiles = self.tiles(places);
        let mut list = self.pinned.clone();
        let in_tiles = tiles.iter().position(|p| p == path);
        let in_list = list.iter().position(|p| p == path);
        match (slot, in_tiles, in_list) {
            (PinSlot::Tile(to), Some(from), _) => {
                let moved = tiles.remove(from);
                tiles.insert(to.min(tiles.len()), moved);
            }
            (PinSlot::Tile(to), None, Some(from)) => {
                let moved = list.remove(from);
                if tiles.len() >= FAVORITES_MAX {
                    let to = to.min(tiles.len() - 1);
                    let bumped = std::mem::replace(&mut tiles[to], moved);
                    list.insert(from, bumped);
                } else {
                    tiles.insert(to.min(tiles.len()), moved);
                }
            }
            (PinSlot::List(to), _, Some(from)) => {
                let moved = list.remove(from);
                list.insert(to.min(list.len()), moved);
            }
            (PinSlot::List(to), Some(from), None) => {
                let moved = tiles.remove(from);
                list.insert(to.min(list.len()), moved);
            }
            // Unpinned folders cannot be added by dragging.
            _ => return,
        }
        self.favorites = Some(tiles);
        self.pinned = list;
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
            && let Some(at) = self.pinned.iter().position(|p| p == path)
        {
            return PinSlot::List(at);
        }
        let mut tiles = self.tiles(places);
        let mut list = self.pinned.clone();
        // Takes the folder out of `items`; `at` counted with it still there.
        let take = |items: &mut Vec<PathBuf>, at: usize| -> usize {
            match items.iter().position(|p| p == path) {
                Some(from) => {
                    items.remove(from);
                    if from < at { at - 1 } else { at }
                }
                None => at,
            }
        };
        let landed = match slot {
            PinSlot::Tile(at) => {
                let at = take(&mut tiles, at).min(tiles.len());
                list.retain(|p| p != path);
                tiles.insert(at, path.to_path_buf());
                if tiles.len() > FAVORITES_MAX
                    && let Some(last) = tiles.iter().rposition(|p| p != path)
                {
                    list.insert(0, tiles.remove(last));
                }
                PinSlot::Tile(tiles.iter().position(|p| p == path).unwrap_or(at))
            }
            PinSlot::List(at) => {
                let at = take(&mut list, at).min(list.len());
                tiles.retain(|p| p != path);
                list.insert(at, path.to_path_buf());
                PinSlot::List(at)
            }
        };
        self.favorites = Some(tiles);
        self.pinned = list;
        landed
    }

    /// Unpins, from the tiles or the list. The name the user gave it goes with it.
    pub(crate) fn unpin(&mut self, path: &Path, places: &[crate::shell::Place]) {
        let tiles = self.tiles(places);
        if tiles.iter().any(|p| p == path) {
            self.favorites = Some(tiles.into_iter().filter(|p| p != path).collect());
        }
        self.pinned.retain(|p| p != path);
        self.favorite_files.retain(|p| p != path);
        self.favorite_names.remove(&crate::place_names::key(path));
    }

    /// [`Self::unpin`], returning what [`Self::put_back_favorite`] puts back. `None` when `path`
    /// isn't a favorite.
    pub(crate) fn take_favorite(
        &mut self,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> Option<RemovedFavorite> {
        let tile = self.tiles(places).iter().position(|p| p == path);
        let row = || self.pinned.iter().position(|p| p == path);
        let removed = RemovedFavorite {
            slot: tile
                .map(PinSlot::Tile)
                .or_else(|| row().map(PinSlot::List))?,
            path: path.to_path_buf(),
            name: self.favorite_name(path).map(str::to_owned),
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
        self.insert_pin(&removed.path, removed.slot, places);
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
        self.pinned.retain(|p| p != path);
        self.pinned.insert(0, path.to_path_buf());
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
        self.pinned.retain(|p| p != path);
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
    /// first of the list go back to the tiles, as many as they hold. Names and order are kept.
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
            let files = &self.favorite_files;
            self.pinned.retain(|p| {
                if room == 0 || files.contains(p) {
                    return true;
                }
                room -= 1;
                tiles.push(p.clone());
                false
            });
            self.favorites = Some(tiles);
        }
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
        self.pinned.push(path.to_path_buf());
        if !self.is_favorite_file(path) {
            self.favorite_files.push(path.to_path_buf());
        }
        PinPlace::AsList
    }

    /// Arke renamed items: the favorites that are one of them, or inside one, go on to the new
    /// path, in their place and with the names they were given. Where the new path is a favorite
    /// already (of an item long gone), one stays.
    pub(crate) fn follow_renames(&mut self, renames: &crate::workspace::Renames) {
        use crate::place_names::key;
        let mut names = Vec::new();
        let mut moved = false;
        let tiles = self.favorites.iter_mut().flatten();
        for path in tiles.chain(&mut self.pinned) {
            let Some(new) = renames.rebased(path) else {
                continue;
            };
            if let Some(name) = self.favorite_names.remove(&key(path)) {
                names.push((key(&new), name));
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
        let mut seen = std::collections::HashSet::new();
        if let Some(tiles) = &mut self.favorites {
            tiles.retain(|path| seen.insert(key(path)));
        }
        self.pinned.retain(|path| seen.insert(key(path)));
    }
}

pub(crate) struct SettingsStore {
    pub(crate) settings: Settings,
    /// The settings file has been read; defaults are used until then.
    pub(crate) loaded: bool,
    /// Last folder before the previous exit (first recent entry at load time), for "Open at last location".
    pub(crate) last_session_folder: Option<PathBuf>,
    /// There was no settings file at startup: Arke runs for the first time with this profile.
    pub(crate) first_run: bool,
    path: Option<PathBuf>,
    save_task: Option<Task<()>>,
    /// Changes made so far; each write says which change it holds (see [`save_change`]).
    changes: u64,
    /// The newest change written to the file so far (see [`save_change`]).
    written: Arc<parking_lot::Mutex<u64>>,
    _quit: Option<Subscription>,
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
            let (tx, rx) = flume::bounded::<(Settings, bool)>(1);
            let spawned = std::thread::Builder::new()
                .name("settings-load".into())
                .spawn(move || {
                    // No file (first run) still has to report "loaded" with defaults, otherwise nothing is saved until the next launch.
                    let _ = tx.send(read_at_start(&path));
                });
            if spawned.is_ok() {
                // Wait briefly. The UI thread does not touch the file, it only waits for the background result.
                if let Ok((loaded, first_run)) = rx.recv_timeout(STARTUP_WAIT) {
                    store.update(cx, |store, cx| {
                        store.first_run = first_run;
                        store.merge_loaded(loaded, cx);
                    });
                    return store;
                }
                let weak = store.downgrade();
                cx.spawn(async move |cx| {
                    if let Ok((loaded, first_run)) = rx.recv_async().await {
                        let _ = weak.update(cx, |store, cx| {
                            store.first_run = first_run;
                            store.merge_loaded(loaded, cx);
                        });
                    }
                })
                .detach();
            }
        }
        store
    }

    /// The global settings on `path`, at the defaults until the file is read.
    fn unread(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|cx| Self {
            settings: Settings::default(),
            loaded: false,
            last_session_folder: None,
            first_run: false,
            _quit: path
                .is_some()
                .then(|| cx.on_app_quit(Self::save_before_quit)),
            path,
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
        let loaded = load(path).unwrap_or_default();
        self.merge_loaded(loaded, cx);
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

    /// Applies the loaded file, keeping folders visited in the few milliseconds since startup, and
    /// writes it if that added any.
    fn merge_loaded(&mut self, mut loaded: Settings, cx: &mut Context<Self>) {
        self.loaded = true;
        self.last_session_folder = loaded.recent.first().cloned();
        let file = loaded.clone();
        // What this start found out about RedirectionGuard, written like any change.
        loaded.redirection_guard_by_policy =
            crate::platform::sys::remembered_redirection_policy(loaded.redirection_guard_by_policy);
        for path in self.settings.recent.iter().rev() {
            loaded.remember(path);
        }
        let merged = loaded != file;
        self.settings = loaded;
        cx.notify();
        if merged {
            self.schedule_save(cx);
        }
    }

    /// Pretends the settings file was read (tests use memory-only settings).
    #[cfg(test)]
    pub(crate) fn mark_loaded(&mut self, cx: &mut Context<Self>) {
        self.loaded = true;
        cx.notify();
    }

    /// Changes settings: applies now, writes the file in the background shortly after. Until the
    /// file is read only memory changes: a write then would replace the user's settings with the
    /// defaults (the folders visited meanwhile are kept by [`Self::merge_loaded`]).
    pub(crate) fn update(&mut self, f: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let before = self.settings.clone();
        f(&mut self.settings);
        if self.settings == before {
            return;
        }
        cx.notify();
        if self.loaded {
            self.schedule_save(cx);
        }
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

    /// Quitting (the notification area's Quit, the last window closing) within the write delay of
    /// a change, such as a window closed just before: write it now instead of losing it. Nothing
    /// before the file is read, which would write the defaults.
    fn save_before_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let pending = self
            .path
            .clone()
            .filter(|_| self.loaded && self.save_task.take().is_some())
            .map(|path| (path, self.settings.clone(), self.changes));
        let written = Arc::clone(&self.written);
        let background = cx.background_executor().clone();
        async move {
            if let Some((path, settings, change)) = pending {
                background
                    .spawn(async move { save_change(&path, &settings, change, &written) })
                    .await;
            }
        }
    }
}

/// Writes the settings as of change number `change`, unless a newer change is already written
/// (`written`): a write of an older one that finishes later is skipped, so the write at quit is
/// never overwritten by one that started before it.
fn save_change(path: &Path, settings: &Settings, change: u64, written: &parking_lot::Mutex<u64>) {
    let mut written = written.lock();
    if change <= *written {
        return;
    }
    match save(path, settings) {
        Ok(()) => *written = change,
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
    if !path.exists() {
        return true;
    }
    let Some(mut settings) = load(path) else {
        return false;
    };
    if !settings.open_folders_in_arke {
        return true;
    }
    settings.open_folders_in_arke = false;
    save(path, &settings).is_ok()
}

/// The "Win+E and the File Explorer icon open Arke too" switch, read straight from the settings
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

fn load(path: &Path) -> Option<Settings> {
    let bytes = std::fs::read(path).ok()?;
    parse_settings(&bytes, path)
}

/// Reads the settings file at startup, off the UI thread: the settings, and whether there was no
/// file (a first run). A file that is there but can't be read is not a first run: defaults are
/// used, as before, but the file is copied aside first ([`keep_unreadable`]), since the next change
/// saves the defaults over it. This runs once per start, so a start makes at most one copy.
fn read_at_start(path: &Path) -> (Settings, bool) {
    if let Some(settings) = load(path) {
        return (settings, false);
    }
    if !path.exists() {
        return (Settings::default(), true);
    }
    keep_unreadable(path);
    (Settings::default(), false)
}

/// Copies a settings file this version can't read (broken JSON, not an object, a field of a type
/// it doesn't expect) to `settings.json.unreadable-<unix seconds>` beside it: it holds the user's
/// settings, perhaps a later version's, and the defaults used instead are saved over it at the
/// next change. Returns where the copy went.
fn keep_unreadable(path: &Path) -> Option<PathBuf> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut name = path.file_name()?.to_os_string();
    name.push(format!(".unreadable-{secs}"));
    let copy = path.with_file_name(name);
    match std::fs::copy(path, &copy) {
        Ok(_) => {
            log::warn!(
                "settings file {} can't be read, using defaults; it was copied to {}",
                path.display(),
                copy.display()
            );
            Some(copy)
        }
        Err(err) => {
            log::error!(
                "settings file {} can't be read, using defaults; copying it to {} failed: {err}",
                path.display(),
                copy.display()
            );
            None
        }
    }
}

/// Parses the settings file. Strips a leading BOM first: Notepad and PowerShell add one for UTF-8 and
/// serde_json rejects it, which would fall back to defaults and overwrite the user's settings on next save.
fn parse_settings(bytes: &[u8], path: &Path) -> Option<Settings> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match decode(bytes) {
        Ok(settings) => Some(settings),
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
const SETTINGS_VERSION: u32 = 2;

/// The migrations, in order: `MIGRATIONS[n]` brings a version-n file to version n + 1. Each gets
/// the file's bytes (without a BOM) for keys that are no longer fields.
const MIGRATIONS: [fn(&mut Settings, &[u8]); SETTINGS_VERSION as usize] =
    [Settings::migrate_to_1, Settings::migrate_to_2];

/// Reads a settings file's contents (without a BOM): the fields, leniently, then the migrations
/// from the file's version up to this one. Shared by the settings file and imported backups.
fn decode(bytes: &[u8]) -> serde_json::Result<Settings> {
    let mut settings: Settings = serde_json::from_slice(bytes)?;
    // Not a migration: every version writes Acrylic this way, for 0.10's sake.
    settings.read_backdrop(bytes);
    settings.dedupe_net_places();
    let from = usize::try_from(settings.version).unwrap_or(usize::MAX);
    for migrate in MIGRATIONS.iter().skip(from) {
        migrate(&mut settings, bytes);
    }
    // A file from a later version (a higher number) loads as this version understands it and
    // keeps its number when saved here, so that version doesn't run its migrations again on
    // settings it already migrated (its own are kept in `other`). The fields this version knows
    // are written as it understands them: a later version's migration must not change what an
    // existing key means, only move it to a new key.
    settings.version = settings.version.max(SETTINGS_VERSION);
    Ok(settings)
}

fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut value = serde_json::to_value(settings).map_err(std::io::Error::other)?;
    downgrade_material(&mut value);
    let json = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json)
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
        // Older versions also remembered WSL paths as network shares.
        self.net_places
            .retain(|p| arke_core::net::server_of(p).is_some());
        self.migrate_session();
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

    /// Settings from before 0.7 kept one window's tabs (`session`) and the last placement: they
    /// become the one window of the last session.
    fn migrate_session(&mut self) {
        if self.session_windows.is_empty() && !self.session.tabs.is_empty() {
            self.session_windows = vec![SessionWindow {
                session: self.session.clone(),
                place: self.window.clone(),
            }];
        }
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
        self.hidden_sections.contains(&section)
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
    }

    /// The windows of the last session that have something to restore, the one used last first;
    /// at most [`RESTORED_WINDOWS_MAX`].
    pub(crate) fn last_windows(&self) -> Vec<SessionWindow> {
        self.session_windows
            .iter()
            .filter(|w| w.first_folder().is_some())
            .take(RESTORED_WINDOWS_MAX)
            .cloned()
            .collect()
    }

    /// The pinned tabs of the last session's windows, in order: they come back at every start,
    /// whatever the start location is, as in a browser (#298). A tab pinned in two windows on the
    /// same folders comes back once, and none of them reopens Home over its folder.
    pub(crate) fn last_pinned_tabs(&self) -> Session {
        let mut tabs: Vec<SessionTab> = Vec::new();
        for tab in self
            .last_windows()
            .iter()
            .flat_map(|w| w.session.tabs.iter())
            .filter(|t| t.pinned)
        {
            if !tabs.iter().any(|t| t.panes == tab.panes) {
                tabs.push(SessionTab {
                    home: false,
                    page: None,
                    ..tab.clone()
                });
            }
        }
        Session {
            tabs,
            active: 0,
            workspace: None,
            other: serde_json::Map::new(),
        }
    }

    /// Network locations global search actually indexes: user-added ones plus, when auto is on, network
    /// drives `drives` and recent shares, minus exclusions.
    pub(crate) fn searched_network(&self, drives: &[PathBuf]) -> Vec<PathBuf> {
        let mut out = self.search_network.clone();
        if self.search_network_auto {
            for p in drives.iter().chain(&self.net_places) {
                if !out.contains(p) {
                    out.push(p.clone());
                }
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

/// Marker in exported files so import only accepts Arke settings, not arbitrary JSON.
const EXPORT_MARK: &str = "arke_settings_export";

impl Settings {
    /// Strips per-machine, per-session state for export (tabs, window placement, recent folders).
    fn for_export(&self) -> Self {
        let mut out = self.clone();
        out.session = Session::default();
        out.session_windows.clear();
        out.window = None;
        out.recent.clear();
        out.redirection_guard_by_policy = false;
        out.taskbar_pins_id = None;
        out
    }

    /// Applies imported settings while keeping this machine's tabs, window placement and recent folders.
    pub(crate) fn imported(&self, mut from: Self) -> Self {
        from.session.clone_from(&self.session);
        from.session_windows.clone_from(&self.session_windows);
        from.window.clone_from(&self.window);
        from.recent.clone_from(&self.recent);
        from.redirection_guard_by_policy = self.redirection_guard_by_policy;
        from.taskbar_pins_id.clone_from(&self.taskbar_pins_id);
        from
    }
}

/// Serializes settings for export (pure).
pub(crate) fn export_json(settings: &Settings) -> Result<Vec<u8>, BackupError> {
    let mut value = serde_json::to_value(settings.for_export()).map_err(BackupError::Serialize)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(EXPORT_MARK.into(), serde_json::Value::from(1));
    }
    downgrade_material(&mut value);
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

    /// Global search network locations: user-added plus, when auto is on, network drives and recent shares,
    /// minus exclusions, without duplicates.
    #[test]
    fn searched_network_merges_auto_and_exclusions() {
        let p = PathBuf::from;
        let mut s = Settings {
            search_network: vec![p(r"\\nas\manual")],
            net_places: vec![p(r"\\nas\recent"), p(r"\\nas\manual")],
            search_network_excluded: vec![p(r"\\nas\recent")],
            ..Settings::default()
        };
        assert_eq!(
            s.searched_network(&[p(r"X:\"), p(r"Y:\")]),
            [p(r"\\nas\manual"), p(r"X:\"), p(r"Y:\")]
        );
        s.search_network_auto = false;
        assert_eq!(s.searched_network(&[p(r"X:\")]), [p(r"\\nas\manual")]);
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
        s.remember(Path::new(r"C:\a"));
        assert_eq!(s.recent, [PathBuf::from(r"C:\a")]);
        s.remember_folders = false;
        s.remember(Path::new(r"C:\b"));
        s.remember_share(Path::new(r"\\nas\share\x"));
        assert_eq!(s.recent, [PathBuf::from(r"C:\a")], "nothing new while off");
        assert!(s.net_places.is_empty());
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
        let gray =
            parse_settings(br#"{"dark_shade": "gray"}"#, Path::new("settings.json")).unwrap();
        assert_eq!(gray.dark_shade, DarkShade::Gray);
    }

    /// Settings from before 0.7 kept one window's tabs and the last placement: they become the one
    /// window of the last session. A file with every window keeps them as they are.
    #[test]
    fn an_old_single_window_session_becomes_the_first_window() {
        let old = br#"{
            "session": {"tabs": [{"panes": ["C:\\a", "C:\\b"]}, {"panes": ["C:\\c"]}], "active": 1},
            "window": {"x": 10, "y": 20, "width": 900, "height": 700}
        }"#;
        let s = parse_settings(old, Path::new("settings.json")).unwrap();
        let windows = s.last_windows();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].session, s.session);
        assert_eq!(windows[0].session.active, 1);
        assert_eq!(windows[0].place, s.window);
        assert_eq!(windows[0].first_folder(), Some(&PathBuf::from(r"C:\a")));

        let tab = |path: &str| SessionTab {
            panes: vec![PathBuf::from(path)],
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            name: None,
            synced: false,
            home: false,
            page: None,
            expanded: Vec::new(),
            other: serde_json::Map::new(),
        };
        let window = |path: &str| SessionWindow {
            session: Session {
                tabs: vec![tab(path)],
                active: 0,
                workspace: None,
                other: serde_json::Map::new(),
            },
            place: None,
        };
        let new = Settings {
            session: window(r"C:\front").session,
            session_windows: vec![window(r"C:\front"), window(r"C:\behind")],
            ..Settings::default()
        };
        let bytes = serde_json::to_vec(&new).unwrap();
        let back = parse_settings(&bytes, Path::new("settings.json")).unwrap();
        assert_eq!(back.session_windows, new.session_windows);
        // Nothing to restore in an empty session.
        assert!(Settings::default().last_windows().is_empty());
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
        let written = parking_lot::Mutex::new(0);
        let with_recent = |p: &str| Settings {
            recent: vec![PathBuf::from(p)],
            ..Settings::default()
        };
        save_change(&path, &with_recent(r"C:\new"), 2, &written);
        save_change(&path, &with_recent(r"C:\old"), 1, &written);
        assert_eq!(load(&path).unwrap().recent, [PathBuf::from(r"C:\new")]);
        // The same change again is no newer either.
        save_change(&path, &with_recent(r"C:\again"), 2, &written);
        assert_eq!(load(&path).unwrap().recent, [PathBuf::from(r"C:\new")]);
        save_change(&path, &with_recent(r"C:\newer"), 3, &written);
        assert_eq!(load(&path).unwrap().recent, [PathBuf::from(r"C:\newer")]);
        assert_eq!(*written.lock(), 3);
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
        let mut mine = Settings {
            density: Density::Compact,
            show_hidden: true,
            recent: vec![PathBuf::from(r"C:\work")],
            ..Settings::default()
        };
        mine.session.tabs.push(SessionTab {
            panes: vec![PathBuf::from(r"C:\tab")],
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            name: None,
            synced: false,
            home: false,
            page: None,
            expanded: Vec::new(),
            other: serde_json::Map::new(),
        });
        mine.session_windows.push(SessionWindow {
            session: mine.session.clone(),
            place: None,
        });
        let bytes = export_json(&mine).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains(EXPORT_MARK));
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["recent"],
            serde_json::json!([]),
            "recent folders are not exported"
        );
        assert_eq!(
            value["session"]["tabs"],
            serde_json::json!([]),
            "tabs are not exported"
        );
        assert_eq!(value["session_windows"], serde_json::json!([]));
        let back = parse_export(&bytes).unwrap();
        assert_eq!(back.density, Density::Compact);
        assert!(back.show_hidden);
        assert!(back.session.tabs.is_empty() && back.recent.is_empty());

        let other = Settings {
            recent: vec![PathBuf::from(r"D:\other")],
            ..Settings::default()
        };
        let applied = other.imported(back);
        assert_eq!(applied.density, Density::Compact);
        assert_eq!(applied.recent, vec![PathBuf::from(r"D:\other")]);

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

    #[test]
    fn round_trips_and_tolerates_missing_fields() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.toggle_pin(Path::new(r"C:\a"), &[]);
        s.remember(Path::new(r"C:\b"));
        s.remember(Path::new(r"C:\c"));
        s.remember(Path::new(r"C:\b"));
        s.density = Density::Compact;
        save(&path, &s).unwrap();
        assert_eq!(load(&path), Some(s.clone()));
        assert_eq!(
            s.recent,
            [PathBuf::from(r"C:\b"), PathBuf::from(r"C:\c")],
            "most recent first, no duplicates"
        );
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
        // `--restore-explorer` flips only that switch in the file.
        std::fs::write(
            &path,
            br#"{"pinned":["D:\\x"],"open_folders_in_arke":true}"#,
        )
        .unwrap();
        assert!(turn_off_takeover(&path));
        let off = load(&path).unwrap();
        assert!(!off.open_folders_in_arke);
        assert_eq!(off.pinned, [PathBuf::from(r"D:\x")], "other settings stay");
        std::fs::write(&path, b"{ broken").unwrap();
        assert!(
            !turn_off_takeover(&path),
            "an unreadable file is left alone"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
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

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn a_removed_share_is_not_remembered_again() {
        let mut s = Settings::default();
        s.remember_share(Path::new(r"\\nas\docs\a"));
        s.forget_share(Path::new(r"\\nas\docs"));
        assert!(s.net_places.is_empty());
        s.remember_share(Path::new(r"\\NAS\Docs\b"));
        assert!(
            s.net_places.is_empty(),
            "visiting it does not bring it back"
        );
        s.forget_share(Path::new(r"\\nas\docs\"));
        assert_eq!(
            s.net_places_removed.len(),
            1,
            "removed once, whatever the spelling"
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn saved_copies_of_a_share_are_merged_on_load() {
        let json = r#"{"net_places": ["\\\\nas\\docs", "\\\\NAS\\Docs\\", "\\\\nas\\gone", "\\\\nas\\media"],
            "net_places_removed": ["\\\\NAS\\GONE"]}"#;
        let s = decode(json.as_bytes()).expect("settings decode");
        assert_eq!(
            s.net_places,
            [PathBuf::from(r"\\nas\docs"), PathBuf::from(r"\\nas\media")]
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn remembers_the_shares_of_network_folders() {
        let mut s = Settings::default();
        s.remember_share(Path::new(r"C:\Users"));
        s.remember_share(Path::new(r"\\?\C:\x"));
        s.remember_share(Path::new(r"\\wsl.localhost\Ubuntu\home"));
        s.remember_share(Path::new(r"\\wsl$\Ubuntu"));
        assert!(
            s.net_places.is_empty(),
            "local and WSL paths are not remembered"
        );
        s.remember_share(Path::new(r"\\nas\docs\2026\report"));
        s.remember_share(Path::new(r"\\nas\media"));
        s.remember_share(Path::new(r"\\NAS\DOCS\other"));
        assert_eq!(
            s.net_places,
            [PathBuf::from(r"\\NAS\DOCS"), PathBuf::from(r"\\nas\media")],
            "the share itself, case-insensitive, newest first"
        );
        for i in 0..10 {
            s.remember_share(Path::new(&format!(r"\\server{i}\share")));
        }
        assert_eq!(s.net_places.len(), NET_PLACES_MAX);
        assert!(s.net_places.contains(&PathBuf::from(r"\\server9\share")));
        s.forget_share(Path::new(r"\\server9\share"));
        assert!(!s.net_places.contains(&PathBuf::from(r"\\server9\share")));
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
        "session_windows": [
            {"tabs": [{"panes": ["C:\\a"], "page": "downloads", "color": "red"}], "active": 0, "place": null}
        ],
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
            session_windows: vec![SessionWindow {
                session: Session {
                    tabs: vec![SessionTab {
                        panes: vec![PathBuf::from(r"C:\a")],
                        active_pane: 0,
                        ratio: 0.5,
                        pinned: false,
                        name: None,
                        synced: false,
                        home: false,
                        page: None,
                        expanded: Vec::new(),
                        other: object(serde_json::json!({"color": "red"})),
                    }],
                    active: 0,
                    workspace: None,
                    other: serde_json::Map::new(),
                },
                place: None,
            }],
            // `material`, `theme`, `update_channel_choice` and `tint`: their defaults.
            other: future_keys(),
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
        assert_eq!(saved["session_windows"][0]["tabs"][0]["color"], "red");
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

    /// A later version's keys inside each nested object of the file: a session tab, the session
    /// and its saved workspace, a session window and its place, the window place, the Properties
    /// window's place, a remote place, the column widths, the column view widths and a drive's
    /// table time.
    const FUTURE_NESTED: &str = r#"{
        "show_hidden": true,
        "session": {
            "tabs": [{"panes": ["C:\\a"], "tab_color": "red"}],
            "active": 0,
            "workspace": {"name": "Work", "tabs": [0], "workspace_icon": "star"},
            "session_mark": 1
        },
        "session_windows": [
            {
                "tabs": [{"panes": ["C:\\b"], "tab_color": "blue"}],
                "active": 0,
                "place": {"x": 10, "y": 20, "width": 900, "height": 700, "monitor": "DISPLAY2"},
                "window_mark": {"a": [1, 2]}
            }
        ],
        "window": {"x": 10, "y": 20, "width": 900, "height": 700, "snapped": "left"},
        "properties_window": {"x": 5, "y": 6, "width": 500, "pane": "details"},
        "remote_places": [{"url": "sftp://a@nas", "port_knock": [1, 2, 3]}],
        "column_widths": {"name": 300, "rating": 80},
        "column_view_widths": {"parent": 200, "preview": 400},
        "mft_list": {"C:\\": {"ms": 900, "done": true, "method": "usn"}}
    }"#;

    /// Where each of [`FUTURE_NESTED`]'s unknown keys is (a JSON pointer).
    const FUTURE_NESTED_KEYS: [&str; 12] = [
        "/session/tabs/0/tab_color",
        "/session/workspace/workspace_icon",
        "/session/session_mark",
        "/session_windows/0/tabs/0/tab_color",
        "/session_windows/0/window_mark",
        "/session_windows/0/place/monitor",
        "/window/snapped",
        "/properties_window/pane",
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
        assert_eq!(keys(&loaded.session.tabs[0].other), ["tab_color"]);
        assert_eq!(keys(&loaded.session.other), ["session_mark"]);
        let workspace = loaded.session.workspace.as_ref().unwrap();
        assert_eq!(keys(&workspace.other), ["workspace_icon"]);
        let window = &loaded.session_windows[0];
        assert_eq!(keys(&window.session.tabs[0].other), ["tab_color"]);
        assert_eq!(
            keys(&window.session.other),
            ["window_mark"],
            "the window's own unknown keys, not its place"
        );
        assert_eq!(keys(&window.place.as_ref().unwrap().other), ["monitor"]);
        assert_eq!(keys(&loaded.window.as_ref().unwrap().other), ["snapped"]);
        assert_eq!(
            keys(&loaded.properties_window.as_ref().unwrap().other),
            ["pane"]
        );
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
    #[expect(
        clippy::too_many_lines,
        reason = "one value in every nested object, then each object checked"
    )]
    fn a_current_file_saves_byte_for_byte_as_it_was() {
        let place = WindowPlace {
            x: 10.,
            y: 20.,
            width: 1200.,
            height: 800.,
            maximized: true,
            other: serde_json::Map::new(),
        };
        let session = Session {
            tabs: vec![SessionTab {
                panes: vec![PathBuf::from(r"D:\projects"), PathBuf::from(r"D:\notes")],
                active_pane: 1,
                ratio: 0.4,
                pinned: true,
                name: Some("Projects".to_owned()),
                synced: true,
                home: false,
                page: Some(SessionPage::Recycle),
                expanded: vec![vec!["src".to_owned(), r"src\app".to_owned()], Vec::new()],
                other: serde_json::Map::new(),
            }],
            active: 0,
            workspace: Some(SessionWorkspace {
                name: "Work".to_owned(),
                tabs: vec![0],
                other: serde_json::Map::new(),
            }),
            other: serde_json::Map::new(),
        };
        let settings = Settings {
            show_hidden: true,
            session: session.clone(),
            session_windows: vec![SessionWindow {
                session,
                place: Some(place.clone()),
            }],
            window: Some(place),
            properties_window: Some(PropertiesPlace {
                x: 5.,
                y: 6.,
                width: 500.,
                height: Some(400.),
                scale: Some(1.5),
                other: serde_json::Map::new(),
            }),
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
        // A pinned tab's name and the folders expanded in its panes (written only when it has
        // them, as here).
        let tab = [
            "active_pane",
            "expanded",
            "name",
            "page",
            "panes",
            "pinned",
            "ratio",
            "synced",
        ];
        let place = ["height", "maximized", "width", "x", "y"];
        assert_eq!(keys("/session"), ["active", "tabs", "workspace"]);
        assert_eq!(keys("/session/tabs/0"), tab);
        assert_eq!(keys("/session/workspace"), ["name", "tabs"]);
        assert_eq!(
            keys("/session_windows/0"),
            ["active", "place", "tabs", "workspace"]
        );
        assert_eq!(keys("/session_windows/0/tabs/0"), tab);
        assert_eq!(keys("/session_windows/0/place"), place);
        assert_eq!(keys("/window"), place);
        assert_eq!(
            keys("/properties_window"),
            ["height", "scale", "width", "x", "y"]
        );
        assert_eq!(keys("/remote_places/0"), ["key_file", "url"]);
        assert_eq!(
            keys("/column_widths"),
            [
                "attributes",
                "created",
                "dimensions",
                "extension",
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
        let broken: [&[u8]; 4] = [
            b"{ broken",
            b"[1, 2]",
            b"null",
            br#"{"show_hidden": "yes", "pinned": ["D:\\x"]}"#,
        ];
        for bytes in broken {
            std::fs::write(&path, bytes).unwrap();
            let (settings, first_run) = read_at_start(&path);
            assert!(!first_run, "a broken file is not a first run");
            assert_eq!(settings, Settings::default());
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
        let place = WindowPlace {
            x: 10.,
            y: 20.,
            width: 1200.,
            height: 800.,
            maximized: true,
            other: serde_json::Map::new(),
        };
        let session = Session {
            tabs: vec![SessionTab {
                panes: vec![p(r"D:\projects"), p(r"D:\notes")],
                active_pane: 1,
                ratio: 0.5,
                pinned: true,
                name: None,
                synced: false,
                home: false,
                page: Some(SessionPage::Settings),
                expanded: Vec::new(),
                other: serde_json::Map::new(),
            }],
            active: 0,
            workspace: None,
            other: serde_json::Map::new(),
        };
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
            language: Language::Ja,
            update_channel_choice: Some(crate::build_info::Channel::Rc),
            pinned: vec![p(r"D:\projects")],
            favorites: Some(vec![p(r"C:\Users\u\Desktop")]),
            recent: vec![p(r"D:\projects"), p(r"C:\Users\u")],
            net_places: vec![p(r"\\nas\docs")],
            column_widths: ColumnWidths {
                name: Some(320),
                ..ColumnWidths::default()
            },
            menu_pin_owners: [("Edit".to_owned(), "verb:Edit".to_owned())].into(),
            session: session.clone(),
            session_windows: vec![SessionWindow {
                session,
                place: Some(place.clone()),
            }],
            window: Some(place),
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
