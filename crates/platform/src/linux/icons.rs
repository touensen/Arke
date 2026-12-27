// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Icons of the desktop's icon theme, found as the freedesktop Icon Theme Specification says: in
//! the theme the user chose (GNOME's setting, read through the desktop portal; KDE's
//! `kdeglobals`), then the themes it inherits from, then `hicolor`, then the loose icons of
//! `/usr/share/pixmaps`. Of an icon's sizes, the one made for the size asked wins, else one drawn
//! to any size (SVG), else the nearest larger one (to be shrunk), else the nearest smaller one.
//! Each theme's folders are listed once, on first use. PNG and SVG files; SVG drawn with resvg,
//! the copy GPUI draws its own SVGs with.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use arke_core::thumbs::Thumbnail;

use super::user_dirs::{UserDir, user_dir};

/// Side an icon is drawn at when the largest is asked for (size 0): the largest tile's.
pub const LARGEST: u32 = 256;
/// Largest side an SVG is drawn at.
const MAX_SIDE: u32 = 1024;
/// Largest icon file read: themes' are a few kilobytes, so anything bigger isn't one.
const MAX_FILE: u64 = 8 * 1024 * 1024;
/// The theme every lookup ends in.
const HICOLOR: &str = "hicolor";

/// What an icon file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Svg,
}

impl Format {
    /// A file name's icon name and format; `None` for other files (XPM isn't read).
    fn of(file: &str) -> Option<(&str, Self)> {
        if let Some(stem) = file.strip_suffix(".png") {
            return Some((stem, Self::Png));
        }
        file.strip_suffix(".svg").map(|stem| (stem, Self::Svg))
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }
}

/// How a theme folder's icons fit sizes (`Type=`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Made for exactly `Size`.
    Fixed,
    /// Drawn to any size from `MinSize` to `MaxSize`.
    Scalable,
    /// Good within `Threshold` of `Size`.
    Threshold,
}

/// One folder of a theme as its `index.theme` describes it, sizes in physical pixels (`Size`
/// times `Scale`, so a `16x16@2` folder holds 32 px icons).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dir {
    /// Under the theme's folder: `16x16/mimetypes`.
    path: String,
    size: u32,
    min: u32,
    max: u32,
    threshold: u32,
    kind: Kind,
}

/// How well a folder's icons fit `px` physical pixels, best lowest: made for exactly that size,
/// drawn to it (scalable), near enough (threshold), then larger ones by how much larger (shrunk,
/// they stay sharp), then smaller ones by how much smaller.
fn fit_rank(dir: &Dir, px: u32) -> (u8, u32) {
    match dir.kind {
        Kind::Fixed | Kind::Threshold if dir.size == px => (0, 0),
        Kind::Scalable if dir.min <= px && px <= dir.max => (1, 0),
        Kind::Threshold if dir.size.abs_diff(px) <= dir.threshold => (2, dir.size.abs_diff(px)),
        _ => {
            let (low, high) = match dir.kind {
                Kind::Scalable => (dir.min, dir.max),
                Kind::Fixed | Kind::Threshold => (dir.size, dir.size),
            };
            if low > px {
                (3, low - px)
            } else {
                (4, px.saturating_sub(high))
            }
        }
    }
}

/// The groups of an INI-style file (`[Group]`, `Key=Value`); of a repeated key the first counts.
fn groups(text: &str) -> HashMap<&str, HashMap<&str, &str>> {
    let mut out: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    let mut current: Option<&str> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(name);
            out.entry(name).or_default();
        } else if let (Some(group), Some((key, value))) = (current, line.split_once('=')) {
            out.entry(group)
                .or_default()
                .entry(key.trim())
                .or_insert_with(|| value.trim());
        }
    }
    out
}

/// `key` of `group` in an INI-style file, unquoted; `None` when it is missing or empty.
fn ini_value(text: &str, group: &str, key: &str) -> Option<String> {
    let groups = groups(text);
    let value = groups.get(group)?.get(key)?.trim_matches('"').trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// What a theme's `index.theme` says: the themes it inherits from, and its folders.
#[derive(Debug, Default)]
struct Index {
    inherits: Vec<String>,
    dirs: Vec<Dir>,
}

fn parse_index(text: &str) -> Index {
    let groups = groups(text);
    let Some(main) = groups.get("Icon Theme") else {
        return Index::default();
    };
    let list = |key: &str| -> Vec<String> {
        main.get(key).map_or_else(Vec::new, |v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    };
    let mut names = list("Directories");
    // GTK's key for folders only it should read (`@2` ones); others list them in `Directories`.
    for extra in list("ScaledDirectories") {
        if !names.contains(&extra) {
            names.push(extra);
        }
    }
    let dirs = names
        .into_iter()
        .filter_map(|path| {
            let group = groups.get(path.as_str())?;
            dir_of(path, group)
        })
        .collect();
    Index {
        inherits: list("Inherits"),
        dirs,
    }
}

/// A folder from its group; `None` without a `Size`.
fn dir_of(path: String, group: &HashMap<&str, &str>) -> Option<Dir> {
    let number = |key: &str| group.get(key).and_then(|v| v.trim().parse::<u32>().ok());
    let size = number("Size")?;
    let scale = number("Scale").unwrap_or(1).max(1);
    let kind = match group.get("Type").copied() {
        Some("Fixed") => Kind::Fixed,
        Some("Scalable") => Kind::Scalable,
        _ => Kind::Threshold,
    };
    Some(Dir {
        path,
        size: size.saturating_mul(scale),
        min: number("MinSize").unwrap_or(size).saturating_mul(scale),
        max: number("MaxSize").unwrap_or(size).saturating_mul(scale),
        threshold: number("Threshold").unwrap_or(2).saturating_mul(scale),
        kind,
    })
}

/// Where one icon file is: its folder (in [`Theme::dirs`]), the base folder it is under (in
/// [`Icons::bases`]), its format.
type Place = (usize, usize, Format);

/// One theme: its folders, and where in them each icon is.
#[derive(Debug)]
struct Theme {
    name: String,
    dirs: Vec<Dir>,
    files: HashMap<String, Vec<Place>>,
}

impl Theme {
    /// Theme `name` as found under `bases`: its index from the first that has one, its icons
    /// from all of them; with the themes it inherits from. `None` when none has it.
    fn read(name: &str, bases: &[PathBuf]) -> Option<(Self, Vec<String>)> {
        if !valid_name(name) {
            return None;
        }
        let text = bases
            .iter()
            .find_map(|b| std::fs::read_to_string(b.join(name).join("index.theme")).ok())?;
        let index = parse_index(&text);
        let mut files: HashMap<String, Vec<Place>> = HashMap::new();
        for (b, base) in bases.iter().enumerate() {
            let root = base.join(name);
            if !root.is_dir() {
                continue;
            }
            for (d, dir) in index.dirs.iter().enumerate() {
                let Ok(listing) = std::fs::read_dir(root.join(&dir.path)) else {
                    continue;
                };
                for entry in listing.flatten() {
                    let file = entry.file_name();
                    if let Some((stem, format)) = file.to_str().and_then(Format::of) {
                        files
                            .entry(stem.to_owned())
                            .or_default()
                            .push((d, b, format));
                    }
                }
            }
        }
        let theme = Self {
            name: name.to_owned(),
            dirs: index.dirs,
            files,
        };
        Some((theme, index.inherits))
    }

    /// The file of icon `name` that fits `px` best; of equals, the one in the folder listed
    /// first, then in the more important base folder.
    fn find(&self, name: &str, px: u32) -> Option<Place> {
        self.files
            .get(name)?
            .iter()
            .copied()
            .min_by_key(|&(d, b, _)| (fit_rank(&self.dirs[d], px), d, b))
    }
}

/// An icon name that can't leave the folder it is looked for in.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\'])
}

/// The icon themes a lookup goes through, in order, and the folders they are in.
#[derive(Debug)]
pub struct Icons {
    bases: Vec<PathBuf>,
    themes: Vec<Theme>,
}

impl Icons {
    /// The desktop's icons: its theme and those it inherits from, read on first use (the theme
    /// chosen later shows at the next start). Asks the session bus and lists the themes' folders:
    /// not on the UI thread.
    pub fn system() -> &'static Self {
        static SYSTEM: OnceLock<Icons> = OnceLock::new();
        SYSTEM.get_or_init(|| {
            let bases = base_dirs();
            let name = chosen_theme(&bases);
            log::info!("icon theme: {name}");
            Self::load(&name, bases)
        })
    }

    /// Theme `name`, the themes it inherits from (depth first, as the spec looks them up) and
    /// `hicolor` last, from the base folders `bases` (most important first).
    pub fn load(name: &str, bases: Vec<PathBuf>) -> Self {
        let mut themes = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut pending = vec![name.to_owned()];
        while let Some(next) = pending.pop() {
            if next == HICOLOR || !seen.insert(next.clone()) {
                continue;
            }
            if let Some((theme, inherits)) = Theme::read(&next, &bases) {
                themes.push(theme);
                // Popped in the order listed, each with its own parents before the next.
                pending.extend(inherits.into_iter().rev());
            }
        }
        if let Some((theme, _)) = Theme::read(HICOLOR, &bases) {
            themes.push(theme);
        }
        Self { bases, themes }
    }

    /// The file of the first of `names` (best first) the first theme has, themes in order, at the
    /// size that fits `px` physical pixels best (0: the largest); else a loose icon of one of the
    /// names in the base folders (`/usr/share/pixmaps`). With which of `names` it is.
    pub fn find<S: AsRef<str>>(&self, names: &[S], px: u32) -> Option<(usize, PathBuf)> {
        let px = if px == 0 { LARGEST } else { px };
        for theme in &self.themes {
            for (i, name) in names.iter().enumerate() {
                let name = name.as_ref();
                if let Some((d, b, format)) = theme.find(name, px) {
                    let path = self.bases[b]
                        .join(&theme.name)
                        .join(&theme.dirs[d].path)
                        .join(format!("{name}.{}", format.extension()));
                    return Some((i, path));
                }
            }
        }
        names.iter().enumerate().find_map(|(i, name)| {
            let name = name.as_ref();
            if !valid_name(name) {
                return None;
            }
            self.bases
                .iter()
                .flat_map(|base| ["png", "svg"].map(|ext| base.join(format!("{name}.{ext}"))))
                .find(|path| path.is_file())
                .map(|path| (i, path))
        })
    }

    /// The first of `names` there is, drawn ([`Self::find`], [`render`]), with which it is.
    pub fn icon<S: AsRef<str>>(&self, names: &[S], px: u32) -> Option<(usize, Thumbnail)> {
        let (i, path) = self.find(names, px)?;
        Some((i, render(&path, px)?))
    }

    /// The icon a desktop entry or one of its actions names (`Icon=`): the file when it is an
    /// absolute path, else the theme's icon of that name (given with an extension, `htop.png`,
    /// without it), at `px` physical pixels. With `symbolic`, the theme's `-symbolic` icon of
    /// that name does when it has no other (menu rows; apps' and files' icons are in color).
    pub fn named(&self, icon: &str, px: u32, symbolic: bool) -> Option<Thumbnail> {
        if icon.starts_with('/') {
            return render(Path::new(icon), px);
        }
        let name = [".png", ".svg", ".xpm"]
            .iter()
            .find_map(|ext| icon.strip_suffix(ext))
            .unwrap_or(icon);
        let mut names = vec![name.to_owned()];
        if symbolic && !name.ends_with("-symbolic") {
            names.push(format!("{name}-symbolic"));
        }
        self.icon(&names, px).map(|(_, icon)| icon)
    }
}

/// The folders icon themes are in, as the spec lists them: `~/.icons`, each XDG data folder's
/// `icons` (`~/.local/share/icons`, `/usr/share/icons`), then `/usr/share/pixmaps` (loose icons).
pub fn base_dirs() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        out.push(PathBuf::from(home).join(".icons"));
    }
    out.extend(super::xdg::data_dirs().into_iter().map(|d| d.join("icons")));
    out.push(PathBuf::from("/usr/share/pixmaps"));
    let mut seen = HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    out
}

/// The icon theme to use, of those installed under `bases`: the desktop's (KDE's first in a
/// KDE session, else GNOME's, then GTK's own setting), else Adwaita or Breeze, else `hicolor`.
/// May ask the session bus: not on the UI thread.
fn chosen_theme(bases: &[PathBuf]) -> String {
    let installed = |name: &str| {
        valid_name(name)
            && bases
                .iter()
                .any(|b| b.join(name).join("index.theme").is_file())
    };
    let desktops = super::xdg::current_desktops();
    let config = super::xdg::config_dirs();
    let kde = desktops.iter().any(|d| d == "kde");
    let from_kde = || kde_icon_theme(&config);
    let from_gnome = || portal_icon_theme(&desktops);
    let from_gtk = || gtk_icon_theme(&config);
    let asked: [&dyn Fn() -> Option<String>; 3] = if kde {
        [&from_kde, &from_gnome, &from_gtk]
    } else {
        [&from_gnome, &from_gtk, &from_kde]
    };
    if let Some(name) = asked.iter().filter_map(|ask| ask()).find(|n| installed(n)) {
        return name;
    }
    let defaults = if kde {
        ["breeze", "Adwaita"]
    } else {
        ["Adwaita", "breeze"]
    };
    defaults
        .into_iter()
        .find(|n| installed(n))
        .unwrap_or(HICOLOR)
        .to_owned()
}

/// The icon theme GNOME's settings name (on Cinnamon its own first), through the desktop portal.
fn portal_icon_theme(desktops: &[String]) -> Option<String> {
    let bus = zbus::blocking::Connection::session().ok()?;
    let cinnamon = desktops
        .iter()
        .any(|d| d == "x-cinnamon" || d == "cinnamon");
    let namespaces: &[&str] = if cinnamon {
        &[
            "org.cinnamon.desktop.interface",
            "org.gnome.desktop.interface",
        ]
    } else {
        &["org.gnome.desktop.interface"]
    };
    namespaces
        .iter()
        .find_map(|ns| super::desktop::read_text(&bus, ns, "icon-theme"))
        .filter(|name| !name.is_empty())
}

/// The icon theme in KDE's `kdeglobals` (`[Icons] Theme=`), the user's own file first.
fn kde_icon_theme(config_dirs: &[PathBuf]) -> Option<String> {
    config_dirs.iter().find_map(|dir| {
        let text = std::fs::read_to_string(dir.join("kdeglobals")).ok()?;
        ini_value(&text, "Icons", "Theme")
    })
}

/// The icon theme GTK's own settings file names (`gtk-icon-theme-name`), which desktops
/// without the portal setting (Xfce, MATE) may write.
fn gtk_icon_theme(config_dirs: &[PathBuf]) -> Option<String> {
    config_dirs.iter().find_map(|dir| {
        ["gtk-4.0", "gtk-3.0"].iter().find_map(|gtk| {
            let text = std::fs::read_to_string(dir.join(gtk).join("settings.ini")).ok()?;
            ini_value(&text, "Settings", "gtk-icon-theme-name")
        })
    })
}

/// The picture in the icon file at `path`: an SVG drawn to fit a `px` square (0: [`LARGEST`]);
/// a PNG, or any other picture the `image` crate reads (an ICO's largest frame), at its own
/// size. `None` when it can't be read.
pub fn render(path: &Path, px: u32) -> Option<Thumbnail> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let svg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    if svg {
        return render_svg(&bytes, if px == 0 { LARGEST } else { px });
    }
    let image = arke_core::thumbs::load_any_image(&bytes).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    Some(Thumbnail {
        width,
        height,
        rgba: image.into_raw(),
    })
}

/// An SVG drawn to fit a `px` square, centered, as straight-alpha RGBA.
fn render_svg(bytes: &[u8], px: u32) -> Option<Thumbnail> {
    use resvg::{tiny_skia, usvg};
    let px = px.clamp(1, MAX_SIDE);
    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let (width, height) = (size.width(), size.height());
    if !(width > 0. && height > 0.) {
        return None;
    }
    // At most MAX_SIDE: exact as an f32.
    let edge = px as f32;
    let scale = (edge / width).min(edge / height);
    let transform = tiny_skia::Transform::from_scale(scale, scale)
        .post_translate((edge - width * scale) / 2., (edge - height * scale) / 2.);
    let mut pixmap = tiny_skia::Pixmap::new(px, px)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    // tiny-skia keeps premultiplied colors; a thumbnail's are straight.
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Some(Thumbnail {
        width: px,
        height: px,
        rgba,
    })
}

/// The icon names of the folder at `path`, best first: the home folder and the user's own
/// folders have theirs (`user-home`, `folder-download`...), as file managers show them, and
/// every folder `folder`. `config` is the configuration folder `user-dirs.dirs` is in.
pub fn folder_icon_names(path: &Path, home: &Path, config: &Path) -> Vec<&'static str> {
    const SPECIAL: [(UserDir, &str); 6] = [
        (UserDir::Desktop, "user-desktop"),
        (UserDir::Download, "folder-download"),
        (UserDir::Documents, "folder-documents"),
        (UserDir::Pictures, "folder-pictures"),
        (UserDir::Music, "folder-music"),
        (UserDir::Videos, "folder-videos"),
    ];
    let mut names = Vec::new();
    if path == home {
        names.push("user-home");
    } else if let Some((_, name)) = SPECIAL
        .iter()
        .find(|(dir, _)| user_dir(*dir, home, config).is_some_and(|p| p == path))
    {
        names.push(*name);
    }
    names.push("folder");
    names
}

/// The `Icon=` of a desktop entry file's `[Desktop Entry]` group: a theme icon's name or a
/// file's absolute path.
pub fn desktop_file_icon(text: &str) -> Option<String> {
    let groups = groups(text);
    let icon = super::apps::unescape(groups.get("Desktop Entry")?.get("Icon")?);
    (!icon.is_empty()).then_some(icon)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        Dir, Icons, Kind, desktop_file_icon, fit_rank, folder_icon_names, ini_value, parse_index,
        render,
    };

    /// Writes `text` at `path`, making its folders.
    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const CHILD_INDEX: &str = "[Icon Theme]\n\
        Name=Child\n\
        Inherits=Parent\n\
        Directories=16x16/mimetypes,32x32/mimetypes,16x16@2/mimetypes,scalable/mimetypes\n\
        \n\
        [16x16/mimetypes]\nSize=16\nType=Fixed\n\
        [32x32/mimetypes]\nSize=32\nType=Fixed\n\
        [16x16@2/mimetypes]\nSize=16\nScale=2\nType=Fixed\n\
        [scalable/mimetypes]\nSize=128\nMinSize=8\nMaxSize=512\nType=Scalable\n";

    const PARENT_INDEX: &str = "[Icon Theme]\n\
        Name=Parent\n\
        Directories=48x48/apps,22x22/apps\n\
        [48x48/apps]\nSize=48\n\
        [22x22/apps]\nSize=22\nType=Threshold\n";

    const HICOLOR_INDEX: &str = "[Icon Theme]\n\
        Name=Hicolor\n\
        Directories=48x48/apps\n\
        [48x48/apps]\nSize=48\nType=Threshold\n";

    /// A fake tree: theme Child (inheriting Parent) in a user base folder, Parent and hicolor in
    /// a system one, and a loose icon in a pixmaps folder. Icon files are empty: lookups only
    /// list them.
    fn tree(root: &Path) -> Vec<PathBuf> {
        let user = root.join("user");
        let system = root.join("system");
        let pixmaps = root.join("pixmaps");
        write(&user.join("Child/index.theme"), CHILD_INDEX);
        for file in [
            "16x16/mimetypes/text-x-generic.png",
            "32x32/mimetypes/text-x-generic.png",
            "16x16@2/mimetypes/image-png.png",
            "scalable/mimetypes/text-x-generic.svg",
            "scalable/mimetypes/image-png.svg",
            "16x16/mimetypes/not-listed.xpm",
        ] {
            write(&user.join("Child").join(file), "");
        }
        // The same theme's files in another base folder count too.
        write(&system.join("Child/32x32/mimetypes/text-x-python.png"), "");
        write(&system.join("Parent/index.theme"), PARENT_INDEX);
        write(&system.join("Parent/48x48/apps/editor.png"), "");
        write(&system.join("Parent/22x22/apps/editor.png"), "");
        write(&system.join("Parent/48x48/apps/text-x-generic.png"), "");
        write(&system.join("hicolor/index.theme"), HICOLOR_INDEX);
        write(&system.join("hicolor/48x48/apps/text-x-python.png"), "");
        write(&system.join("hicolor/48x48/apps/only-hicolor.png"), "");
        write(&pixmaps.join("loose.png"), "");
        vec![user, system, pixmaps]
    }

    /// What `names` find at `px`: which of them, and the file's last four path parts.
    fn file_of(icons: &Icons, names: &[&str], px: u32) -> Option<(usize, String)> {
        icons.find(names, px).map(|(i, path)| {
            let mut parts: Vec<String> = path
                .components()
                .rev()
                .take(4)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            parts.reverse();
            (i, parts.join("/"))
        })
    }

    #[test]
    fn index_files_give_folders_in_physical_pixels() {
        let index = parse_index(CHILD_INDEX);
        assert_eq!(index.inherits, ["Parent"]);
        assert_eq!(index.dirs.len(), 4);
        assert_eq!(
            index.dirs[2],
            Dir {
                path: "16x16@2/mimetypes".into(),
                size: 32,
                min: 32,
                max: 32,
                threshold: 4,
                kind: Kind::Fixed,
            }
        );
        assert_eq!(index.dirs[3].kind, Kind::Scalable);
        assert_eq!((index.dirs[3].min, index.dirs[3].max), (8, 512));
        // No Type: Threshold, 2 either way.
        let parent = parse_index(PARENT_INDEX);
        assert_eq!(parent.dirs[0].kind, Kind::Threshold);
        assert_eq!(parent.dirs[0].threshold, 2);
        // A listed folder without a group or a size is left out.
        let odd = parse_index("[Icon Theme]\nDirectories=a,b\n[b]\nType=Fixed\n");
        assert!(odd.dirs.is_empty());
        assert!(parse_index("no theme").dirs.is_empty());
    }

    #[test]
    fn sizes_rank_exact_then_scalable_then_larger() {
        let dir = |size, min, max, kind| Dir {
            path: String::new(),
            size,
            min,
            max,
            threshold: 2,
            kind,
        };
        let fixed16 = dir(16, 16, 16, Kind::Fixed);
        let fixed32 = dir(32, 32, 32, Kind::Fixed);
        let scalable = dir(128, 8, 512, Kind::Scalable);
        let threshold22 = dir(22, 22, 22, Kind::Threshold);
        assert!(fit_rank(&fixed16, 16) < fit_rank(&scalable, 16));
        assert!(fit_rank(&scalable, 24) < fit_rank(&threshold22, 24));
        assert!(fit_rank(&threshold22, 24) < fit_rank(&fixed32, 24));
        // Larger (to shrink) before smaller (to stretch), nearer first.
        assert!(fit_rank(&fixed32, 24) < fit_rank(&fixed16, 24));
        assert!(fit_rank(&fixed32, 20) < fit_rank(&dir(48, 48, 48, Kind::Fixed), 20));
        assert!(fit_rank(&fixed32, 64) < fit_rank(&fixed16, 64));
    }

    #[test]
    fn icons_are_found_by_theme_then_name_at_the_best_size() {
        let temp = tempfile::tempdir().unwrap();
        let icons = Icons::load("Child", tree(temp.path()));
        let found = |names: &[&str], px| file_of(&icons, names, px);
        // Made for the size.
        assert_eq!(
            found(&["text-x-generic"], 16),
            Some((0, "Child/16x16/mimetypes/text-x-generic.png".into()))
        );
        assert_eq!(
            found(&["text-x-generic"], 32),
            Some((0, "Child/32x32/mimetypes/text-x-generic.png".into()))
        );
        // No file for 24: the SVG, drawn to it.
        assert_eq!(
            found(&["text-x-generic"], 24),
            Some((0, "Child/scalable/mimetypes/text-x-generic.svg".into()))
        );
        // 16 at scale 2 is 32 physical pixels.
        assert_eq!(
            found(&["image-png"], 32),
            Some((0, "Child/16x16@2/mimetypes/image-png.png".into()))
        );
        // The largest: the SVG.
        assert_eq!(
            found(&["image-png"], 0),
            Some((0, "Child/scalable/mimetypes/image-png.svg".into()))
        );
        // The theme's file in another base folder; the theme's before hicolor's.
        assert_eq!(
            found(&["text-x-python"], 16),
            Some((0, "Child/32x32/mimetypes/text-x-python.png".into()))
        );
        // Inherited: 22 is within the threshold of 24, 48 is larger.
        assert_eq!(
            found(&["editor"], 24),
            Some((0, "Parent/22x22/apps/editor.png".into()))
        );
        assert_eq!(
            found(&["editor"], 40),
            Some((0, "Parent/48x48/apps/editor.png".into()))
        );
        // Theme first, then name: the child's generic icon before hicolor's own one.
        assert_eq!(
            found(&["only-hicolor", "text-x-generic"], 16),
            Some((1, "Child/16x16/mimetypes/text-x-generic.png".into()))
        );
        assert_eq!(
            found(&["only-hicolor"], 16),
            Some((0, "hicolor/48x48/apps/only-hicolor.png".into()))
        );
        // Loose icons last; XPM isn't read; names can't leave the folder.
        assert_eq!(found(&["loose"], 16).map(|(i, _)| i), Some(0));
        assert_eq!(found(&["not-listed"], 16), None);
        assert_eq!(found(&["../system/hicolor/index"], 16), None);
        assert_eq!(found(&["nothing"], 16), None);
    }

    #[test]
    fn a_missing_theme_falls_back_to_hicolor() {
        let temp = tempfile::tempdir().unwrap();
        let icons = Icons::load("Gone", tree(temp.path()));
        assert_eq!(icons.themes.len(), 1);
        assert_eq!(icons.themes[0].name, "hicolor");
        // A theme that inherits itself is read once.
        let looped = temp.path().join("loop");
        write(
            &looped.join("Loop/index.theme"),
            "[Icon Theme]\nInherits=Loop,hicolor\n",
        );
        let icons = Icons::load("Loop", vec![looped]);
        assert_eq!(icons.themes.len(), 1);
    }

    #[test]
    fn svg_and_png_icons_are_drawn() {
        let temp = tempfile::tempdir().unwrap();
        let svg = temp.path().join("wide.svg");
        write(
            &svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16" viewBox="0 0 32 16"><rect width="32" height="16" fill="#ff0000" fill-opacity="0.5"/></svg>"##,
        );
        let icon = render(&svg, 24).unwrap();
        assert_eq!((icon.width, icon.height), (24, 24));
        assert_eq!(icon.rgba.len(), 24 * 24 * 4);
        // Fitted and centered: the middle row is drawn, the top one left clear.
        let at = |x: usize, y: usize| &icon.rgba[(y * 24 + x) * 4..(y * 24 + x) * 4 + 4];
        assert_eq!(at(0, 0)[3], 0);
        let middle = at(12, 12);
        assert!(middle[0] > 250 && middle[3] > 120 && middle[3] < 135);
        assert_eq!(render(&svg, 0).unwrap().width, super::LARGEST);

        let png = temp.path().join("dot.png");
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 4]))
            .save(&png)
            .unwrap();
        let icon = render(&png, 16).unwrap();
        assert_eq!((icon.width, icon.height), (3, 2));
        assert_eq!(&icon.rgba[..4], &[1, 2, 3, 4]);

        assert!(render(&temp.path().join("none.png"), 16).is_none());
        write(&temp.path().join("bad.svg"), "not svg");
        assert!(render(&temp.path().join("bad.svg"), 16).is_none());
    }

    #[test]
    fn the_users_folders_have_their_own_icons() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        write(
            &config.join("user-dirs.dirs"),
            "XDG_DOWNLOAD_DIR=\"$HOME/下載\"\n",
        );
        assert_eq!(
            folder_icon_names(&home, &home, &config),
            ["user-home", "folder"]
        );
        assert_eq!(
            folder_icon_names(&home.join("下載"), &home, &config),
            ["folder-download", "folder"]
        );
        // Not configured: the English default name.
        assert_eq!(
            folder_icon_names(&home.join("Music"), &home, &config),
            ["folder-music", "folder"]
        );
        assert_eq!(
            folder_icon_names(&home.join("Downloads"), &home, &config),
            ["folder"]
        );
    }

    #[test]
    fn settings_files_name_the_theme() {
        let kde = "[General]\nTheme=wrong\n[Icons]\nTheme=breeze-dark\n";
        assert_eq!(
            ini_value(kde, "Icons", "Theme").as_deref(),
            Some("breeze-dark")
        );
        let gtk = "[Settings]\ngtk-icon-theme-name = \"Papirus\"\n";
        assert_eq!(
            ini_value(gtk, "Settings", "gtk-icon-theme-name").as_deref(),
            Some("Papirus")
        );
        assert_eq!(ini_value("[Icons]\nTheme=\n", "Icons", "Theme"), None);
    }

    #[test]
    fn desktop_files_name_their_icon() {
        let text = "[Desktop Entry]\nName=Editor\nIcon[zh_TW]=other\nIcon=org.gnome.TextEditor\n\
                    [Desktop Action new]\nIcon=action\n";
        assert_eq!(
            desktop_file_icon(text).as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            desktop_file_icon("[Desktop Entry]\nIcon=/opt/app/icon\\sone.png\n").as_deref(),
            Some("/opt/app/icon one.png")
        );
        assert_eq!(desktop_file_icon("[Desktop Action a]\nIcon=x\n"), None);
    }
}
