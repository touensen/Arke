// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Pinned Windows commands without waiting for the whole Windows menu (#129, #278).
//!
//! The Windows menu takes as long as all its extensions together (`platform/src/windows/menu_parts.rs`): 0.25 to
//! 2 s. A command the user pinned to the top of Arke's menu comes from one source, read on its
//! own next to the whole menu, so the pinned row shows as soon as that source answers:
//! - an extension (a `shellex` DLL such as 7-Zip): about 40 ms;
//! - a registry command (`<class>\shell\<verb>`: Git Bash, WizTree): a few ms, run by Windows
//!   alone with its class key;
//! - a packaged app's command (Windows Terminal, VS Code, Zed): 2 to 140 ms, its
//!   `IExplorerCommand` created alone (`platform/src/windows/menu/one.rs`).
//!
//! A packaged command's row is known to show before it answers (the item kinds the app
//! registered it for), so it is drawn right away with the label and icon it had, and a click
//! before the source is in runs the command once it is. An extension's or a registry command's
//! row is drawn ahead where it showed for the same kind of item before (`menu_pin_seen`, noted
//! from its source and from the whole menu): being listed doesn't say it shows, since an
//! extension decides for itself and Windows leaves a registry command out where it doesn't apply
//! ("Run as administrator" listed for a zip, #325). Loading a third-party DLL and asking it for
//! its items takes it 40 ms to a second, and the row was waiting on that. If it turns out not to
//! add it this time, the row stays in its place, greyed, as other programs' items do
//! (`recall.rs`), and the next menu for that kind of item doesn't have it. The whole menu still
//! fills "Show more options", and once it is in, the pinned rows come from it.
//!
//! Where a pinned command comes from isn't in the Windows menu's layout, but each of its items
//! says it with its canonical verb: a registry verb's name, a packaged command's `{CLSID}`. That
//! is learned the first time the command shows in a whole menu and remembered in the settings
//! (`menu_pin_owners`), with the item kinds a packaged command is for (its manifest, and the
//! menus it was seen in). Other items (an extension's, which usually have no verb) are found by
//! reading every extension once, in the background, which is also where each extension's time
//! goes in the log, so a slow one can be named. Commands Windows decides on by itself
//! (`AppliesTo`) are left to the whole menu.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::Context;

use super::windows_menu::{find_pinned, partly_read_may_have, pin_key, tell_apart, typed_pin_key};
use super::{ContextMenu, MenuEntry};
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::settings::SettingsStore;
use crate::shell::{COMMAND_OWNER, HandlerKind, MenuHandler, VERB_OWNER, kind_matches};
use crate::shell::{ShellError, ShellMenu, ShellMenuEntry};

/// A pinned command learned to come from none of the sources read on their own.
pub(crate) const NO_OWNER: &str = "-";

/// Owners (`menu_pin_owners` values) the last check found registered on this PC no more, so the
/// next menu, of any kind of item, doesn't draw their pinned rows ahead: the answer of a menu is
/// kept for the next, and read only by the menu's background thread, never from the disk or the
/// registry on the UI thread. Not saved: it is found again with the first menu after a start, and
/// an owner registered again is taken out of it by the next check.
static ABSENT: parking_lot::Mutex<std::collections::BTreeSet<String>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

fn is_absent(owner: &str) -> bool {
    ABSENT.lock().contains(owner)
}

/// The pinned commands whose program the last check found gone from this PC.
pub(super) fn absent_pins(settings: &crate::settings::Settings) -> Vec<String> {
    (settings.menu_pinned.iter())
        .filter(|key| {
            let owner = settings.menu_pin_owners.get(*key);
            owner.is_some_and(|owner| is_absent(owner))
        })
        .cloned()
        .collect()
}

/// Forgets what the checks found, for a test that shares its process with others.
#[cfg(test)]
pub(crate) fn forget_absent() {
    ABSENT.lock().clear();
}

/// Of the pinned commands' owners `owned` (pin key, owner), the ones whose program is not on this
/// PC any more, and so have no row, and the ones that are, which are taken out of [`ABSENT`].
///
/// What is told apart, and what is not: a context menu extension (its owner is a class id) is
/// registered if one of the `found` handlers for these items is it, or its class is; a packaged
/// app's command (`command:{CLSID}`) if its class is registered by a package. A program that is
/// installed but adds nothing for these items is registered, so its row stays, greyed. A registry
/// command (`verb:<name>`) is never taken for gone: the verb is listed only where Windows doesn't
/// decide on it (`AppliesTo`), so not being listed says nothing, and its key may be under any class.
/// Background thread.
fn unregistered(
    shell: &dyn crate::shell::Shell,
    owned: &[(String, String)],
    found: &[MenuHandler],
) -> Vec<String> {
    let mut gone: Vec<String> = Vec::new();
    let mut here: Vec<String> = Vec::new();
    for (_, owner) in owned {
        if gone.contains(owner) || here.contains(owner) {
            continue;
        }
        let class = if let Some(clsid) = owner.strip_prefix(COMMAND_OWNER) {
            clsid
        } else if is_clsid(owner) {
            if found
                .iter()
                .any(|h| h.kind == HandlerKind::Extension && h.clsid.eq_ignore_ascii_case(owner))
            {
                here.push(owner.clone());
                continue;
            }
            owner
        } else {
            continue;
        };
        if shell.com_class_registered(class) {
            here.push(owner.clone());
        } else {
            gone.push(owner.clone());
        }
    }
    let mut absent = ABSENT.lock();
    for owner in &here {
        absent.remove(owner);
    }
    absent.extend(gone.iter().cloned());
    drop(absent);
    gone
}

/// The sources to read on their own for a menu's pinned commands `owned` (pin key, owner), with
/// the owners found to be gone (`unregistered`: not read, they have nothing to read) and the kind
/// of the items. `flags` is whether Shift's commands show, and whether "Send to" is read too.
/// Background thread.
fn sources_to_read(
    shell: &dyn crate::shell::Shell,
    paths: &[PathBuf],
    background: bool,
    (extended, send_to): (bool, bool),
    owned: &[(String, String)],
    types: &std::collections::BTreeMap<String, Vec<String>>,
) -> (Vec<MenuHandler>, Vec<String>, Option<String>) {
    let found = shell
        .shell_menu_handlers(paths, background)
        .unwrap_or_default();
    // Which programs of the pinned commands are on this PC at all, from the handlers just listed
    // and, for those not among them, two registry keys read here, not on the UI thread.
    let gone = unregistered(shell, owned, &found);
    let is_owner = |owner: &str| {
        owned.iter().any(|(_, o)| o.eq_ignore_ascii_case(owner))
            && !gone.iter().any(|g| g.eq_ignore_ascii_case(owner))
    };
    let mut wanted: Vec<MenuHandler> = found
        .into_iter()
        .filter(|h| match h.kind {
            HandlerKind::Verb { extended: only } => !only || extended,
            _ => true,
        })
        .filter(|h| is_owner(&h.owner()) || (send_to && h.is_send_to()))
        .collect();
    if send_to && !wanted.iter().any(MenuHandler::is_send_to) {
        wanted.push(MenuHandler::send_to());
    }
    // Packaged commands: by the item kinds they are for.
    let kind = shell.shell_menu_kind(paths, background);
    for (_, owner) in owned {
        if let Some(clsid) = owner.strip_prefix(COMMAND_OWNER)
            && !gone.contains(owner)
            && let Some(kind) = &kind
            && types.get(owner).is_some_and(|t| kind_matches(t, kind))
            && !wanted.iter().any(|h| h.owner().eq_ignore_ascii_case(owner))
        {
            wanted.push(MenuHandler::command(clsid));
        }
    }
    (wanted, gone, kind)
}

/// One source's menu, as it arrives.
type PartResult = Result<(ShellMenu, Duration), ShellError>;

/// What comes back about the Windows menu for an open context menu.
pub(crate) enum ShellMenuEvent {
    /// The whole menu, for "Show more options".
    Whole {
        request: u64,
        result: Result<ShellMenu, ShellError>,
    },
    /// Pinned commands that will show (their sources are being read): drawn now.
    Coming {
        request: u64,
        keys: Vec<String>,
        /// Pinned commands whose program isn't on this PC any more: no row, not even a greyed one.
        absent: Vec<String>,
    },
    /// One source's menu, read on its own for a pinned command.
    Part {
        request: u64,
        name: String,
        /// The source's owner string (`MenuHandler::owner`), to match pinned commands to it.
        owner: String,
        /// The kind of item the menu is for (`platform/src/windows/menu_parts.rs`), for an
        /// extension to note where its pinned commands show.
        kind: Option<String>,
        result: PartResult,
    },
    /// Pinned commands of extensions that showed, or didn't, for a kind of item
    /// (pin key, kind, shown).
    PinSeen(Vec<(String, String, bool)>),
    /// Where pinned commands come from (pin key, owner).
    PinOwners(Vec<(String, String)>),
    /// Item kinds packaged commands are for (owner, kinds), added to what is known.
    PinTypes(Vec<(String, Vec<String>)>),
    /// A submenu filled only when opened (`explorer/menu/lazy.rs`).
    Submenu(super::lazy::Filled),
    /// A packaged app's command for these items, read on its own beside the whole menu (#809):
    /// its class id and its menu.
    Packaged {
        request: u64,
        clsid: String,
        result: PartResult,
    },
    /// No packaged app's command comes any more for this whole menu.
    PackagedDone { request: u64 },
    /// The file types under a folder's "New" were read (`explorer/menu/new_types.rs`, #735).
    NewTypes(Box<super::new_types::NewRead>),
    /// The apps Windows offers for a file's type were read for the "Open with" submenu of the
    /// context menu `menu` (its serial; `explorer/menu/open_with.rs`, #821).
    TypeApps {
        menu: u64,
        apps: Vec<crate::shell::TypeApp>,
    },
    /// The programs' own icons of the apps added in Settings and of the user's commands, for the
    /// rows of the context menu `menu` (its serial; `explorer/menu/open_with.rs`), by the row's
    /// command.
    AddedAppIcons {
        menu: u64,
        icons: Vec<(super::MenuCommand, arke_core::thumbs::Thumbnail)>,
    },
    /// One drag-and-drop handler's menu for a drop menu (`explorer/menu/drop_parts.rs`), the
    /// handler `order`th in its folder's list.
    DropPart {
        request: u64,
        order: usize,
        name: String,
        result: super::drop_parts::DropPartResult,
    },
}

impl Explorer {
    /// The menu just opened: read the sources of its pinned commands on their own, beside the
    /// whole menu (`request` is that whole menu's id).
    pub(super) fn request_menu_parts(
        &self,
        menu: &mut ContextMenu,
        request: u64,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let owned: Vec<(String, String)> = settings
            .menu_pinned
            .iter()
            .filter(|key| !menu.hides_name(key))
            .filter_map(|key| {
                settings
                    .menu_pin_owners
                    .get(key)
                    .filter(|o| !o.is_empty() && *o != NO_OWNER)
                    .map(|o| (key.clone(), o.clone()))
            })
            .collect();
        let types = settings.menu_pin_types.clone();
        let seen = settings.menu_pin_seen.clone();
        let Some((paths, background)) = self.menu_paths(menu) else {
            return;
        };
        // "Send to" is read on its own for every menu on items: the host lists it from its
        // folder in a few ms, and it takes the place of Windows' own under "Show more options"
        // (#278).
        let send_to = !background;
        if owned.is_empty() && !send_to {
            return;
        }
        let extended = menu.extended;
        menu.parts_request = Some(request);
        // Rows known to show for this kind of item are drawn now, with the menu, from what was
        // seen before (#325: they came a moment after it, once the registry had been read).
        // The sources still say, and a row that doesn't show this time is greyed.
        // Not the ones a menu already found to be of a program that is gone (`ABSENT`), so they
        // don't flash up before the check below finds that out again.
        let ahead: Vec<(String, String)> = owned
            .iter()
            .filter(|(_, owner)| !is_absent(owner))
            .cloned()
            .collect();
        let now = crate::shell::item_kind_known(menu.targets.first(), background)
            .map_or_else(Vec::new, |kind| drawn_now(&ahead, &types, &seen, &kind));
        if !now.is_empty() {
            menu.apart = ahead
                .iter()
                .filter(|(key, owner)| owner.starts_with(COMMAND_OWNER) && now.contains(key))
                .map(|(key, _)| key.clone())
                .collect();
            menu.coming = now;
            let pinned = SettingsStore::global(cx)
                .read(cx)
                .settings
                .menu_pinned
                .clone();
            menu.sync_pinned(&pinned);
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("menu-extensions", move || {
            let (wanted, gone, kind) = sources_to_read(
                shell.as_ref(),
                &paths,
                background,
                (extended, send_to),
                &owned,
                &types,
            );
            let keys = with_source(&owned, &wanted, &seen, kind.as_deref());
            let absent: Vec<String> = owned
                .iter()
                .filter(|(_, owner)| gone.contains(owner))
                .map(|(key, _)| key.clone())
                .collect();
            // Sent even when empty: it also greys rows drawn when the menu opened that have no
            // source here this time.
            let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Coming {
                request,
                keys,
                absent,
            }));
            for handler in wanted {
                let (shell, tx, paths) = (Arc::clone(&shell), tx.clone(), paths.clone());
                // Where its pinned rows show, to draw them with the menu next time: an
                // extension's, and a registry command's (not one shown only with Shift held).
                let noted = match handler.kind {
                    HandlerKind::Extension => true,
                    HandlerKind::Verb { extended: only } => !only && !extended,
                    HandlerKind::Command => false,
                };
                let kind = noted.then(|| kind.clone()).flatten();
                spawn_thread("menu-extension", move || {
                    let result =
                        shell.shell_menu_handler(&paths, background, extended, &handler, request);
                    let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Part {
                        request,
                        owner: handler.owner(),
                        name: handler.name,
                        kind,
                        result,
                    }));
                });
            }
        });
    }

    /// Pinned commands that will show: their rows go in now, ahead of their sources.
    fn handle_menu_coming(
        &mut self,
        request: u64,
        keys: Vec<String>,
        absent: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.parts_request == Some(request))
        else {
            return;
        };
        // A program that is gone leaves no row, and isn't drawn ahead for these items next time.
        let drawn: Vec<String> = absent
            .iter()
            .filter(|key| menu.read_pin(key).is_none())
            .cloned()
            .collect();
        menu.drop_absent(&drawn);
        note_pins(menu, drawn, false, cx);
        // Rows drawn with the menu stay as they are where they still have a source; the others
        // are greyed.
        let gone: Vec<String> = menu
            .coming
            .iter()
            .filter(|k| !keys.contains(k))
            .cloned()
            .collect();
        let gone = menu.drop_coming(&gone);
        note_pins(menu, gone, false, cx);
        for key in keys {
            // Not one the whole Windows menu, in already, doesn't have: it was never drawn.
            if !menu.coming.contains(&key) && menu.may_come(&key) {
                menu.coming.push(key);
            }
        }
        sync_pins(menu, cx);
        cx.notify();
    }

    /// One source's menu arrived: its pinned commands go up top unless the whole menu is
    /// already in.
    fn handle_menu_part(
        &mut self,
        request: u64,
        name: &str,
        owner: &str,
        kind: Option<String>,
        result: PartResult,
        cx: &mut Context<Self>,
    ) {
        // The pinned commands this source was expected to show.
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let expected: Vec<String> = settings
            .menu_pin_owners
            .iter()
            .filter(|(_, o)| o.eq_ignore_ascii_case(owner))
            .map(|(key, _)| key.clone())
            .collect();
        let (part, took) = match result {
            Ok(part) => part,
            Err(e) => {
                log::info!("menu extension {name}: {e}");
                // Gone (an app uninstalled) or failing: its rows drawn ahead are greyed, unless
                // the whole Windows menu has them.
                if let Some(menu) = self
                    .context_menu
                    .open
                    .as_mut()
                    .filter(|m| m.parts_request == Some(request))
                {
                    let gone = menu.drop_coming(&expected);
                    note_pins(menu, gone, false, cx);
                    sync_pins(menu, cx);
                    cx.notify();
                }
                return;
            }
        };
        log::info!("menu extension {name}: {} ms", took.as_millis());
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.parts_request == Some(request))
        else {
            self.services.shell.release_shell_menu(part.session);
            return;
        };
        let mut entries: Vec<MenuEntry> = named_as_pinned(part.entries, owner, &expected)
            .into_iter()
            .map(|e| MenuEntry::from_shell_in(e, &[], Some(part.session)))
            .collect();
        tell_apart(&mut entries, &settings.menu_pinned, &menu.pin_verbs);
        menu.apart.retain(|key| !expected.contains(key));
        // Rows drawn ahead that this source turned out not to have (hidden for these items).
        // Only what was read in full says so: a submenu cut short or left to fill may still have
        // them, and taking that for "not shown here" kept them from being drawn ahead next time
        // (#278); the rest of a source read partly does say so (#1290).
        let (shown, missing): (Vec<String>, Vec<String>) = expected
            .into_iter()
            .partition(|key| find_pinned(&entries, key).is_some());
        let missing: Vec<String> = missing
            .into_iter()
            .filter(|key| !part.partial || !partly_read_may_have(&entries, key))
            .collect();
        let gone = menu.drop_coming(&missing);
        note_pins(menu, gone, false, cx);
        // Where its rows can be drawn ahead next time.
        if owner.starts_with(COMMAND_OWNER) {
            note_pins(menu, shown, true, cx);
        } else if let Some(kind) = kind {
            let seen = shown
                .into_iter()
                .map(|key| (key, kind.clone(), true))
                .chain(missing.into_iter().map(|key| (key, kind.clone(), false)))
                .collect();
            cx.defer(move |cx| note_pin_seen(seen, cx));
        }
        if owner.eq_ignore_ascii_case(crate::shell::SEND_TO)
            && let Some(MenuEntry::Submenu {
                label, children, ..
            }) = entries.first()
        {
            menu.send_to = Some((label.clone(), children.clone()));
            menu.apply_send_to();
        }
        menu.parts.push((part.session, entries));
        sync_pins(menu, cx);
        self.run_pending_pin(cx);
        self.fill_lazy_for_pins(cx);
        cx.notify();
    }

    /// A packaged app's command for the menu's items, read on its own (#809): kept until the
    /// whole Windows menu is in, then put under "More options" unless that menu has it already.
    /// Its rows run in its own menu, released with the others when the menu closes.
    fn handle_packaged(
        &mut self,
        request: u64,
        clsid: String,
        result: PartResult,
        cx: &mut Context<Self>,
    ) {
        let Ok((part, took)) = result else {
            return;
        };
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.shell_request == Some(request) || m.whole_request == Some(request))
        else {
            self.services.shell.release_shell_menu(part.session);
            return;
        };
        if part.entries.is_empty() {
            // Not shown for these items.
            self.services.shell.release_shell_menu(part.session);
            return;
        }
        log::info!("menu packaged command {clsid}: {} ms", took.as_millis());
        let entries: Vec<MenuEntry> = part
            .entries
            .into_iter()
            .map(|e| MenuEntry::from_shell_in(e, &[], Some(part.session)))
            .collect();
        menu.parts.push((part.session, entries.clone()));
        menu.packaged.push((clsid, entries));
        if menu.whole_request == Some(request) {
            menu.add_packaged();
            // It may have a pinned command nothing else brought (#3054).
            sync_pins(menu, cx);
            self.run_pending_pin(cx);
            self.run_picked(cx);
            self.fill_lazy_for_pins(cx);
            cx.notify();
        }
    }

    /// Every packaged command for the menu was read, after the whole Windows menu: an item still
    /// waited for isn't there this time.
    fn handle_packaged_done(&mut self, request: u64, cx: &mut Context<Self>) {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.whole_request == Some(request))
        else {
            return;
        };
        if menu.all_items_in() {
            menu.refresh_inline();
            menu.close_gone();
            cx.notify();
        }
    }

    /// The whole menu is in: learn, in the background, where each pinned command in it comes
    /// from, for the ones not known yet, and the item kind packaged ones showed for.
    pub(super) fn learn_pin_owners(
        &self,
        menu: &ContextMenu,
        request: u64,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mut unknown: Vec<(String, Option<String>)> = Vec::new();
        let mut packaged: Vec<String> = Vec::new();
        let shown = settings.menu_pinned.iter();
        for key in shown.filter(|key| !menu.hides_name(key)) {
            let Some(entry) = menu.find_read(key) else {
                continue;
            };
            // A whole submenu has no verb: the extension whose menu has it is found by reading
            // them, as for an extension's item.
            let verb = match entry {
                MenuEntry::Item(item) => item.verb.clone(),
                _ => None,
            };
            match settings.menu_pin_owners.get(key).map(String::as_str) {
                None | Some("") => unknown.push((key.clone(), verb)),
                Some(owner) if owner.starts_with(COMMAND_OWNER) => {
                    packaged.push(owner.to_string());
                }
                Some(_) => {}
            }
        }
        let Some((paths, background)) = self.menu_paths(menu) else {
            return;
        };
        if unknown.is_empty() && packaged.is_empty() {
            return;
        }
        // A menu opened with Shift also has commands that show only with it.
        let extended = menu.extended;
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("menu-learn", move || {
            let kind = shell.shell_menu_kind(&paths, background);
            let (owners, mut types) =
                find_owners(shell.as_ref(), &paths, background, &unknown, request);
            if let Some(kind) = &kind {
                // Extensions' and registry commands learned in this menu showed for this kind
                // of item: their rows are drawn ahead for it from now on.
                let seen: Vec<(String, String, bool)> = owners
                    .iter()
                    .filter(|(_, o)| is_clsid(o) || (o.starts_with(VERB_OWNER) && !extended))
                    .map(|(key, _)| (key.clone(), kind.clone(), true))
                    .collect();
                if !seen.is_empty() {
                    let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::PinSeen(seen)));
                }
            }
            if let Some(kind) = kind {
                let learned = owners
                    .iter()
                    .filter(|(_, o)| o.starts_with(COMMAND_OWNER))
                    .map(|(_, o)| o.clone());
                for owner in packaged.into_iter().chain(learned) {
                    types.push((owner, vec![kind.clone()]));
                }
            }
            if !owners.is_empty() {
                let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::PinOwners(owners)));
            }
            if !types.is_empty() {
                let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::PinTypes(types)));
            }
        });
    }

    /// The Windows menu or a source's menu arrived, or what was learned about pinned commands.
    pub(crate) fn handle_shell_menu_event(
        &mut self,
        event: ShellMenuEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(event) = self.keep_for_early_menu(event) else {
            return;
        };
        match event {
            ShellMenuEvent::Whole { request, result } => {
                self.handle_shell_menu(request, result, cx);
            }
            ShellMenuEvent::Coming {
                request,
                keys,
                absent,
            } => self.handle_menu_coming(request, keys, absent, cx),
            ShellMenuEvent::Part {
                request,
                name,
                owner,
                kind,
                result,
            } => self.handle_menu_part(request, &name, &owner, kind, result, cx),
            ShellMenuEvent::PinSeen(seen) => note_pin_seen(seen, cx),
            ShellMenuEvent::Submenu(filled) => self.handle_submenu_filled(filled, cx),
            ShellMenuEvent::Packaged {
                request,
                clsid,
                result,
            } => self.handle_packaged(request, clsid, result, cx),
            ShellMenuEvent::PackagedDone { request } => self.handle_packaged_done(request, cx),
            ShellMenuEvent::NewTypes(read) => self.new_types_read(*read, cx),
            ShellMenuEvent::TypeApps { menu, apps } => self.handle_type_apps(menu, apps, cx),
            ShellMenuEvent::AddedAppIcons { menu, icons } => {
                self.handle_added_app_icons(menu, icons, cx);
            }
            ShellMenuEvent::DropPart {
                request,
                order,
                name,
                result,
            } => self.handle_drop_part(request, order, &name, result, cx),
            // Remembers where pinned commands come from.
            ShellMenuEvent::PinOwners(owners) => {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| s.menu_pin_owners.extend(owners), cx);
                });
            }
            ShellMenuEvent::PinTypes(types) => {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| add_pin_types(&mut s.menu_pin_types, types), cx);
                });
            }
        }
    }

    /// Items and whether it's the folder background, as the Windows menu is read for `menu`.
    pub(super) fn menu_paths(&self, menu: &ContextMenu) -> Option<(Vec<PathBuf>, bool)> {
        let background = menu.targets.is_empty();
        let paths: Vec<PathBuf> = if background {
            self.current_path().map(PathBuf::from).into_iter().collect()
        } else {
            menu.targets.iter().map(|(p, _)| p.clone()).collect()
        };
        (!paths.is_empty()).then_some((paths, background))
    }
}

/// A registry command Windows names itself, as "Run as administrator" (`runas`): the registry
/// has no label for it, so its own menu calls it by the verb. It is the pinned command learned
/// to come from it, named as in the whole Windows menu (#325: taken for missing, its row went
/// until the whole menu was in).
fn named_as_pinned(
    mut entries: Vec<ShellMenuEntry>,
    owner: &str,
    expected: &[String],
) -> Vec<ShellMenuEntry> {
    let (Some(verb), [key]) = (owner.strip_prefix(VERB_OWNER), expected) else {
        return entries;
    };
    if key.contains(" › ") {
        return entries;
    }
    for entry in &mut entries {
        if let ShellMenuEntry::Item { label, .. } = entry
            && label.eq_ignore_ascii_case(verb)
        {
            label.clone_from(key);
        }
    }
    entries
}

/// Draws the pinned commands of `menu` by what has been read so far. One drawn ahead that can't
/// come any more is greyed in its place, what is open below it closed, and isn't expected in the
/// next menu.
pub(super) fn sync_pins(menu: &mut ContextMenu, cx: &mut gpui::App) {
    let pinned = SettingsStore::global(cx)
        .read(cx)
        .settings
        .menu_pinned
        .clone();
    menu.tell_apart(&pinned);
    let missing: Vec<String> = menu
        .coming
        .iter()
        .filter(|key| menu.read_pin(key).is_none() && !menu.may_come(key))
        .cloned()
        .collect();
    let gone = menu.drop_coming(&missing);
    note_pins(menu, gone, false, cx);
    menu.sync_pinned(&pinned);
    menu.close_gone();
}

/// Notes for the next menu of the same kind of item whether the pinned commands `keys` are in this
/// one: what is `shown` is drawn ahead there, what isn't (and wasn't read from elsewhere) is not.
fn note_pins(menu: &ContextMenu, keys: Vec<String>, shown: bool, cx: &mut gpui::App) {
    if keys.is_empty() {
        return;
    }
    let background = menu.targets.is_empty();
    let Some(kind) = crate::shell::item_kind_known(menu.targets.first(), background) else {
        return;
    };
    let owners = &SettingsStore::global(cx).read(cx).settings.menu_pin_owners;
    let seen: Vec<(String, String, bool)> = keys
        .into_iter()
        .filter(|key| shown || menu.read_pin(key).is_none())
        .map(|key| {
            let packaged = owners
                .get(&key)
                .is_some_and(|owner| owner.starts_with(COMMAND_OWNER));
            if packaged {
                (key, not_here(&kind), !shown)
            } else {
                (key, kind.clone(), shown)
            }
        })
        .collect();
    if !seen.is_empty() {
        cx.defer(move |cx| note_pin_seen(seen, cx));
    }
}

/// How `menu_pin_seen` has that a packaged app's command wasn't there for items of `kind` the last
/// time, though its app registered it for them. `kind` itself doesn't start like this.
fn not_here(kind: &str) -> String {
    format!("!{kind}")
}

/// Pinned commands (pin key, owner) to draw as a menu for items of `kind` opens: a packaged
/// command registered for that kind unless it was missing there last time, any other seen there
/// last time.
fn drawn_now(
    owned: &[(String, String)],
    types: &std::collections::BTreeMap<String, Vec<String>>,
    seen: &std::collections::BTreeMap<String, Vec<String>>,
    kind: &str,
) -> Vec<String> {
    owned
        .iter()
        .filter(|(key, owner)| {
            let packaged = owner.starts_with(COMMAND_OWNER);
            (!packaged || types.get(owner).is_some_and(|t| kind_matches(t, kind)))
                && was_there(seen, key, packaged, kind)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Of the pinned commands `owned` (pin key, owner), the ones to draw ahead of their sources, of
/// which `wanted` are here, for items of `kind`: a packaged command (its app registered it for
/// this kind of item) unless it was missing there last time, and an extension's or a registry
/// command where it showed for this kind of item last time. Neither of those is sure to show from
/// being listed: an extension decides for itself, and Windows leaves a registry command out where
/// it doesn't apply ("Run as administrator" listed for a zip, #325). Drawn ahead there, the row
/// came a moment after the menu and went again, on every menu.
fn with_source(
    owned: &[(String, String)],
    wanted: &[MenuHandler],
    seen: &std::collections::BTreeMap<String, Vec<String>>,
    kind: Option<&str>,
) -> Vec<String> {
    owned
        .iter()
        .filter(|(key, owner)| {
            wanted.iter().any(|handler| {
                let packaged = handler.kind == HandlerKind::Command;
                handler.owner().eq_ignore_ascii_case(owner)
                    && kind.map_or(packaged, |kind| was_there(seen, key, packaged, kind))
            })
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Whether pinned command `key` is expected for items of `kind` by what was `seen` last time: a
/// `packaged` app's unless it was missing, any other only if it showed.
fn was_there(
    seen: &std::collections::BTreeMap<String, Vec<String>>,
    key: &str,
    packaged: bool,
    kind: &str,
) -> bool {
    if packaged {
        !seen_for(seen, key, &not_here(kind))
    } else {
        seen_for(seen, key, kind)
    }
}

/// Whether pinned command `key` showed for items of `kind` last time.
fn seen_for(seen: &std::collections::BTreeMap<String, Vec<String>>, key: &str, kind: &str) -> bool {
    seen.get(key)
        .is_some_and(|kinds| kinds.iter().any(|k| k.eq_ignore_ascii_case(kind)))
}

/// Notes for which kinds of item extensions' pinned commands showed (pin key, kind, shown),
/// saving only a change.
fn note_pin_seen(seen: Vec<(String, String, bool)>, cx: &mut gpui::App) {
    let known = &SettingsStore::global(cx).read(cx).settings.menu_pin_seen;
    let has = |key: &str, kind: &str| {
        known
            .get(key)
            .is_some_and(|kinds| kinds.iter().any(|k| k.eq_ignore_ascii_case(kind)))
    };
    let changes: Vec<(String, String, bool)> = seen
        .into_iter()
        .filter(|(key, kind, shown)| has(key, kind) != *shown)
        .collect();
    if changes.is_empty() {
        return;
    }
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                for (key, kind, shown) in changes {
                    // Only commands still pinned (one unpinned meanwhile is forgotten).
                    if !s.menu_pinned.contains(&key) {
                        continue;
                    }
                    let kinds = s.menu_pin_seen.entry(key.clone()).or_default();
                    kinds.retain(|k| !k.eq_ignore_ascii_case(&kind));
                    if shown {
                        kinds.push(kind);
                    } else if kinds.is_empty() {
                        s.menu_pin_seen.remove(&key);
                    }
                }
            },
            cx,
        );
    });
}

/// Adds item kinds to what is known of packaged commands, each kind once.
fn add_pin_types(
    known: &mut std::collections::BTreeMap<String, Vec<String>>,
    types: Vec<(String, Vec<String>)>,
) {
    for (owner, kinds) in types {
        let have = known.entry(owner).or_default();
        for kind in kinds {
            if !have.iter().any(|k| k.eq_ignore_ascii_case(&kind)) {
                have.push(kind);
            }
        }
    }
}

/// Owners learned (pin key, owner) and packaged commands' item types (owner, types).
type Learned = (Vec<(String, String)>, Vec<(String, Vec<String>)>);

/// Where each of `keys` (pin key, canonical verb) comes from: a packaged command by its
/// `{CLSID}` verb (with the item types its manifest names), a registry command by a verb the
/// registry has for these items, else the extension whose menu has it, read all at once
/// ([`NO_OWNER`] when none has it). Logs each extension's time. Background thread.
#[expect(
    clippy::too_many_lines,
    reason = "three lookups in order, sharing what is still unplaced"
)]
fn find_owners(
    shell: &dyn crate::shell::Shell,
    paths: &[PathBuf],
    background: bool,
    keys: &[(String, Option<String>)],
    group: u64,
) -> Learned {
    // Set when a lookup failed or timed out: what it would have found is unknown, so the
    // commands still unplaced must be asked again next time, not remembered as ownerless.
    let mut incomplete = false;
    let found = shell
        .shell_menu_handlers(paths, background)
        .unwrap_or_else(|_| {
            incomplete = true;
            Vec::new()
        });
    let mut owners: Vec<(String, String)> = Vec::new();
    let mut types: Vec<(String, Vec<String>)> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for (key, verb) in keys {
        let verb = verb.as_deref().unwrap_or_default().trim();
        if is_clsid(verb) {
            let owner = format!("{COMMAND_OWNER}{verb}");
            types.push((owner.clone(), shell.packaged_item_types(verb)));
            owners.push((key.clone(), owner));
        } else if let Some(h) = found.iter().find(|h| {
            matches!(h.kind, HandlerKind::Verb { .. })
                && !verb.is_empty()
                && h.name.eq_ignore_ascii_case(verb)
        }) {
            owners.push((key.clone(), h.owner()));
        } else {
            rest.push(key.clone());
        }
    }
    if rest.is_empty() {
        return (owners, types);
    }
    let extensions: Vec<MenuHandler> = found
        .into_iter()
        .filter(|h| h.kind == HandlerKind::Extension)
        .collect();
    let results = read_parts(shell, paths, background, extensions, group);
    let mut times = Vec::new();
    for (handler, result) in results {
        match result {
            Ok((menu, took)) => {
                times.push(format!("{} {} ms", handler.name, took.as_millis()));
                let mut have = Vec::new();
                pin_keys(&menu.entries, &[], &mut have);
                for key in &rest {
                    if have.contains(key) && !owners.iter().any(|(k, _)| k == key) {
                        owners.push((key.clone(), handler.owner()));
                    }
                }
                shell.release_shell_menu(menu.session);
            }
            Err(e) => {
                incomplete = true;
                times.push(format!("{} failed ({e})", handler.name));
            }
        }
    }
    // Still unknown: a command in a packaged command's own submenu (NanaZip, WinRAR), which has
    // no verb in the Windows menu. Each packaged command for this kind of item is read once.
    let left: Vec<&String> = rest
        .iter()
        .filter(|key| !owners.iter().any(|(k, _)| k == *key))
        .collect();
    let kind = if left.is_empty() {
        None
    } else {
        shell.shell_menu_kind(paths, background)
    };
    if !left.is_empty() && kind.is_none() {
        incomplete = true;
    }
    if let Some(kind) = kind {
        let commands: Vec<MenuHandler> = shell
            .packaged_commands(&kind)
            .iter()
            .map(|clsid| MenuHandler::command(clsid))
            .collect();
        for (handler, result) in read_parts(shell, paths, background, commands, group) {
            let Ok((menu, took)) = result else {
                incomplete = true;
                continue;
            };
            times.push(format!("{} {} ms", handler.clsid, took.as_millis()));
            let mut have = Vec::new();
            pin_keys(&menu.entries, &[], &mut have);
            for key in &left {
                if have.contains(key) && !owners.iter().any(|(k, _)| k == *key) {
                    let owner = handler.owner();
                    types.push((owner.clone(), shell.packaged_item_types(&handler.clsid)));
                    owners.push(((*key).clone(), owner));
                }
            }
            shell.release_shell_menu(menu.session);
        }
    }
    log::info!(
        "menu extensions for {}: {}",
        paths
            .first()
            .map_or_else(String::new, |p| p.display().to_string()),
        times.join(", ")
    );
    // Absent everywhere only counts when every lookup completed.
    for key in rest.into_iter().filter(|_| !incomplete) {
        if !owners.iter().any(|(k, _)| *k == key) {
            owners.push((key, NO_OWNER.to_string()));
        }
    }
    (owners, types)
}

/// Reads each source's menu on its own, all at once.
fn read_parts(
    shell: &dyn crate::shell::Shell,
    paths: &[PathBuf],
    background: bool,
    handlers: Vec<MenuHandler>,
    group: u64,
) -> Vec<(MenuHandler, PartResult)> {
    std::thread::scope(|scope| {
        let reads: Vec<_> = handlers
            .into_iter()
            .map(|handler| {
                scope.spawn(move || {
                    let result =
                        shell.shell_menu_handler(paths, background, false, &handler, group);
                    (handler, result)
                })
            })
            .collect();
        reads.into_iter().filter_map(|r| r.join().ok()).collect()
    })
}

/// A `{...}` class id, as a packaged command's canonical verb.
fn is_clsid(s: &str) -> bool {
    s.len() == 38 && s.starts_with('{') && s.ends_with('}')
}

/// Pin keys of every command and submenu in `entries` (as [`MenuEntry::from_shell_in`] makes
/// them).
fn pin_keys(entries: &[ShellMenuEntry], parent: &[&str], out: &mut Vec<String>) {
    for entry in entries {
        match entry {
            ShellMenuEntry::Item { label, .. } => {
                let mut path = parent.to_vec();
                path.push(label);
                let key = pin_key(&path);
                // Either may be the pinned one (`tell_apart`).
                out.extend(typed_pin_key(&key, label));
                out.push(key);
            }
            ShellMenuEntry::Submenu {
                label, children, ..
            } => {
                let mut path = parent.to_vec();
                path.push(label);
                out.push(pin_key(&path));
                pin_keys(children, &path, out);
            }
            ShellMenuEntry::Separator => {}
        }
    }
}
