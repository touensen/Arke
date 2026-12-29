// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Windows menu under "Show more options": asked for from the menu host as the menu opens,
//! put in place when it comes, its commands pinned to the top, and its items run.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui::{AnyWindowHandle, Context, Pixels, Point, Window};

use super::parts::sync_pins;
use super::recall::grey;
use super::submenus::main_rows;
use super::{
    ContextMenu, MenuCommand, MenuEntry, MenuItem, ShellMenuEvent, error_line, item, next_request,
    placeholder, text_row,
};
use crate::assets::Icon;
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::menu_entries::command_def;
use crate::settings::SettingsStore;
use crate::shell::{MenuHandler, ShellMenu, ShellMenuEntry};

impl ContextMenu {
    /// Of the pinned commands `keys`, the ones drawn ahead (`coming`) turned out not to be
    /// offered: their rows are greyed from the next [`Self::sync_pinned`] on, and a click waiting
    /// on one is dropped. Returns them.
    pub(super) fn drop_coming(&mut self, keys: &[String]) -> Vec<String> {
        let (gone, coming): (Vec<String>, Vec<String>) = std::mem::take(&mut self.coming)
            .into_iter()
            .partition(|key| keys.contains(key));
        self.coming = coming;
        self.apart.retain(|key| !gone.contains(key));
        if self.pending.as_ref().is_some_and(|key| gone.contains(key)) {
            self.pending = None;
        }
        self.gone_pins.extend(gone.iter().cloned());
        gone
    }

    /// The program of the pinned commands `keys` is not on this PC any more: their rows go, not
    /// greyed as one of a program that is there but adds nothing for these items. One the whole
    /// Windows menu has is still shown ([`Self::read_pin`]). The pinned setting is not touched.
    pub(super) fn drop_absent(&mut self, keys: &[String]) {
        self.coming.retain(|key| !keys.contains(key));
        self.apart.retain(|key| !keys.contains(key));
        self.gone_pins.retain(|key| !keys.contains(key));
        self.absent.extend(keys.iter().cloned());
        if self.pending.as_ref().is_some_and(|key| keys.contains(key)) {
            self.pending = None;
        }
    }

    /// The row of pinned command `key` as read: from the whole Windows menu once it's in, until
    /// then from the sources read on their own.
    pub(super) fn read_pin(&self, key: &str) -> Option<&MenuEntry> {
        if let Some(row) = self.find_read(key) {
            return Some(self.submenu_apart(row).unwrap_or(row));
        }
        let rows = self.parts.iter().flat_map(|(_, entries)| entries);
        find_pinned_as(rows, key, self.pin_verbs.get(key).map(String::as_str))
    }

    /// Tells what was read apart where only the type of file it makes differs ([`tell_apart`]).
    pub(super) fn tell_apart(&mut self, pinned: &[String]) {
        let verbs = &self.pin_verbs;
        if let Some(rows) = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        ) {
            tell_apart(rows, pinned, verbs);
        }
        for (_, rows) in &mut self.parts {
            tell_apart(rows, pinned, verbs);
        }
    }

    /// The submenu that `row`, a plain item in the whole Windows menu, is where its program was
    /// read on its own. Some extensions make their submenu only for the first that asks: the row
    /// of an office suite's lost its arrow, and did nothing, once the whole menu was in (#2594).
    fn submenu_apart(&self, row: &MenuEntry) -> Option<&MenuEntry> {
        let MenuEntry::Item(MenuItem { pin: Some(key), .. }) = row else {
            return None;
        };
        let mut rows = self.parts.iter().flat_map(|(_, entries)| entries);
        rows.find(|row| {
            matches!(row, MenuEntry::Submenu { .. }) && entry_pin(row) == Some(key.as_str())
        })
    }

    /// Whether the pin `key` is on another command than the one with `verb`: both show here
    /// under one name (#2445).
    pub(super) fn pins_another(&self, key: &str, verb: Option<&str>) -> bool {
        let Some(verb) = verb else {
            return false;
        };
        self.read_pin(key)
            .and_then(row_verb)
            .is_some_and(|pinned| !pinned.eq_ignore_ascii_case(verb))
    }

    /// Whether item `ix` of the other programs' is drawn at the top, being pinned, and so not
    /// among the rest too. Of two commands of one name only the pinned one leaves them (#2445).
    fn drawn_as_pin(&self, ix: usize, entry: &MenuEntry) -> bool {
        let pinned = |key: &str| self.pinned_keys.iter().any(|k| k == key);
        let Some(key) = entry_pin(entry) else {
            // One pinned and not there this time is greyed at the top, not here as well.
            return self.gone_item(ix).is_some_and(pinned);
        };
        if !pinned(key) {
            return false;
        }
        let same_name = |row: &MenuEntry| entry_pin(row) == Some(key);
        let noted = self.pin_verbs.get(key).and_then(|verb| {
            (self.source.iter()).position(|row| same_name(row) && is_command(row, verb))
        });
        let Some(top) = noted.or_else(|| self.source.iter().position(same_name)) else {
            return false;
        };
        // The same command listed twice goes with it.
        top == ix || row_verb(&self.source[top]).is_some_and(|verb| is_command(entry, verb))
    }

    /// Whether pinned command `key`, in nothing read so far, may still come: the whole Windows
    /// menu isn't in, or was cut short, its own source decides and hasn't answered, or a submenu
    /// it would be in is still to fill (#1290).
    pub(super) fn may_come(&self, key: &str) -> bool {
        self.shell_session.is_none()
            || self.whole_partial
            || self.apart.iter().any(|k| k == key)
            || self
                .shell_children()
                .is_some_and(|rows| may_hold(rows, key))
            || self.parts.iter().any(|(_, rows)| may_hold(rows, key))
    }

    /// The verb of the Windows command a row runs.
    pub(super) fn verb_of(&self, command: MenuCommand) -> Option<&str> {
        fn find(entries: &[MenuEntry], command: MenuCommand) -> Option<&str> {
            entries.iter().find_map(|entry| match entry {
                MenuEntry::Item(item) if item.command == command => item.verb.as_deref(),
                MenuEntry::Submenu { children, .. } => find(children, command),
                _ => None,
            })
        }
        find(&self.entries, command).or_else(|| find(&self.source, command))
    }

    /// Arke's rows that Windows' rows may repeat: the menu's, the ones in the user's submenus too
    /// (a submenu itself repeats nothing, whatever it is called), and the ones it [covers] without
    /// having them.
    ///
    /// [covers]: ContextMenu::covers
    pub(super) fn ours(&self) -> std::borrow::Cow<'_, [MenuEntry]> {
        let folds = self.entries.iter().any(|e| e.own_submenu().is_some());
        if self.covers.is_empty() && !folds {
            return std::borrow::Cow::Borrowed(&self.entries);
        }
        let covered = self.covers.iter().map(|&command| item("", None, command));
        std::borrow::Cow::Owned(main_rows(&self.entries).cloned().chain(covered).collect())
    }

    /// Puts the host's own "Send to" under "Show more options" in place of Windows', once both
    /// are in. Its rows run in their own menu (their session), like a pinned command's.
    pub(super) fn apply_send_to(&mut self) {
        let Some((label, targets)) = &self.send_to else {
            return;
        };
        let Some(children) = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        ) else {
            return;
        };
        for entry in children.iter_mut() {
            if let MenuEntry::Submenu {
                label: l,
                children: c,
                lazy,
                ..
            } = entry
                && l == label
            {
                c.clone_from(targets);
                *lazy = None;
            }
        }
    }

    /// The Windows menu's rows as read: the ones under "More options", or with the items
    /// expanded into the main menu, the copy kept aside that its rows are drawn from.
    pub(super) fn shell_children(&self) -> Option<&Vec<MenuEntry>> {
        let slot = self.shell_slot?;
        if self.expanded {
            return Some(&self.source);
        }
        match self.entries.get(slot) {
            Some(MenuEntry::Submenu { children, .. }) => Some(children),
            _ => None,
        }
    }

    /// [`Self::shell_children`], to change.
    pub(super) fn shell_children_mut(&mut self) -> Option<&mut Vec<MenuEntry>> {
        shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        )
    }

    /// Puts the Windows menu's items into the main menu in place of the "More options" row: empty
    /// rows hold their place (`rows` of them, as many as last time) until they are read. Called
    /// once, as the menu is made, with its request already asked for.
    pub(super) fn expand(&mut self, rows: usize, tip: bool) {
        let Some(slot) = self.shell_slot else {
            return;
        };
        self.expanded = true;
        self.loading_rows = rows.max(1);
        self.pin_tip = tip;
        self.pin_flash = tip;
        // The one row of the submenu stands for the whole block until the block is built.
        self.entries[slot] = placeholder(String::new());
        self.inline_len = 1;
        self.refresh_inline();
    }

    /// The kind of target, for how many rows its items had last time.
    pub(super) fn target_kind(&self) -> &'static str {
        if self.targets.is_empty() {
            "background"
        } else if self.targets.iter().all(|(_, is_dir)| *is_dir) {
            "folder"
        } else {
            "file"
        }
    }

    /// While expanded: how many rows of the main menu the items take, separators aside.
    pub(super) fn inline_count(&self) -> usize {
        let Some(slot) = self.shell_slot else {
            return 0;
        };
        self.entries
            .iter()
            .skip(slot)
            .take(self.inline_len)
            .filter(|e| !matches!(e, MenuEntry::Separator))
            .count()
    }

    /// What the block of the items in the main menu holds now: empty rows while they are read and
    /// it isn't known what they were the last time, else the rows of `source` without the ones
    /// pinned to the top.
    fn inline_rows(&self) -> Vec<MenuEntry> {
        if self.shell_request.is_some() && !self.recalled() {
            return (0..self.loading_rows)
                .map(|ix| {
                    placeholder(if ix == 0 {
                        t!("menu.reading_others").into_owned()
                    } else {
                        String::new()
                    })
                })
                .collect();
        }
        let mut rows: Vec<MenuEntry> = Vec::new();
        for (ix, entry) in self.source.iter().enumerate() {
            // That there are no others is for who opened "More options" (#2538).
            if self.drawn_as_pin(ix, entry) || self.hides_item(ix, entry) || is_no_others(entry) {
                continue;
            }
            // No leading line, and no two in a row.
            if matches!(entry, MenuEntry::Separator)
                && rows
                    .last()
                    .is_none_or(|r| matches!(r, MenuEntry::Separator))
            {
                continue;
            }
            rows.push(entry.clone());
        }
        if matches!(rows.last(), Some(MenuEntry::Separator)) {
            rows.pop();
        }
        rows
    }

    /// Whether entry `ix` of the main menu is the line above the items there while there are none:
    /// the line below them, or the menu's end, comes right after it, so it isn't drawn.
    pub(super) fn is_idle_line(&self, ix: usize) -> bool {
        let is_line = |entry: &MenuEntry| matches!(entry, MenuEntry::Separator);
        self.expanded
            && self.inline_len == 0
            && self.shell_slot == Some(ix + 1)
            && self.entries.get(ix).is_some_and(is_line)
            && self.entries.get(ix + 1).is_none_or(is_line)
    }

    /// While expanded: makes the block of the items in the main menu follow `source` (they came
    /// in, a submenu filled, a pin changed). Open submenus and the highlight stay on their rows
    /// (by name), and the rows below move with the block.
    pub(super) fn refresh_inline(&mut self) {
        if !self.expanded {
            return;
        }
        let Some(slot) = self.shell_slot else {
            return;
        };
        let mut rows = self.inline_rows();
        let old_len = self.inline_len;
        let old_end = (slot + old_len).min(self.entries.len());
        // Two rows of a menu never share an access key: the items give up the ones Arke's rows
        // have, as rows added to a menu do (`access::add_rows`).
        let taken: Vec<char> = self.entries[..slot]
            .iter()
            .chain(&self.entries[old_end..])
            .filter_map(access_key)
            .collect();
        for row in &mut rows {
            if access_key(row).is_some_and(|key| taken.contains(&key)) {
                match row {
                    MenuEntry::Item(item) => item.access = None,
                    MenuEntry::Submenu { access, .. } => *access = None,
                    MenuEntry::Actions(_) | MenuEntry::Separator => {}
                }
            }
        }
        let name = |e: &MenuEntry| match e {
            MenuEntry::Item(i) => i.label.to_string(),
            MenuEntry::Submenu { label, .. } => label.to_string(),
            MenuEntry::Actions(_) | MenuEntry::Separator => String::new(),
        };
        let before: Vec<String> = self.entries[slot..old_end].iter().map(name).collect();
        let after: Vec<String> = rows.iter().map(name).collect();
        let new_len = rows.len();
        self.entries.splice(slot..old_end, rows);
        self.inline_len = new_len;
        // The rows it opened with stay where they are (`recall.rs`), also one whose name is
        // another now; only a pin makes them fewer.
        let in_place = self.rows_stay() && new_len >= before.len();
        let moved = if in_place {
            (new_len > before.len()).then_some(before.len())
        } else {
            (0..new_len.max(before.len())).find(|&ix| before.get(ix) != after.get(ix))
        };
        if let Some(from) = moved {
            self.note_moved(0, slot + from);
        }
        // Where a row now is; `None` for one that went away.
        let shift = |ix: usize| {
            if ix < slot {
                Some(ix)
            } else if ix >= old_end {
                Some(ix + new_len - (old_end - slot))
            } else {
                let key = before.get(ix - slot).filter(|k| !k.is_empty())?;
                if after.get(ix - slot) == Some(key) {
                    return Some(ix);
                }
                let by_name = after.iter().position(|k| k == key).map(|at| slot + at);
                by_name.or_else(|| in_place.then_some(ix))
            }
        };
        if let Some(&first) = self.open.first() {
            if let Some(first) = shift(first) {
                self.open[0] = first;
            } else {
                self.open.clear();
                self.highlighted = None;
            }
        } else {
            self.highlighted = self.highlighted.and_then(shift);
        }
    }

    /// Where the row named `label` of the items is in the main menu (expanded).
    pub(super) fn inline_position(&self, label: &str) -> Option<usize> {
        let slot = self.shell_slot?;
        self.entries
            .iter()
            .enumerate()
            .skip(slot)
            .take(self.inline_len)
            .find_map(|(ix, e)| match e {
                MenuEntry::Item(i) if &*i.label == label => Some(ix),
                MenuEntry::Submenu { label: l, .. } if &**l == label => Some(ix),
                _ => None,
            })
    }

    /// The row of the items whose pin flashes the first time: the first one that can be pinned
    /// and isn't yet.
    pub(super) fn flash_row(&self, pinned: &[String]) -> Option<usize> {
        let slot = self.shell_slot?;
        self.entries
            .iter()
            .enumerate()
            .skip(slot)
            .take(self.inline_len)
            .find_map(|(ix, e)| {
                entry_pin(e)
                    .filter(|key| !pinned.iter().any(|k| k.as_str() == *key))
                    .map(|_| ix)
            })
    }

    /// The row of the command `key` when it is pinned and in this menu: as read
    /// ([`Self::read_pin`]), for one known to be coming its row ahead of that, and for one that was
    /// and isn't offered, that row greyed. A pinned submenu comes whole, its rows filled the same
    /// way as under "More options" (#88).
    pub(super) fn pinned_row_of(&self, key: &String, pinned: &[String]) -> Option<MenuEntry> {
        if !pinned.contains(key) || self.hides_name(key) {
            return None;
        }
        self.shell_children()?;
        if let Some(entry) = self.read_pin(key) {
            remember_pin(key, entry);
            return Some(entry.clone());
        }
        if let Some(ix) = self.coming.iter().position(|k| k == key) {
            return coming_row(key, ix);
        }
        if !self.gone_pins.contains(key) {
            return None;
        }
        let mut row = coming_row(key, 0)?;
        grey(&mut row);
        Some(row)
    }

    /// The icon row's button of the command `key` (#2350): as its row ([`Self::pinned_row_of`]), or
    /// its place held, greyed, while nothing says it is in this menu, so that the buttons beside it
    /// don't move when it comes. `None` for one no button is held for: not pinned any more, left
    /// out in Settings, a submenu, or of a program that is gone.
    pub(super) fn pinned_button_of(&self, key: &str, pinned: &[String]) -> Option<MenuItem> {
        let key = pinned.iter().find(|pin| *pin == key)?;
        if self.hides_name(key) || pin_is_submenu(key) || self.shell_children().is_none() {
            return None;
        }
        let item = match self.pinned_row_of(key, pinned) {
            Some(MenuEntry::Item(item)) => item,
            Some(_) => return None,
            None if self.absent.contains(key) => return None,
            None => {
                let label = pin_label_of(key).to_owned();
                // Just pinned, it has the icon it had as an item.
                let icon = crate::menu_pin_looks::icon(key).or_else(|| crate::menu_rows::icon(key));
                MenuItem {
                    access: crate::menu_pin_looks::access(key, &label),
                    icon,
                    ..text_row(label.into(), None, MenuCommand::MoreOptions, false)
                }
            }
        };
        Some(MenuItem {
            glyph: item.icon.is_none().then_some(Icon::OpenWith),
            // Greyed ones too: what the button is known by.
            pin: Some(key.clone()),
            ..item
        })
    }
}

impl Explorer {
    /// Asks the menu process for the Windows context menu as soon as the menu opens; "Show more
    /// options"
    /// shows "Loading..." until then. If prefetch is off, it's read when the submenu is opened.
    pub(super) fn ensure_shell_menu(&mut self) {
        let Some(mut menu) = self.context_menu.open.take() else {
            return;
        };
        let opened = menu.shell_slot.is_some() && menu.open.first() == menu.shell_slot.as_ref();
        if opened && menu.shell_request.is_none() && menu.shell_session.is_none() {
            self.request_shell_menu(&mut menu);
            menu.highlight_first();
        }
        self.context_menu.open = Some(menu);
    }

    /// Requests the menu for the selected items, or the folder background menu for empty space,
    /// and beside it the packaged apps' commands for them (#809).
    pub(super) fn request_shell_menu(&self, menu: &mut ContextMenu) {
        let Some((paths, background)) = self.menu_paths(menu) else {
            return;
        };
        let extended = menu.extended;
        let request = next_request();
        menu.shell_request = Some(request);
        menu.recall_items(&paths, background);
        menu.mark(if menu.recalled() {
            "the other programs' items asked for, the last ones shown"
        } else {
            "the other programs' items asked for"
        });
        let reads = Arc::new(PackagedReads {
            tx: self.events_tx.clone(),
            request,
        });
        self.request_packaged(&paths, background, extended, &reads);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("more-options", move || {
            let started = Instant::now();
            let result = shell.shell_menu(&paths, background, extended);
            let brought = result.as_ref().ok().map(|whole| brought(&whole.entries));
            // What is blocked for File Explorer stays out here too (#731).
            let result = result.map(|mut whole| {
                let blocked = shell.blocked_shell_extensions();
                whole.entries = without_blocked(whole.entries, &blocked);
                whole
            });
            // What a slow menu was waiting on can be named from the log (#278).
            if let Ok(menu) = &result {
                let names: Vec<&str> = menu.filling.iter().map(|(_, l)| l.as_str()).collect();
                log::info!(
                    "more options: {} ms{}{}",
                    started.elapsed().as_millis(),
                    if menu.partial { ", partly read" } else { "" },
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!(", filling after: {}", names.join(", "))
                    }
                );
            }
            let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Whole {
                request,
                result,
            }));
            // The menu is on its way to the window: what comes now never holds it up.
            if let Some(brought) = brought {
                read_left_out(&shell, &tx, (&paths, background, extended), &reads, brought);
            }
        });
    }

    /// Windows menu is ready: if it's still the same menu (not closed or replaced), put it under
    /// "Show
    /// more options"; otherwise release it.
    pub(in crate::explorer) fn handle_shell_menu(
        &mut self,
        request: u64,
        result: Result<ShellMenu, crate::shell::ShellError>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.shell_request == Some(request))
        else {
            if let Ok(shell_menu) = result {
                self.services.shell.release_shell_menu(shell_menu.session);
            }
            return;
        };
        menu.shell_request = None;
        menu.whole_request = Some(request);
        menu.mark(if result.is_ok() {
            "the other programs' items are in"
        } else {
            "the other programs' items couldn't be read"
        });
        // Expanded into the main menu there is no "More options" to end with it: the strip at
        // the top says it instead.
        let mut hint = !menu.expanded && !SettingsStore::global(cx).read(cx).settings.pin_hint_seen;
        let mut filling = Vec::new();
        let mut whole = false;
        let items = match result {
            Ok(shell_menu) => {
                whole = !cut_short(&shell_menu);
                filling = shell_menu.filling.iter().map(|(ix, _)| *ix).collect();
                menu.left_filling.clone_from(&filling);
                menu.shell_session = Some(shell_menu.session);
                let pinned = &SettingsStore::global(cx).read(cx).settings.menu_pinned;
                let entries: Vec<MenuEntry> =
                    without_duplicates(shell_menu.entries, &menu.ours(), pinned)
                        .into_iter()
                        .map(|e| MenuEntry::from_shell_in(e, &[], None))
                        .map(|row| menu.submenu_apart(&row).cloned().unwrap_or(row))
                        .collect();
                menu.whole_partial = shell_menu.partial && !has_unread(&entries);
                if entries.is_empty() {
                    hint = false;
                }
                if entries.is_empty() && !menu.recalled() {
                    vec![no_others()]
                } else {
                    entries
                }
            }
            Err(e) => {
                hint = false;
                vec![error_line(t!("menu.load_failed", error = e))]
            }
        };
        menu.settle_items(items, whole);
        if hint && let Some(rows) = menu.shell_children_mut() {
            // Once: what the pins next to the commands do.
            rows.extend([MenuEntry::Separator, placeholder(t!("menu.pin_hint"))]);
            menu.pin_hint = true;
        }
        menu.add_packaged();
        menu.apply_send_to();
        sync_pins(menu, cx);
        // Keyboard already entered "Show more options", or a submenu in it, while it held only the
        // disabled "Loading..." row: select the first item.
        menu.highlight_first();
        // What the items came to, for the empty rows that hold their place next time.
        let learned = menu
            .expanded
            .then(|| (menu.target_kind(), menu.inline_count()));
        if let Some((kind, count)) = learned {
            remember_rows(kind, count, cx);
        }
        self.run_pending_pin(cx);
        self.run_picked(cx);
        cx.notify();
        if let Some(menu) = self.context_menu.open.as_ref() {
            self.learn_pin_owners(menu, request, cx);
        }
        self.fill_open_submenus();
        self.fill_lazy_for_pins(cx);
        self.fill_left_filling(&filling);
    }

    /// A pinned row clicked before its source answered: runs it now that it is in, or forgets it
    /// once it can't come any more.
    pub(super) fn run_pending_pin(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        let Some(key) = menu.pending.clone() else {
            return;
        };
        // Its row, or its button in the icon row.
        let items = main_rows(&menu.entries).flat_map(|e| match e {
            MenuEntry::Item(item) => std::slice::from_ref(item),
            MenuEntry::Actions(items) => items.as_slice(),
            _ => &[][..],
        });
        let real = items
            .filter(|i| i.pin.as_deref() == Some(key.as_str()))
            .find(|i| {
                !matches!(
                    i.command,
                    MenuCommand::PinPending(_) | MenuCommand::Recalled(_)
                )
            })
            .map(|i| (i.command, i.enabled));
        match real {
            Some((command, enabled)) => {
                menu.pending = None;
                let owner = menu.owner.filter(|_| enabled);
                Self::run_next(command, owner, cx);
            }
            None if !menu.coming.contains(&key) => menu.pending = None,
            None => {}
        }
    }

    /// An item of another program picked before it was read runs now that it is.
    pub(super) fn run_picked(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.open.as_mut() else {
            return;
        };
        if let Some((command, enabled)) = menu.take_picked() {
            let owner = menu.owner.filter(|_| enabled);
            Self::run_next(command, owner, cx);
        }
    }

    /// Runs `command` of the open menu in the window `owner` once this update is done.
    fn run_next(command: MenuCommand, owner: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        let Some(owner) = owner else {
            return;
        };
        let this = cx.entity();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| this.run_menu_command(command, window, cx));
            });
        });
    }

    /// Pins or unpins a Windows command (pin icon on rows in "Show more options"); an open menu
    /// updates immediately. Pinning one that Settings left out of the main menu shows it again.
    pub(crate) fn toggle_shell_pin(&mut self, key: &str, cx: &mut Context<Self>) {
        let key = key.to_string();
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.hidden_items.retain(|hidden| *hidden != key);
        }
        let mut added = true;
        let pinned = SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    let hidden = crate::menu_layout::hidden_item(&key);
                    if let Some(at) = s.menu_hidden.iter().position(|k| *k == hidden) {
                        s.menu_hidden.remove(at);
                        if !s.menu_pinned.contains(&key) {
                            s.menu_pinned.push(key);
                        }
                    } else if let Some(at) = s.menu_pinned.iter().position(|k| *k == key) {
                        added = false;
                        s.menu_pinned.remove(at);
                        s.forget_pin(&key);
                    } else {
                        s.menu_pinned.push(key);
                    }
                },
                cx,
            );
            store.settings.menu_pinned.clone()
        });
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.sync_pinned(&pinned);
        }
        // Pinned from the whole Windows menu, which is in: where it comes from is learned now,
        // so it shows on its own from the very next menu, not the one after.
        if added
            && let Some(menu) = self.context_menu.open.as_ref()
            && let Some(request) = menu.whole_request
        {
            self.learn_pin_owners(menu, request, cx);
        }
        cx.notify();
    }

    /// The pin icon of the row with pin key `key` and canonical verb `verb`: as
    /// [`Self::toggle_shell_pin`], noting which command the pin is on. On the other command of
    /// one name it moves the pin there instead of taking it away (#2445).
    pub(crate) fn toggle_row_pin(&mut self, key: &str, verb: Option<&str>, cx: &mut Context<Self>) {
        let Some(verb) = verb else {
            self.toggle_shell_pin(key, cx);
            return;
        };
        let moves = (self.context_menu.open.as_ref())
            .is_some_and(|menu| menu.pins_another(key, Some(verb)));
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let hidden = crate::menu_layout::hidden_item(key);
        let unpins = !moves
            && settings.menu_pinned.iter().any(|k| k == key)
            && !settings.menu_hidden.contains(&hidden);
        if unpins {
            self.toggle_shell_pin(key, cx);
            return;
        }
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.pin_verbs.insert(key.to_owned(), verb.to_owned());
        }
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.menu_pin_verbs.insert(key.to_owned(), verb.to_owned());
                    // Another program's command now: where it comes from is learned anew.
                    if moves {
                        s.menu_pin_owners.remove(key);
                        s.menu_pin_seen.remove(key);
                    }
                },
                cx,
            );
        });
        if !moves {
            self.toggle_shell_pin(key, cx);
            return;
        }
        let pinned = SettingsStore::global(cx)
            .read(cx)
            .settings
            .menu_pinned
            .clone();
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.sync_pinned(&pinned);
        }
        if let Some(menu) = self.context_menu.open.as_ref()
            && let Some(request) = menu.whole_request
        {
            self.learn_pin_owners(menu, request, cx);
        }
        cx.notify();
    }

    /// Lets go of the Windows menus of `sessions`, for a row of theirs that Arke runs itself.
    pub(super) fn release_menus(&self, sessions: impl Iterator<Item = u64>) {
        for session in sessions {
            self.services.shell.release_shell_menu(session);
        }
    }

    /// "Add to Start menu", in the place of Windows' "Pin to Start" ([`PIN_TO_START_VERB`]). Says
    /// where the items are now, as nothing in Arke shows it.
    ///
    /// [`PIN_TO_START_VERB`]: crate::shell::PIN_TO_START_VERB
    pub(super) fn add_to_start(&self, targets: &[(PathBuf, bool)]) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let items: Vec<PathBuf> = targets.iter().map(|(path, _)| path.clone()).collect();
        spawn_thread("add-to-start", move || {
            let said = match shell.add_to_start(&items) {
                Ok(made) => {
                    if !made.is_empty() {
                        let _ = tx.send(AppEvent::Made {
                            verb: "menu.add_to_start",
                            items: made,
                        });
                    }
                    Ok(t!("menu.added_to_start").into_owned())
                }
                Err(err) => Err(t!("dnd.shortcut_failed", error = err).into_owned()),
            };
            let _ = tx.send(AppEvent::Notice(said));
        });
    }

    /// "Share" of the Windows menu: the system's share panel over this window, as its command
    /// isn't run in the menu's process ([`SHARE_VERB`]).
    ///
    /// [`SHARE_VERB`]: crate::shell::SHARE_VERB
    pub(super) fn share_files(&mut self, targets: &[(PathBuf, bool)], cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = targets.iter().map(|(path, _)| path.clone()).collect();
        let title = match files.as_slice() {
            [file] => file
                .file_name()
                .map_or_default(|name| name.to_string_lossy().into_owned()),
            files => t!("info.items_other", count = files.len()).into_owned(),
        };
        if let Err(e) = self.services.shell.share(files, &title, self.owner) {
            let text = t!("error.system_menu_failed", error = e).into_owned();
            let _ = self.events_tx.send(AppEvent::Notice(Err(text)));
        }
        cx.notify();
    }

    /// Runs a Windows menu item on a background STA thread; some commands open windows. Then
    /// releases the menu's `others`. `at`: the items the menu was of, and where it opened. Any
    /// command may be "Always keep on this device", which Windows runs without telling Arke, so
    /// the items' cloud marks are read again once it is done.
    pub(super) fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        others: Vec<u64>,
        at: (&[(PathBuf, bool)], Point<Pixels>),
        window: &Window,
    ) {
        let (targets, position) = at;
        let items: Vec<PathBuf> = targets.iter().map(|(path, _)| path.clone()).collect();
        let scale = window.scale_factor();
        let client = (
            (f32::from(position.x) * scale).round() as i32,
            (f32::from(position.y) * scale).round() as i32,
        );
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let owner = self.owner;
        spawn_thread("shell-command", move || {
            let ran = shell.invoke_shell_menu(session, id, client, owner);
            for other in others {
                shell.release_shell_menu(other);
            }
            if let Err(e) = ran {
                let message = t!("error.menu_command_failed", error = e).into_owned();
                let _ = tx.send(AppEvent::Notice(Err(message)));
            } else {
                // "Pin to Quick Access" is one of these commands (#1735): read the pins now and
                // once more a moment later, not only when the window is activated.
                let _ = tx.send(AppEvent::ShellCommandDone);
                let _ = tx.send(AppEvent::CloudPinned(items.clone()));
                std::thread::sleep(crate::quick_access::AFTER_COMMAND_AGAIN);
                let _ = tx.send(AppEvent::ShellCommandDone);
                let _ = tx.send(AppEvent::CloudPinned(items));
            }
        });
    }
}

/// Whether `menu` was read only up to a point, the most items that are read: it is partly read, and
/// not because of a submenu left to fill, so any item may be missing from it.
pub(super) fn cut_short(menu: &ShellMenu) -> bool {
    fn left_to_fill(entries: &[ShellMenuEntry]) -> bool {
        entries.iter().any(|entry| match entry {
            ShellMenuEntry::Submenu { children, lazy, .. } => {
                lazy.is_some() || left_to_fill(children)
            }
            ShellMenuEntry::Item { .. } | ShellMenuEntry::Separator => false,
        })
    }
    menu.partial && !left_to_fill(&menu.entries)
}

/// The access key of a row, lowercase.
fn access_key(entry: &MenuEntry) -> Option<char> {
    match entry {
        MenuEntry::Item(row) => row.access.map(|a| a.key.to_ascii_lowercase()),
        MenuEntry::Submenu { access, .. } => access.map(|a| a.key.to_ascii_lowercase()),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// The rows of the Windows menu, to change, from the fields of a menu: the submenu at `slot`, or
/// `source` when expanded.
pub(super) fn shell_rows_mut<'a>(
    expanded: bool,
    slot: Option<usize>,
    entries: &'a mut [MenuEntry],
    source: &'a mut Vec<MenuEntry>,
) -> Option<&'a mut Vec<MenuEntry>> {
    let slot = slot?;
    if expanded {
        return Some(source);
    }
    match entries.get_mut(slot) {
        Some(MenuEntry::Submenu { children, .. }) => Some(children),
        _ => None,
    }
}

/// Remembers how many rows the expanded items had for this kind of target, if that changed.
fn remember_rows(kind: &'static str, count: usize, cx: &mut Context<Explorer>) {
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    let store = SettingsStore::global(cx);
    if store.read(cx).settings.more_options_rows.get(kind) == Some(&count) {
        return;
    }
    store.update(cx, |store, cx| {
        store.update(
            |s| {
                s.more_options_rows.insert(kind.to_owned(), count);
            },
            cx,
        );
    });
}

/// Windows menu items that are of no use outside File Explorer. What is pinned to Start can only be
/// taken off from there: to any other program Windows answers "access denied" (#344). A file's "Add
/// to Favorites" adds it to File Explorer's Home, so in Arke, which has favorites of its own, it
/// looked as if nothing happened (#666).
const EXPLORER_ONLY_VERBS: &[&str] = &["unpinfromstartscreen", "pintohomefile"];

/// Windows' submenus Arke's menu may have its own of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowsOwn {
    /// "New" in a folder's empty space (#702, #735).
    New,
    /// "Open with" (#821).
    OpenWith,
}

/// What Windows calls those submenus, in its own language, learned as they are read in full: one
/// still filling, or left to fill after the menu because it is slow, comes without the rows that
/// tell what it is.
static WINDOWS_OWN: parking_lot::Mutex<Vec<(WindowsOwn, String)>> =
    parking_lot::Mutex::new(Vec::new());

impl WindowsOwn {
    /// Which one the submenu `label` with `children` is: by the verb of a row only it has
    /// (`NewFolder`, `openas`), or while it has no rows yet by its name, the one learned or
    /// Arke's own word (Windows' too when both speak the same language).
    fn of(label: &str, children: &[ShellMenuEntry]) -> Option<Self> {
        let by_verb = children.iter().find_map(|c| match c {
            ShellMenuEntry::Item {
                verb: Some(verb), ..
            } if verb.eq_ignore_ascii_case("NewFolder") => Some(Self::New),
            ShellMenuEntry::Item {
                verb: Some(verb), ..
            } if verb.eq_ignore_ascii_case("openas") => Some(Self::OpenWith),
            _ => None,
        });
        let mut learned = WINDOWS_OWN.lock();
        if let Some(own) = by_verb {
            if !learned.iter().any(|(o, l)| *o == own && l == label) {
                learned.push((own, label.to_owned()));
            }
            return Some(own);
        }
        if !children.is_empty() {
            return None;
        }
        let known = learned
            .iter()
            .find(|(_, l)| same_label(l, label))
            .map(|(own, _)| *own);
        drop(learned);
        known.or_else(|| {
            if same_label(&t!("menu.new"), label) {
                Some(Self::New)
            } else if same_label(&t!("menu.open_with_menu"), label) {
                Some(Self::OpenWith)
            } else {
                None
            }
        })
    }

    /// The key of Arke's own submenu.
    const fn key(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::OpenWith => super::open_with::OPEN_WITH,
        }
    }
}

/// Whether Windows' submenu `label` with `children` is one Arke's menu (`ours`) has its own of.
/// One the user pinned, or pinned a row of, stays: the pinned row comes from it.
pub(super) fn is_duplicate_submenu(
    label: &str,
    children: &[ShellMenuEntry],
    ours: &[MenuEntry],
    pinned: &[String],
) -> bool {
    let Some(own) = WindowsOwn::of(label, children) else {
        return false;
    };
    let key = pin_key(&[label]);
    let below = format!("{key} › ");
    has_submenu(ours, own.key()) && !pinned.iter().any(|p| *p == key || p.starts_with(&below))
}

/// Whether Arke's menu has its own submenu `name`.
fn has_submenu(ours: &[MenuEntry], name: &str) -> bool {
    ours.iter().any(|e| {
        matches!(
            e,
            MenuEntry::Submenu { key: Some(key), shell: false, .. } if *key == name
        )
    })
}

/// Whether `verb` is a packaged app's command (its class id, `{...}`).
fn is_class_id(verb: Option<&str>) -> bool {
    verb.is_some_and(|v| v.len() == 38 && v.starts_with('{') && v.ends_with('}'))
}

/// Drops items from "Show more options" that Arke's menu already has (open, cut, copy, delete,
/// ...), matched by standard Windows verbs like Files does, and the ones only File Explorer may
/// run. Only the top level is filtered. Windows' "New" and "Open with" go where Arke's menu has
/// its own (`is_duplicate_submenu`), and so does the lone "Open with..." Windows shows for a type
/// no app opens. A program that adds the same row twice, once the classic way and once as a
/// packaged command (Bandizip's "New folder"), keeps the classic one (#941).
pub(super) fn without_duplicates(
    shell: Vec<ShellMenuEntry>,
    ours: &[MenuEntry],
    pinned: &[String],
) -> Vec<ShellMenuEntry> {
    let verbs = covered_verbs(ours);
    let classic: Vec<String> = shell
        .iter()
        .filter_map(|e| match e {
            ShellMenuEntry::Item {
                label,
                verb,
                enabled: true,
                ..
            } if !is_class_id(verb.as_deref()) => Some(label.clone()),
            _ => None,
        })
        .collect();
    let kept = shell
        .into_iter()
        .filter(|e| match e {
            ShellMenuEntry::Item {
                verb: Some(verb),
                label,
                ..
            } => {
                let covered = verbs.iter().any(|v| v.eq_ignore_ascii_case(verb));
                let twice = is_class_id(Some(verb)) && classic.iter().any(|l| same_label(l, label));
                !covered && !twice
            }
            ShellMenuEntry::Submenu {
                label, children, ..
            } => {
                !is_duplicate_submenu(label, children, ours, pinned)
                    && !repeats_rows(label, children, &classic, pinned)
            }
            _ => true,
        })
        .collect();
    crate::shell::tidy_separators(merge_twin_submenus(kept))
}

/// A submenu's lowercased name and the names of its rows (lines aside), or `None` for any other
/// entry. No rows means they are not read yet (the extension fills them when it opens).
fn submenu_signature(entry: &ShellMenuEntry) -> Option<(String, Vec<String>)> {
    let ShellMenuEntry::Submenu {
        label, children, ..
    } = entry
    else {
        return None;
    };
    let rows = children
        .iter()
        .filter_map(|child| match child {
            ShellMenuEntry::Item { label, .. } | ShellMenuEntry::Submenu { label, .. } => {
                Some(label.trim().to_lowercase())
            }
            ShellMenuEntry::Separator => None,
        })
        .collect();
    Some((label.trim().to_lowercase(), rows))
}

/// Keeps one of two top-level submenus that have the same name and the same rows: a program that
/// registers its extension under more than one file class (or both ways) is listed once for each
/// by Windows' menu (#1284). A submenu not read yet could be either one, so it counts as the same
/// as one of its name, and the read one is kept. Pins are by name, so they find the one left.
fn merge_twin_submenus(entries: Vec<ShellMenuEntry>) -> Vec<ShellMenuEntry> {
    let mut out: Vec<ShellMenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((label, rows)) = submenu_signature(&entry) else {
            out.push(entry);
            continue;
        };
        let twin = out.iter().position(|kept| {
            submenu_signature(kept)
                .is_some_and(|(l, r)| l == label && (r == rows || r.is_empty() || rows.is_empty()))
        });
        match twin {
            None => out.push(entry),
            Some(at) => {
                let kept_unread = submenu_signature(&out[at]).is_some_and(|(_, r)| r.is_empty());
                if kept_unread && !rows.is_empty() {
                    out[at] = entry;
                }
            }
        }
    }
    out
}

/// Whether a submenu only repeats rows that are beside it, as Bandizip adds its commands both ways
/// (#941): then the rows are enough. Not when something in it is pinned, which is read from it.
pub(super) fn repeats_rows(
    label: &str,
    children: &[ShellMenuEntry],
    rows: &[String],
    pinned: &[String],
) -> bool {
    let mut items = 0;
    let repeated = children.iter().all(|child| match child {
        ShellMenuEntry::Item { label, .. } => {
            items += 1;
            rows.iter().any(|row| same_label(row, label))
        }
        ShellMenuEntry::Submenu { .. } => false,
        ShellMenuEntry::Separator => true,
    });
    let inside = pin_key(&[label, ""]);
    repeated && items > 0 && !pinned.iter().any(|key| key.starts_with(inside.as_str()))
}

/// The canonical verbs of Windows' rows Arke's menu (`ours`) has its own of, and of the ones only
/// File Explorer may run.
fn covered_verbs(ours: &[MenuEntry]) -> Vec<&'static str> {
    let open_with: &[&str] = if has_submenu(ours, super::open_with::OPEN_WITH) {
        &["openas"]
    } else {
        &[]
    };
    ours.iter()
        // The icon button row holds Arke commands too.
        .flat_map(|e| match e {
            MenuEntry::Item(i) => vec![i.command],
            MenuEntry::Actions(items) => items.iter().map(|i| i.command).collect(),
            _ => Vec::new(),
        })
        .flat_map(|command| command_def(command).verbs)
        .chain(open_with)
        .chain(EXPLORER_ONLY_VERBS)
        .copied()
        .collect()
}

/// The Windows menu without what is blocked for File Explorer (`Shell Extensions\Blocked`,
/// #731): the rows whose canonical verb is a blocked class id (a packaged app's command), at any
/// level. A submenu left with nothing goes too.
pub(super) fn without_blocked(
    entries: Vec<ShellMenuEntry>,
    blocked: &[String],
) -> Vec<ShellMenuEntry> {
    if blocked.is_empty() {
        return entries;
    }
    let kept = entries
        .into_iter()
        .filter_map(|entry| match entry {
            ShellMenuEntry::Item {
                verb: Some(ref verb),
                ..
            } if is_blocked(verb, blocked) => None,
            ShellMenuEntry::Submenu {
                label,
                access,
                enabled,
                icon,
                children,
                lazy,
            } => {
                let had = !children.is_empty();
                let children = without_blocked(children, blocked);
                (!had || !children.is_empty() || lazy.is_some()).then_some(
                    ShellMenuEntry::Submenu {
                        label,
                        access,
                        enabled,
                        icon,
                        children,
                        lazy,
                    },
                )
            }
            other => Some(other),
        })
        .collect();
    crate::shell::tidy_separators(kept)
}

/// Whether two menu texts are the same, case and the spaces around them aside.
fn same_label(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Whether class id `clsid` (`{...}`, any case, with braces or without) is among `blocked`.
fn is_blocked(clsid: &str, blocked: &[String]) -> bool {
    let bare = |s: &str| {
        s.trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .to_ascii_lowercase()
    };
    let clsid = bare(clsid);
    clsid.len() == 36 && blocked.iter().any(|b| bare(b) == clsid)
}

/// Whether a Windows menu has a row with canonical verb `verb`, at any level.
fn has_verb_in(entries: &[MenuEntry], verb: &str) -> bool {
    entries.iter().any(|e| match e {
        MenuEntry::Item(item) => item
            .verb
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case(verb)),
        MenuEntry::Submenu { children, .. } => has_verb_in(children, verb),
        MenuEntry::Actions(_) | MenuEntry::Separator => false,
    })
}

impl ContextMenu {
    /// Puts the packaged apps' commands read on their own (#809) under "More options", once the
    /// whole Windows menu is there: the ones it didn't bring (by class id or name, a submenu by
    /// its name) and Arke's menu hasn't its own of (Open in Terminal, #702), after its rows and
    /// before the line about pins.
    pub(super) fn add_packaged(&mut self) {
        self.put_packaged();
        self.refresh_inline();
    }

    fn put_packaged(&mut self) {
        if self.packaged.is_empty() || self.whole_request.is_none() {
            return;
        }
        let hint = self.pin_hint;
        let recalled = self.recalled();
        let covered = covered_verbs(&self.ours());
        let Some(children) = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        ) else {
            return;
        };
        let mut added: Vec<MenuEntry> = Vec::new();
        for (_, rows) in self.packaged.drain(..) {
            for row in rows {
                let verb = match &row {
                    MenuEntry::Item(item) => item.verb.as_deref(),
                    _ => None,
                };
                if verb.is_some_and(|verb| covered.iter().any(|v| v.eq_ignore_ascii_case(verb))) {
                    continue;
                }
                // The last menu had it: where it was then (`recall.rs`).
                let row = match self.recall.as_mut() {
                    Some(recall) => recall.take_place(children, row),
                    None => Some(row),
                };
                let Some(row) = row else {
                    continue;
                };
                let there = match &row {
                    MenuEntry::Item(item) => {
                        item.verb
                            .as_deref()
                            .is_some_and(|verb| has_verb_in(children, verb))
                            || has_classic_row(children, &item.label)
                    }
                    MenuEntry::Submenu {
                        label,
                        children: inside,
                        ..
                    } => {
                        children.iter().any(|c| match c {
                            MenuEntry::Submenu { label: l, .. } => same_label(l, label),
                            _ => false,
                        }) || repeats_classic_rows(inside, children)
                    }
                    MenuEntry::Actions(_) | MenuEntry::Separator => true,
                };
                if !there {
                    if let Some(recall) = self.recall.as_mut() {
                        recall.note_apart(&row);
                    }
                    added.push(row);
                }
            }
        }
        // Only "No other options" there: the commands take its place.
        let nothing_else = !recalled && matches!(children.as_slice(), [only] if is_no_others(only));
        if nothing_else && !added.is_empty() {
            *children = added;
        } else if !added.is_empty() {
            let end = if hint {
                children.len().saturating_sub(2)
            } else {
                children.len()
            };
            children.splice(end..end, std::iter::once(MenuEntry::Separator).chain(added));
            if !self.expanded {
                self.note_moved(1, end);
            }
        }
        self.remember_items();
    }
}

/// The row under "More options" when the other programs add nothing, so that it isn't an empty box.
pub(super) fn no_others() -> MenuEntry {
    placeholder(t!("menu.no_more_options"))
}

fn is_no_others(entry: &MenuEntry) -> bool {
    matches!(entry, MenuEntry::Item(item)
        if !item.enabled
            && item.command == MenuCommand::MoreOptions
            && *item.label == *t!("menu.no_more_options"))
}

/// Whether `row` of the Windows menu is a classic row (not a packaged command) that can be run.
fn is_classic(row: &MenuEntry) -> bool {
    matches!(row, MenuEntry::Item(i) if i.enabled && !is_class_id(i.verb.as_deref()))
}

/// Whether the Windows menu's `rows` have a classic row named `label`: the same program adds its
/// command both ways (#941).
fn has_classic_row(rows: &[MenuEntry], label: &str) -> bool {
    rows.iter().any(|row| match row {
        MenuEntry::Item(i) => is_classic(row) && same_label(&i.label, label),
        _ => false,
    })
}

/// The labels of the classic rows among the Windows menu's `rows`, which [`repeats_rows`] looks
/// for in a submenu filled after the menu came.
pub(super) fn classic_labels(rows: &[MenuEntry]) -> Vec<String> {
    rows.iter()
        .filter_map(|row| match row {
            MenuEntry::Item(i) if is_classic(row) => Some(i.label.to_string()),
            _ => None,
        })
        .collect()
}

/// Whether a packaged app's submenu read on its own only repeats classic rows of the Windows
/// menu (`rows`), as [`repeats_rows`] finds in the whole menu: Bandizip's submenu, which the
/// first menu after Arke starts reads on its own, came at the bottom beside its own rows (#941).
/// One still to be filled, or with a submenu inside, isn't.
fn repeats_classic_rows(submenu: &[MenuEntry], rows: &[MenuEntry]) -> bool {
    let mut items = 0;
    let repeated = submenu.iter().all(|child| match child {
        MenuEntry::Item(item) => {
            items += 1;
            has_classic_row(rows, &item.label)
        }
        MenuEntry::Separator => true,
        MenuEntry::Submenu { .. } | MenuEntry::Actions(_) => false,
    });
    repeated && items > 0
}

impl Explorer {
    /// The packaged apps' commands registered for this kind of item itself (`desktop5:ItemType`
    /// in their manifests, the list kept by the platform), each read on its own beside the whole
    /// Windows menu, which leaves them out (#809); what it has anyway is dropped once it is in
    /// (`add_packaged`). Ones blocked for File Explorer are left out (#731). Background threads:
    /// the menu never waits for them.
    fn request_packaged(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
        reads: &Arc<PackagedReads>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let paths = paths.to_vec();
        let reads = Arc::clone(reads);
        spawn_thread("menu-packaged", move || {
            let request = reads.request;
            let Some(kind) = shell.shell_menu_kind(&paths, background) else {
                return;
            };
            let blocked = shell.blocked_shell_extensions();
            // Only those registered for this kind of item itself: most for every file (`*`) come
            // with the classic menu, and the rest are read once it is in (`read_left_out`), or
            // here when an earlier menu showed they are left out.
            let mut commands = shell.packaged_commands_of_type(&kind);
            let left_out = EVERY_FILE.lock().left_out.clone();
            if !left_out.is_empty() {
                let more = shell.packaged_commands(&kind).into_iter();
                let more = more.filter(|c| left_out.contains(&c.to_ascii_lowercase()));
                let more: Vec<String> = more.filter(|c| !commands.contains(c)).collect();
                commands.extend(more);
            }
            for clsid in commands {
                if is_blocked(&clsid, &blocked) {
                    continue;
                }
                let (shell, tx, paths) = (Arc::clone(&shell), tx.clone(), paths.clone());
                let reads = Arc::clone(&reads);
                spawn_thread("menu-packaged-one", move || {
                    let handler = MenuHandler::command(&clsid);
                    let result =
                        shell.shell_menu_handler(&paths, background, extended, &handler, request);
                    let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Packaged {
                        request,
                        clsid,
                        result,
                    }));
                    drop(reads);
                });
            }
        });
    }
}

/// What a whole Windows menu brought: the class ids of its packaged commands, lowercased, and the
/// names of its other rows (a packaged submenu has no class id there, and some programs add a
/// classic row beside their packaged one).
type Brought = (BTreeSet<String>, Vec<String>);

fn brought(entries: &[ShellMenuEntry]) -> Brought {
    let mut out = Brought::default();
    for entry in entries {
        match entry {
            ShellMenuEntry::Item { verb, .. } if is_class_id(verb.as_deref()) => {
                out.0.extend(verb.as_deref().map(str::to_ascii_lowercase));
            }
            ShellMenuEntry::Item { label, .. } | ShellMenuEntry::Submenu { label, .. } => {
                out.1.push(label.clone());
            }
            ShellMenuEntry::Separator => {}
        }
    }
    out
}

/// What the menus so far showed of the packaged commands for every file (`*`): class ids,
/// lowercased.
struct EveryFile {
    /// The classic menu brings them. One missing from a later menu is hidden for its items, and
    /// isn't read on its own to find out.
    classic: BTreeSet<String>,
    /// The classic menu leaves them out: read beside it from then on, so the menu doesn't grow
    /// after it is in.
    left_out: BTreeSet<String>,
}

static EVERY_FILE: parking_lot::Mutex<EveryFile> = parking_lot::Mutex::new(EveryFile {
    classic: BTreeSet::new(),
    left_out: BTreeSet::new(),
});

/// The packaged apps' commands registered for every file (`*`) that the whole menu, `brought`,
/// came without: most are in it, but it leaves out some, as Bitdefender's "Scan" (#809). Each is
/// read on its own, as [`Explorer::request_packaged`] does with those for the item's own type.
/// Background thread.
fn read_left_out(
    shell: &Arc<dyn crate::shell::Shell>,
    tx: &flume::Sender<AppEvent>,
    (paths, background, extended): (&[PathBuf], bool, bool),
    reads: &Arc<PackagedReads>,
    (classes, names): Brought,
) {
    let request = reads.request;
    let Some(kind) = shell.shell_menu_kind(paths, background) else {
        return;
    };
    let own = shell.packaged_commands_of_type(&kind);
    let blocked = shell.blocked_shell_extensions();
    let mut commands = shell.packaged_commands(&kind);
    commands.retain(|c| !own.contains(c) && !is_blocked(c, &blocked));
    {
        let mut known = EVERY_FILE.lock();
        known.classic.extend(classes);
        commands.retain(|c| {
            let c = c.to_ascii_lowercase();
            !known.classic.contains(&c) && !known.left_out.contains(&c)
        });
        drop(known);
    }
    let names: Arc<[String]> = names.into();
    for clsid in commands {
        let (shell, tx, paths) = (Arc::clone(shell), tx.clone(), paths.to_vec());
        let names = Arc::clone(&names);
        let reads = Arc::clone(reads);
        spawn_thread("menu-packaged-one", move || {
            let handler = MenuHandler::command(&clsid);
            let result = shell.shell_menu_handler(&paths, background, extended, &handler, request);
            // Shown for these items: whether the whole menu has it by another row is known now.
            if let Ok((part, _)) = &result
                && let [ShellMenuEntry::Item { label, .. } | ShellMenuEntry::Submenu { label, .. }] =
                    part.entries.as_slice()
            {
                let mut known = EVERY_FILE.lock();
                let list = if names.iter().any(|n| same_label(n, label)) {
                    &mut known.classic
                } else {
                    &mut known.left_out
                };
                list.insert(clsid.to_ascii_lowercase());
            }
            let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::Packaged {
                request,
                clsid,
                result,
            }));
            drop(reads);
        });
    }
}

/// Held by every thread that reads the Windows menu of `request` or a packaged command beside it:
/// once the last one is done, none comes any more, which the menu is told.
struct PackagedReads {
    tx: flume::Sender<AppEvent>,
    request: u64,
}

impl Drop for PackagedReads {
    fn drop(&mut self) {
        let request = self.request;
        let done = ShellMenuEvent::PackagedDone { request };
        let _ = self.tx.send(AppEvent::ShellMenu(done));
    }
}

/// Pin key of a Windows menu item: enclosing submenu names and its own, joined with " › ".
/// Quoted parts of a label (usually a file name, as in `Add to "photos.zip"`) become `…` so the
/// key still matches for other files.
pub(crate) fn pin_key(path: &[&str]) -> String {
    path.iter()
        .map(|label| crate::menu_names::without_quoted(label))
        .collect::<Vec<_>>()
        .join(" › ")
}

/// The pin key of the item `label`, `key`, with the type of the file its label names
/// (`Add to "….zip"`): what the item is known by where another one beside it has the same `key`.
/// `None` when it names none.
pub(super) fn typed_pin_key(key: &str, label: &str) -> Option<String> {
    let typed = crate::menu_names::without_quoted_but_type(label);
    let plain = crate::menu_names::without_quoted(label);
    if typed == plain {
        return None;
    }
    let above = key
        .strip_suffix(plain.as_str())
        .or_else(|| key.strip_suffix(typed.as_str()))?;
    Some(format!("{above}{typed}"))
}

/// Tells the items of `rows` apart that would have one pin key though each makes another type of
/// file (`Add to "photos.zip"`, `Add to "photos.7z"`), at every level (#3054): pinning one lit the
/// pins of both, and the pin of the other took the first one away.
///
/// The key without a type stays with one of them, as pins from before are on it: the one whose
/// verb was noted with the pin (`verbs`), else the first that isn't in `pinned` by its type. Done
/// again it comes to the same, so what was read later can join.
pub(super) fn tell_apart(
    rows: &mut [MenuEntry],
    pinned: &[String],
    verbs: &std::collections::BTreeMap<String, String>,
) {
    // The items with a type, by the key they share: place and own key of each.
    let mut alike: std::collections::BTreeMap<String, Vec<(usize, String)>> =
        std::collections::BTreeMap::new();
    for (ix, row) in rows.iter_mut().enumerate() {
        match row {
            MenuEntry::Submenu { children, .. } => tell_apart(children, pinned, verbs),
            MenuEntry::Item(MenuItem {
                label,
                pin: Some(key),
                ..
            }) => {
                if let Some(typed) = typed_pin_key(key, label) {
                    let shared = crate::menu_names::without_quoted(&typed);
                    alike.entry(shared).or_default().push((ix, typed));
                }
            }
            MenuEntry::Item(_) | MenuEntry::Actions(_) | MenuEntry::Separator => {}
        }
    }
    for (shared, items) in alike {
        let free = |typed: &String| !pinned.contains(typed);
        let noted = verbs.get(&shared).and_then(|verb| {
            let mut items = items.iter();
            items.find(|(ix, typed)| free(typed) && is_command(&rows[*ix], verb))
        });
        let keeps = noted
            .or_else(|| items.iter().find(|(_, typed)| free(typed)))
            .map(|(_, typed)| typed.clone());
        for (ix, typed) in items {
            if let MenuEntry::Item(item) = &mut rows[ix] {
                let plain = keeps.as_ref() == Some(&typed);
                item.pin = Some(if plain { shared.clone() } else { typed });
            }
        }
    }
}

/// Remembers how pinned row `key` looked, for drawing it ahead next time (`menu_pin_looks`).
fn remember_pin(key: &str, entry: &MenuEntry) {
    let (icon, access, submenu) = match entry {
        MenuEntry::Item(MenuItem { icon, access, .. }) => (icon, access, false),
        MenuEntry::Submenu { icon, access, .. } => (icon, access, true),
        MenuEntry::Actions(_) | MenuEntry::Separator => return,
    };
    crate::menu_pin_looks::remember(key, icon.as_ref(), submenu);
    crate::menu_pin_looks::remember_access(key, *access);
}

/// Whether pinned row `key` was last seen as a whole submenu: drawn ahead as one
/// (`coming_row`), and in the settings preview.
pub(crate) fn pin_is_submenu(key: &str) -> bool {
    crate::menu_pin_looks::is_submenu(key)
}

/// The command's own name in the pin key `key`, without the submenus it is in.
fn pin_label_of(key: &str) -> &str {
    key.rsplit(" › ").next().unwrap_or(key).trim()
}

/// The row of a pinned command known to show, before its source answers: its label from the
/// pin key (left out when the key shortened a quoted part), its icon and access key as last seen,
/// so that it reads the same once the source answered. A pinned submenu shows "Loading…" inside until it is in.
fn coming_row(key: &str, ix: usize) -> Option<MenuEntry> {
    let label = pin_label_of(key);
    if label.is_empty() || label.contains('…') {
        return None;
    }
    let icon = crate::menu_pin_looks::icon(key);
    let access = crate::menu_pin_looks::access(key, label);
    if pin_is_submenu(key) {
        return Some(MenuEntry::Submenu {
            label: label.to_string().into(),
            access,
            enabled: true,
            icon,
            glyph: None,
            children: vec![placeholder(t!("menu.loading"))],
            shell: true,
            lazy: None,
            key: None,
            pin: Some(key.to_string()),
        });
    }
    Some(MenuEntry::Item(MenuItem {
        label: label.to_string().into(),
        access,
        shortcut: None,
        command: MenuCommand::PinPending(ix),
        enabled: true,
        icon,
        glyph: None,
        checked: false,
        bold: false,
        danger: false,
        pin: Some(key.to_string()),
        verb: None,
        tag: None,
    }))
}

/// Pin key of a Windows menu row, an item's or a whole submenu's.
pub(super) fn entry_pin(entry: &MenuEntry) -> Option<&str> {
    match entry {
        MenuEntry::Item(item) => item.pin.as_deref(),
        MenuEntry::Submenu { pin, .. } => pin.as_deref(),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// The canonical verb of a Windows menu row, where it has one.
fn row_verb(entry: &MenuEntry) -> Option<&str> {
    match entry {
        MenuEntry::Item(item) => item.verb.as_deref(),
        _ => None,
    }
}

/// Whether `entry` is the command `verb`; verbs compare without case.
fn is_command(entry: &MenuEntry, verb: &str) -> bool {
    row_verb(entry).is_some_and(|v| v.eq_ignore_ascii_case(verb))
}

/// Finds the row with pin key `key` in a Windows menu, an item or a whole submenu, including
/// inside submenus.
pub(super) fn find_pinned<'a>(entries: &'a [MenuEntry], key: &str) -> Option<&'a MenuEntry> {
    find_row(entries.iter(), key, None)
}

/// As [`find_pinned`] in `rows`, of two commands of one name the one whose verb is `verb`, else
/// the first: a pin made before its verb was noted, or one whose program changed it.
pub(super) fn find_pinned_as<'a>(
    rows: impl Iterator<Item = &'a MenuEntry> + Clone,
    key: &str,
    verb: Option<&str>,
) -> Option<&'a MenuEntry> {
    verb.and_then(|verb| find_row(rows.clone(), key, Some(verb)))
        .or_else(|| find_row(rows, key, None))
}

fn find_row<'a>(
    rows: impl Iterator<Item = &'a MenuEntry>,
    key: &str,
    verb: Option<&str>,
) -> Option<&'a MenuEntry> {
    for entry in rows {
        if entry_pin(entry) == Some(key) && verb.is_none_or(|verb| is_command(entry, verb)) {
            return Some(entry);
        }
        if let MenuEntry::Submenu { children, .. } = entry
            && let Some(found) = find_row(children.iter(), key, verb)
        {
            return Some(found);
        }
    }
    None
}

/// Whether the pinned command `key`, not found in `entries`, a menu read only partly, may still be
/// in it. Where submenus were left to fill (when they open, or still filling when the menu was
/// read), that is what wasn't read: `key` may be there only under one of them, and isn't if it is
/// under one read in full or under none (#1290: TortoiseGit's pinned commands stayed in folders
/// that aren't repositories, since its own submenu is filled only on opening and that made every
/// missing command "maybe still there"). With no such submenu the menu was cut short elsewhere
/// (the item limit), so anything may be missing from it (#278).
pub(super) fn partly_read_may_have(entries: &[MenuEntry], key: &str) -> bool {
    may_hold(entries, key) || !has_unread(entries)
}

/// Whether a submenu anywhere in `entries` wasn't read (nothing in it yet).
fn has_unread(entries: &[MenuEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        MenuEntry::Submenu { children, .. } => children.is_empty() || has_unread(children),
        _ => false,
    })
}

/// Whether `key` is under a submenu in `entries` not read yet, at any depth.
fn may_hold(entries: &[MenuEntry], key: &str) -> bool {
    entries.iter().any(|entry| match entry {
        MenuEntry::Submenu {
            children,
            pin: Some(pin),
            ..
        } => {
            key.strip_prefix(pin.as_str())
                .is_some_and(|rest| rest.starts_with(" › "))
                && (children.is_empty() || may_hold(children, key))
        }
        _ => false,
    })
}

/// What "More options" leaves out (#702, #735, #731).
#[cfg(test)]
mod duplicate_tests {
    use super::super::item;
    use super::*;
    use crate::menu_entries::WINDOWS_TERMINAL;

    fn shell_item(label: &str, verb: Option<&str>) -> ShellMenuEntry {
        ShellMenuEntry::Item {
            id: 1,
            verb: verb.map(Into::into),
            label: label.into(),
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        }
    }

    fn shell_submenu(label: &str, children: Vec<ShellMenuEntry>) -> ShellMenuEntry {
        ShellMenuEntry::Submenu {
            label: label.into(),
            access: None,
            enabled: true,
            icon: None,
            children,
            lazy: None,
        }
    }

    fn arke_new() -> MenuEntry {
        MenuEntry::Submenu {
            label: "New".into(),
            access: None,
            enabled: true,
            icon: None,
            glyph: None,
            children: Vec::new(),
            shell: false,
            lazy: None,
            key: Some("new"),
            pin: None,
        }
    }

    fn labels(entries: &[ShellMenuEntry]) -> Vec<&str> {
        entries
            .iter()
            .map(|e| match e {
                ShellMenuEntry::Item { label, .. } | ShellMenuEntry::Submenu { label, .. } => {
                    label.as_str()
                }
                ShellMenuEntry::Separator => "—",
            })
            .collect()
    }

    /// Windows' menu as it comes for a file and a folder's empty space, every kind of row Arke
    /// has its own of, and some it hasn't.
    fn windows_menu() -> Vec<ShellMenuEntry> {
        vec![
            shell_item("Open in Terminal", Some(WINDOWS_TERMINAL)),
            shell_item("Open with...", Some("OpenAs")),
            shell_submenu(
                "Open with",
                vec![
                    shell_item("Photos", None),
                    ShellMenuEntry::Separator,
                    shell_item("Choose another app", Some("openas")),
                ],
            ),
            ShellMenuEntry::Separator,
            shell_submenu("Give access to", vec![shell_item("Specific people…", None)]),
            shell_submenu("Nouveau", vec![shell_item("Dossier", Some("NewFolder"))]),
            shell_item("Scan with Defender", None),
        ]
    }

    #[test]
    fn rows_arke_has_go() {
        use MenuCommand as C;
        let ours = vec![
            item("Open in Terminal".to_owned(), None, C::OpenTerminal),
            item("Open with…".to_owned(), None, C::ChooseApp),
            arke_new(),
        ];
        // Windows' "Open with" goes only beside Arke's "Open with" submenu (#821, below).
        let kept = without_duplicates(windows_menu(), &ours, &[]);
        assert_eq!(
            labels(&kept),
            [
                "Open with...",
                "Open with",
                "—",
                "Give access to",
                "Scan with Defender"
            ]
        );
        // A row of Windows' "New" pinned to the top comes from there, so "New" stays.
        let pinned = ["Nouveau › Dossier".to_owned()];
        let kept = without_duplicates(windows_menu(), &ours, &pinned);
        assert!(labels(&kept).contains(&"Nouveau"));
    }

    /// Windows' "New" was slow once, so it comes empty and is filled after the menu (#941's log):
    /// known by the name learned from a full read, or by Arke's own word. Another program's
    /// empty submenu stays.
    #[test]
    fn a_new_still_filling_goes_too() {
        let ours = [arke_new()];
        let empty = || {
            vec![
                shell_submenu("Nuevo", Vec::new()),
                shell_submenu(&t!("menu.new"), Vec::new()),
                shell_submenu("Tools", Vec::new()),
            ]
        };
        let kept = without_duplicates(empty(), &ours, &[]);
        assert_eq!(labels(&kept), ["Nuevo", "Tools"]);
        let full = vec![shell_submenu(
            "Nuevo",
            vec![shell_item("Carpeta", Some("NewFolder"))],
        )];
        assert!(without_duplicates(full, &ours, &[]).is_empty());
        let kept = without_duplicates(empty(), &ours, &[]);
        assert_eq!(labels(&kept), ["Tools"]);
    }

    /// Bandizip adds "New folder" both ways (#941): once is enough. Two packaged commands with
    /// one name are two programs' and stay.
    #[test]
    fn a_row_added_both_ways_shows_once() {
        let packaged = "{11111111-2222-3333-4444-555555555555}";
        let other = "{11111111-2222-3333-4444-666666666666}";
        let menu = vec![
            shell_item("New folder", Some(packaged)),
            shell_item("Scan", Some(packaged)),
            shell_item("Scan", Some(other)),
            shell_item("New Folder", None),
        ];
        let kept = without_duplicates(menu, &[], &[]);
        assert_eq!(labels(&kept), ["Scan", "Scan", "New Folder"]);
    }

    /// File Explorer's own favorites and taking off Start aren't offered (#344, #666); a folder's
    /// "Pin to Quick access" is.
    #[test]
    fn what_only_explorer_shows_goes() {
        let menu = vec![
            shell_item("Unpin from Start", Some("unpinfromstartscreen")),
            shell_item("Add to Favorites", Some("pintohomefile")),
            shell_item("Pin to Quick access", Some("pintohome")),
        ];
        let kept = without_duplicates(menu, &[], &[]);
        assert_eq!(labels(&kept), ["Pin to Quick access"]);
    }

    /// Bandizip's commands as rows and in its submenu too (#941): the rows are enough. A submenu
    /// with more than the rows have, or with a pinned row in it, stays.
    #[test]
    fn a_submenu_that_only_repeats_rows_goes() {
        let menu = |more: &[&str]| {
            let names = ["Extract here", "Extract to…"];
            let inside = names.iter().chain(more);
            let mut menu: Vec<_> = names.iter().map(|name| shell_item(name, None)).collect();
            menu.push(shell_submenu(
                "Bandizip",
                inside.map(|name| shell_item(name, None)).collect(),
            ));
            menu
        };
        let rows = ["Extract here", "Extract to…"];
        assert_eq!(labels(&without_duplicates(menu(&[]), &[], &[])), rows);
        let kept = without_duplicates(menu(&["Test archive"]), &[], &[]);
        assert!(labels(&kept).contains(&"Bandizip"));
        let pinned = ["Bandizip › Extract here".to_owned()];
        let kept = without_duplicates(menu(&[]), &[], &pinned);
        assert!(labels(&kept).contains(&"Bandizip"));
    }

    /// A program listed twice by Windows' menu, as a submenu with the same name and rows (#1284):
    /// once is enough. Another program's submenu of that name, with other rows, stays; a submenu
    /// not read yet gives way to a read one.
    #[test]
    fn a_submenu_listed_twice_shows_once() {
        let rows = |names: &[&str]| {
            names
                .iter()
                .map(|n| shell_item(n, None))
                .collect::<Vec<_>>()
        };
        let menu = vec![
            shell_submenu("Bandizip", rows(&["Open", "Extract"])),
            shell_item("Share", None),
            shell_submenu("bandizip ", rows(&["Open", "Extract"])),
            shell_submenu("Tools", rows(&["A"])),
            shell_submenu("Tools", rows(&["B"])),
        ];
        let kept = without_duplicates(menu, &[], &[]);
        assert_eq!(labels(&kept), ["Bandizip", "Share", "Tools", "Tools"]);
        let menu = vec![
            shell_submenu("Bandizip", Vec::new()),
            shell_submenu("Bandizip", rows(&["Open"])),
            shell_submenu("Zip", Vec::new()),
            shell_submenu("Zip", Vec::new()),
        ];
        let kept = without_duplicates(menu, &[], &[]);
        assert_eq!(labels(&kept), ["Bandizip", "Zip"]);
        assert_eq!(submenu_signature(&kept[0]).map(|(_, r)| r.len()), Some(1));
    }

    #[test]
    fn windows_open_with_goes_beside_arkes_submenu() {
        use MenuCommand as C;
        let ours = vec![
            item("Open in Terminal".to_owned(), None, C::OpenTerminal),
            super::super::open_with::open_with_submenu(&[]),
        ];
        // A file's menu with Arke's "Open with" submenu (#821): Windows' submenu and its lone
        // "Open with..." go; a submenu without "Choose another app" stays.
        let kept = without_duplicates(windows_menu(), &ours, &[]);
        assert_eq!(
            labels(&kept),
            ["Give access to", "Nouveau", "Scan with Defender"]
        );
    }

    #[test]
    fn rows_arke_hasnt_stay() {
        // A file's menu: no "New" of Arke's, so Windows' stays whatever it is called; Open in
        // Terminal and Open with hidden in Settings, so Windows' stay too.
        let kept = without_duplicates(windows_menu(), &[], &[]);
        assert_eq!(
            labels(&kept),
            [
                "Open in Terminal",
                "Open with...",
                "Open with",
                "—",
                "Give access to",
                "Nouveau",
                "Scan with Defender"
            ]
        );
    }

    #[test]
    fn blocked_commands_go_at_any_level() {
        let menu = vec![
            shell_item("Open in Terminal", Some(WINDOWS_TERMINAL)),
            ShellMenuEntry::Separator,
            shell_submenu(
                "Tools",
                vec![shell_item(
                    "Ask Copilot",
                    Some("{CB3B0003-8088-4EDE-8769-8B354AB2FF8C}"),
                )],
            ),
            shell_item("Properties", Some("properties")),
        ];
        let blocked = [
            "9f156763-7844-4dc4-b2b1-901f640f5155".to_owned(),
            "{cb3b0003-8088-4ede-8769-8b354ab2ff8c}".to_owned(),
        ];
        assert_eq!(
            labels(&without_blocked(menu.clone(), &blocked)),
            ["Properties"]
        );
        assert_eq!(labels(&without_blocked(menu, &[])).len(), 4);
        assert!(!is_blocked("properties", &blocked));
        assert!(is_blocked(WINDOWS_TERMINAL, &blocked));
    }
}

#[cfg(test)]
mod submenu_tests {
    use super::super::MenuEntry;

    fn submenu(label: &str, pin: &str, children: Vec<MenuEntry>) -> MenuEntry {
        MenuEntry::Submenu {
            label: label.to_owned().into(),
            access: None,
            enabled: true,
            icon: None,
            glyph: None,
            children,
            shell: true,
            lazy: None,
            key: None,
            pin: Some(pin.to_owned()),
        }
    }

    /// #1290: a pinned command missing from a menu read partly may only be under a submenu not
    /// read yet; at the top, or under a submenu read in full, it isn't there.
    #[test]
    fn a_missing_pin_may_only_be_under_a_submenu_still_to_fill() {
        use super::may_hold;
        let unread = submenu("TortoiseGit", "TortoiseGit", Vec::new());
        let read = submenu(
            "7-Zip",
            "7-Zip",
            vec![
                submenu("CRC", "7-Zip › CRC", Vec::new()),
                MenuEntry::Separator,
            ],
        );
        let entries = [unread, read];
        assert!(may_hold(&entries, "TortoiseGit › Git 提交"));
        assert!(!may_hold(&entries, "Git 同步..."), "at the top");
        assert!(
            !may_hold(&entries, "TortoiseGitX › a"),
            "only a whole label counts"
        );
        assert!(
            may_hold(&entries, "7-Zip › CRC › SHA-256"),
            "under one still to fill"
        );
        assert!(
            !may_hold(&entries, "7-Zip › Add to archive..."),
            "under one read in full"
        );
        assert!(!may_hold(&[], "anything"));
        // What callers ask: with nothing left to fill, the menu was cut short elsewhere (the item
        // limit), so anything may be missing from it (#278).
        let may_have = super::partly_read_may_have;
        assert!(!may_have(&entries, "Git 同步..."));
        assert!(may_have(&entries, "TortoiseGit › Git 提交"));
        assert!(may_have(&[], "anything"));
        let full = [submenu("7-Zip", "7-Zip", vec![MenuEntry::Separator])];
        assert!(may_have(&full, "Git 同步..."));
    }

    #[test]
    fn pin_keys_ignore_quoted_file_names() {
        use super::pin_key;
        assert_eq!(
            pin_key(&["7-Zip", "Add to \"photos.zip\""]),
            "7-Zip › Add to \"…\""
        );
        assert_eq!(
            pin_key(&["7-Zip", "Add to \"report.zip\""]),
            pin_key(&["7-Zip", "Add to \"photos.zip\""])
        );
        // zh-TW "Open with Notepad": CJK corner brackets quote the app name.
        assert_eq!(pin_key(&["以「記事本」開啟 "]), "以「…」開啟");
        // zh-CN quotes with curly double quotes: 7-Zip's "Add to photos.zip".
        assert_eq!(
            pin_key(&["7-Zip", "添加到“photos.zip”"]),
            pin_key(&["7-Zip", "添加到“report.zip”"])
        );
        assert_eq!(pin_key(&["添加到“photos.zip”"]), "添加到“…”");
        assert_eq!(pin_key(&["Send to", "Desktop"]), "Send to › Desktop");
    }

    /// #3054: two items that differ only in the type of file they make have a pin each. A pin
    /// from before stays on its command, and one by type is found alone too.
    #[test]
    fn items_that_make_another_type_of_file_have_their_own_pin() {
        use super::super::MenuCommand;
        use super::{MenuItem, entry_pin, pin_key, tell_apart, text_row};
        const PLAIN: &str = "7-Zip › Add to \"…\"";
        const ZIP: &str = "7-Zip › Add to \"….zip\"";
        const SEVEN: &str = "7-Zip › Add to \"….7z\"";
        let item = |label: &str, verb: &str| {
            MenuEntry::Item(MenuItem {
                pin: Some(pin_key(&["7-Zip", label])),
                verb: Some(verb.to_owned()),
                ..text_row(label.to_owned().into(), None, MenuCommand::Shell(1), true)
            })
        };
        let menu = |labels: &[&str]| {
            let items = labels.iter().map(|label| {
                let ext = label.trim_end_matches('"').rsplit('.').next();
                item(label, ext.unwrap_or_default())
            });
            vec![submenu("7-Zip", "7-Zip", items.collect())]
        };
        let keys = |menu: &[MenuEntry]| -> Vec<String> {
            let MenuEntry::Submenu { children, .. } = &menu[0] else {
                return Vec::new();
            };
            let pins = children.iter().filter_map(entry_pin);
            pins.map(ToOwned::to_owned).collect()
        };
        let both = ["Add to \"a.b.zip\"", "Add to \"a.b.7z\""];
        let told = |labels: &[&str], pinned: &[&str], noted: Option<&str>| {
            let mut menu = menu(labels);
            let pinned: Vec<String> = pinned.iter().map(ToString::to_string).collect();
            let verbs = (noted.iter())
                .map(|verb| (PLAIN.to_owned(), (*verb).to_owned()))
                .collect();
            tell_apart(&mut menu, &pinned, &verbs);
            let once = keys(&menu);
            tell_apart(&mut menu, &pinned, &verbs);
            assert_eq!(keys(&menu), once, "the same when done again");
            once
        };
        assert_eq!(told(&both, &[], None), [PLAIN, SEVEN]);
        assert_eq!(told(&both, &[PLAIN, SEVEN], None), [PLAIN, SEVEN]);
        assert_eq!(told(&both, &[PLAIN], Some("7z")), [ZIP, PLAIN]);
        assert_eq!(told(&both, &[ZIP], None), [ZIP, PLAIN]);
        assert_eq!(told(&both, &[ZIP, SEVEN], None), [ZIP, SEVEN]);
        // Alone, or twice the same.
        assert_eq!(told(&both[1..], &[], None), [PLAIN]);
        assert_eq!(told(&both[1..], &[SEVEN], None), [SEVEN]);
        assert_eq!(told(&[both[0], both[0]], &[], None), [PLAIN, PLAIN]);
        assert_eq!(told(&["Open \"a\""], &[], None), ["7-Zip › Open \"…\""]);
    }
}
