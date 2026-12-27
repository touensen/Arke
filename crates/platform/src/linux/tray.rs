// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The notification area icon of the resident Arke on Linux, as a StatusNotifierItem with its
//! `com.canonical.dbusmenu` menu (what KDE Plasma, Cinnamon, XFCE, MATE, and GNOME with the
//! AppIndicator extension, which Ubuntu ships, show), made by `ksni` on the same zbus the rest of
//! the platform layer uses. The same as the Windows icon (`windows/tray.rs`): a click opens a
//! window, the menu has "Open", the update that was found, the "Open folders in Arke" check mark
//! and "Quit".
//!
//! Stock GNOME has no StatusNotifierWatcher and so no place for an icon: [`available`] says so.
//! The icon is made all the same, and appears when a watcher comes (the extension turned on).

use std::sync::OnceLock;

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use parking_lot::Mutex;

use crate::tray::TrayCommand;

/// The menu's words, in the user's language when the menu opens.
pub struct Labels {
    /// Opens a window.
    pub open: String,
    /// Switches "Open folders in Arke" on or off.
    pub takeover: String,
    /// Quits Arke.
    pub quit: String,
    /// Shows the update that was found; `None` when there is none.
    pub update: Option<String>,
}

/// What the app gives once: where the commands go, the menu's words and the icon.
struct Setup {
    commands: flume::Sender<TrayCommand>,
    labels: fn(Option<&str>) -> Labels,
    /// The icon as pixels, for a desktop that has no icon of Arke's name in its theme.
    pixmap: Vec<ksni::Icon>,
}

static SETUP: OnceLock<Setup> = OnceLock::new();

/// The running icon and what its menu shows.
struct Shown {
    handle: Option<Handle<Item>>,
    takeover: bool,
    update: Option<String>,
}

static SHOWN: Mutex<Shown> = Mutex::new(Shown {
    handle: None,
    takeover: false,
    update: None,
});

/// The xdg-activation token the desktop gave with the last click on the icon or its menu (the
/// SNI host's `ProvideXdgActivationToken`, which GNOME's AppIndicator extension and KDE Plasma
/// send), until the UI thread takes it ([`take_activation_token`]).
static ACTIVATION_TOKEN: Mutex<Option<String>> = Mutex::new(None);

/// The activation token that came with the last click, once: given to the window that click
/// opens or brings back, so Wayland lets it take the focus instead of only saying it is ready.
pub fn take_activation_token() -> Option<String> {
    ACTIVATION_TOKEN.lock().take()
}

/// Sets up the command receiver (once); `labels` gives the menu's words each time it opens and
/// `icon_png` is the icon as a PNG. Show the icon separately with [`set_visible`].
pub fn install(
    labels: fn(Option<&str>) -> Labels,
    icon_png: &[u8],
) -> Option<flume::Receiver<TrayCommand>> {
    let (tx, rx) = flume::unbounded();
    SETUP
        .set(Setup {
            commands: tx,
            labels,
            pixmap: pixmap(icon_png).into_iter().collect(),
        })
        .ok()?;
    Some(rx)
}

/// Whether the desktop has a place for the icon: some program owns the StatusNotifierWatcher's
/// name on the session bus. Quick, for the UI thread to ask as it draws: the answer is the last
/// one found, asked again (on a thread of its own) when it is a few seconds old; before the
/// first is found, yes.
pub fn available() -> bool {
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock();
    let now = Instant::now();
    match *last {
        Some((at, answer)) if now.duration_since(at) < Duration::from_secs(5) => answer,
        known => {
            // Marked fresh at once, so one asking is out at a time.
            let answer = known.is_none_or(|(_, answer)| answer);
            *last = Some((now, answer));
            drop(last);
            let asked = std::thread::Builder::new()
                .name("tray-watcher".into())
                .spawn(|| {
                    let found = watcher_exists();
                    *LAST.lock() = Some((Instant::now(), found));
                });
            if let Err(err) = asked {
                log::warn!("cannot ask for the notification area's watcher: {err}");
            }
            answer
        }
    }
}

/// Asks the session bus whether the StatusNotifierWatcher has an owner.
fn watcher_exists() -> bool {
    use zbus::blocking::Connection;
    let Ok(bus) = Connection::session() else {
        return false;
    };
    bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &("org.kde.StatusNotifierWatcher",),
    )
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

/// Shows or hides the icon. No-op if already in that state. `false` when it can't be made (no
/// session bus).
pub fn set_visible(visible: bool) -> bool {
    let Some(setup) = SETUP.get() else {
        return false;
    };
    if !visible {
        remove();
        return true;
    }
    let shown = SHOWN.lock();
    if shown.handle.as_ref().is_some_and(|h| !h.is_closed()) {
        return true;
    }
    let item = Item {
        commands: setup.commands.clone(),
        labels: setup.labels,
        pixmap: setup.pixmap.clone(),
        takeover: shown.takeover,
        update: shown.update.clone(),
    };
    // Without a watcher yet (a desktop that is still starting, GNOME's extension off) the icon
    // is made all the same and appears when one comes.
    drop(shown);
    match item.assume_sni_available(true).spawn() {
        Ok(handle) => {
            SHOWN.lock().handle = Some(handle);
            true
        }
        Err(err) => {
            log::warn!("cannot make the notification area icon: {err}");
            false
        }
    }
}

/// The menu's "Open folders in Arke" check mark.
pub fn set_takeover(on: bool) {
    let mut shown = SHOWN.lock();
    shown.takeover = on;
    if let Some(handle) = &shown.handle {
        handle.update(|item| item.takeover = on);
    }
}

/// The menu's update entry: the version of an update found, or none.
pub fn set_update(version: Option<String>) {
    let mut shown = SHOWN.lock();
    shown.update.clone_from(&version);
    if let Some(handle) = &shown.handle {
        handle.update(|item| item.update = version);
    }
}

/// Takes the icon away.
pub fn remove() {
    let handle = SHOWN.lock().handle.take();
    if let Some(handle) = handle {
        handle.shutdown().wait();
    }
}

/// The icon the desktop shows.
struct Item {
    commands: flume::Sender<TrayCommand>,
    labels: fn(Option<&str>) -> Labels,
    pixmap: Vec<ksni::Icon>,
    takeover: bool,
    update: Option<String>,
}

impl Item {
    fn send(&self, command: TrayCommand) {
        // Only known while ksni runs this click's handler; kept for the UI thread, which handles
        // the command later. A click without one clears a token left from an earlier click.
        *ACTIVATION_TOKEN.lock() = ksni::current_xdg_activation_token();
        // Ignored: the receiver is gone only as Arke quits.
        let _ = self.commands.send(command);
    }

    /// An entry that sends `command` when chosen.
    fn entry(label: String, command: TrayCommand) -> MenuItem<Self> {
        StandardItem {
            label,
            activate: Box::new(move |item: &mut Self| item.send(command)),
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        crate::linux::APP_ID.to_owned()
    }

    fn title(&self) -> String {
        "Arke".to_owned()
    }

    /// Arke's icon name only when the icon theme has it: GNOME's AppIndicator extension shows a
    /// placeholder for a name it can't find and never falls back to [`Self::icon_pixmap`], so a
    /// copy that isn't installed (a portable one, a build) gives no name and its pixels are shown.
    fn icon_name(&self) -> String {
        if themed_icon() {
            crate::linux::APP_ID.to_owned()
        } else {
            String::new()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.pixmap.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Arke".to_owned(),
            ..Default::default()
        }
    }

    /// A click opens a window.
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::Open);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let labels = (self.labels)(self.update.as_deref());
        let mut out = vec![Self::entry(labels.open, TrayCommand::Open)];
        if let Some(update) = labels.update {
            out.push(Self::entry(update, TrayCommand::Update));
        }
        out.push(
            CheckmarkItem {
                label: labels.takeover,
                checked: self.takeover,
                activate: Box::new(|item: &mut Self| item.send(TrayCommand::ToggleTakeover)),
                ..Default::default()
            }
            .into(),
        );
        out.push(MenuItem::Separator);
        out.push(Self::entry(labels.quit, TrayCommand::Quit));
        out
    }
}

/// Whether Arke's icon is installed where every icon theme finds it, as the packages and
/// `install.sh` put it. Looked up once, on the UI thread (ksni asks as it makes the icon): so by
/// the files alone, not through the desktop's icon theme, whose name may wait on the portal.
fn themed_icon() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| icon_installed(&crate::linux::icons::base_dirs(), crate::linux::APP_ID))
}

/// Whether one of the icon folders `bases` has the icon `name`: in `hicolor`, the theme every
/// theme falls back to, at any size, or loose (`/usr/share/pixmaps`).
fn icon_installed(bases: &[std::path::PathBuf], name: &str) -> bool {
    let has = |dir: &std::path::Path| {
        ["png", "svg", "xpm"]
            .iter()
            .any(|ext| dir.join(format!("{name}.{ext}")).is_file())
    };
    bases.iter().any(|base| {
        has(base)
            || std::fs::read_dir(base.join("hicolor"))
                .is_ok_and(|sizes| sizes.flatten().any(|size| has(&size.path().join("apps"))))
    })
}

/// `png` as the pixels a StatusNotifierItem takes: ARGB, one pixel after another, bytes in
/// network order.
fn pixmap(png: &[u8]) -> Option<ksni::Icon> {
    let image = arke_core::thumbs::load_any_image(png).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    let data = image
        .pixels()
        .flat_map(|p| [p[3], p[0], p[1], p[2]])
        .collect();
    Some(ksni::Icon {
        width: i32::try_from(width).ok()?,
        height: i32::try_from(height).ok()?,
        data,
    })
}

#[cfg(test)]
mod tests {
    use ksni::Tray as _;

    use super::*;

    fn labels(update: Option<&str>) -> Labels {
        Labels {
            open: "Open".to_owned(),
            takeover: "Open folders in Arke".to_owned(),
            quit: "Quit".to_owned(),
            update: update.map(|v| format!("Update {v}")),
        }
    }

    fn item(takeover: bool, update: Option<&str>) -> (Item, flume::Receiver<TrayCommand>) {
        let (commands, rx) = flume::unbounded();
        let item = Item {
            commands,
            labels,
            pixmap: Vec::new(),
            takeover,
            update: update.map(str::to_owned),
        };
        (item, rx)
    }

    /// Each row's text, or `---` for a line, `[x] ` before a checked one.
    fn rows(item: &Item) -> Vec<String> {
        item.menu()
            .iter()
            .map(|row| match row {
                MenuItem::Standard(s) => s.label.clone(),
                MenuItem::Checkmark(c) => {
                    format!("[{}] {}", if c.checked { "x" } else { " " }, c.label)
                }
                MenuItem::Separator => "---".to_owned(),
                _ => "?".to_owned(),
            })
            .collect()
    }

    #[test]
    fn the_icon_counts_as_installed_in_hicolor_or_loose() {
        let dir = tempfile::tempdir().unwrap();
        let icons = dir.path().join("icons");
        let pixmaps = dir.path().join("pixmaps");
        let bases = [icons.clone(), pixmaps.clone()];
        assert!(!icon_installed(&bases, "a.b.App"));

        let other = icons.join("Adwaita/48x48/apps");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("a.b.App.png"), b"").unwrap();
        assert!(!icon_installed(&bases, "a.b.App"), "only in one theme");

        let sized = icons.join("hicolor/256x256/apps");
        std::fs::create_dir_all(&sized).unwrap();
        std::fs::write(sized.join("a.b.App.png"), b"").unwrap();
        assert!(icon_installed(&bases, "a.b.App"));
        assert!(!icon_installed(&bases, "a.b.Other"));

        std::fs::create_dir_all(&pixmaps).unwrap();
        std::fs::write(pixmaps.join("a.b.Other.svg"), b"").unwrap();
        assert!(icon_installed(&bases, "a.b.Other"));
    }

    #[test]
    fn the_menu_has_open_the_check_mark_and_quit() {
        let (item, _) = item(false, None);
        assert_eq!(
            rows(&item),
            ["Open", "[ ] Open folders in Arke", "---", "Quit"]
        );
        let (item, _) = item_checked();
        assert_eq!(rows(&item)[1], "[x] Open folders in Arke");
    }

    fn item_checked() -> (Item, flume::Receiver<TrayCommand>) {
        item(true, None)
    }

    #[test]
    fn the_update_found_is_an_entry_of_its_own() {
        let (item, _) = item(false, Some("1.2.3"));
        assert_eq!(
            rows(&item),
            [
                "Open",
                "Update 1.2.3",
                "[ ] Open folders in Arke",
                "---",
                "Quit"
            ]
        );
    }

    #[test]
    fn clicks_and_entries_send_their_commands() {
        let (mut item, rx) = item(false, Some("1"));
        item.activate(0, 0);
        assert_eq!(rx.try_recv(), Ok(TrayCommand::Open));
        let menu = item.menu();
        let mut chosen = Vec::new();
        for row in &menu {
            match row {
                MenuItem::Standard(s) => (s.activate)(&mut item),
                MenuItem::Checkmark(c) => (c.activate)(&mut item),
                _ => {}
            }
            chosen.extend(rx.try_iter());
        }
        assert_eq!(
            chosen,
            [
                TrayCommand::Open,
                TrayCommand::Update,
                TrayCommand::ToggleTakeover,
                TrayCommand::Quit
            ]
        );
    }

    #[test]
    fn the_icon_is_given_as_argb() {
        let mut png = Vec::new();
        let image = image::RgbaImage::from_pixel(2, 1, image::Rgba([10, 20, 30, 200]));
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("a png");
        let icon = pixmap(&png).expect("an icon");
        assert_eq!((icon.width, icon.height), (2, 1));
        assert_eq!(icon.data, [200, 10, 20, 30, 200, 10, 20, 30]);
        assert!(pixmap(b"not a png").is_none());
    }
}
