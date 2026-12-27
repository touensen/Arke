// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Access keys: the letter that picks a row of a menu, how a row and an icon button show it,
//! and what a typed letter comes to.

use gpui::SharedString;
use rust_i18n::t;

use super::{MenuCommand, MenuEntry};
use crate::shell::Access;

/// Whether `locale` writes the key after the text, as `(C)`, not under a letter of it: the
/// `keys` of its entry in `arke_lang` (`zh-HK` is Chinese, as the setting's `ARKE_LANG` may say).
pub(super) fn writes_key_after(locale: &str) -> bool {
    arke_lang::for_locale(locale).is_some_and(arke_lang::Lang::keys_after_text)
}

/// The access key for `letter` in `label`: its first occurrence there, compared without case and
/// outside `skip`, which is where it is underlined. When the letter isn't in the label (or the
/// language writes the key after the text), it goes after it as `(C)`, which is still right.
fn derive_access(letter: char, label: &str, skip: Option<&str>, after: bool) -> Access {
    if !after {
        let hole = skip.and_then(|s| label.find(s).map(|at| at..at + s.len()));
        let found = label.char_indices().find(|(at, c)| {
            c.to_lowercase().eq(letter.to_lowercase())
                && !hole.as_ref().is_some_and(|h| h.contains(at))
        });
        if let Some((at, key)) = found {
            return Access { key, at: Some(at) };
        }
    }
    Access {
        key: letter.to_uppercase().next().unwrap_or(letter),
        at: None,
    }
}

/// The access key of row `name` with `label`, under `locale`'s `access.*` letter; `None` where it
/// has none.
fn access_in(locale: &str, name: &str, label: &str, skip: Option<&str>) -> Option<Access> {
    let key = access_key(name);
    let letter = t!(key.as_str(), locale = locale).chars().next()?;
    letter
        .is_alphanumeric()
        .then(|| derive_access(letter, label, skip, writes_key_after(locale)))
}

pub(super) fn own_access(name: &str, label: &str, skip: Option<&str>) -> Option<Access> {
    access_in(&rust_i18n::locale(), name, label, skip)
}

/// The `access.*` key that holds row `name`'s letter. The rows naming the system's file manager
/// take File Explorer's X on Windows, a letter of "Explorer"; on Linux their words name the
/// desktop's file manager, where an X would trail the text as a stray `(X)`, so their letters
/// come from those words (`access.reveal_linux`, `access.open_explorer_linux`).
fn access_key(name: &str) -> String {
    if cfg!(target_os = "linux") && matches!(name, "reveal" | "open_explorer") {
        format!("access.{name}_linux")
    } else {
        format!("access.{name}")
    }
}

/// The access keys of the rows of a menu built outside the file list's (the sidebar's, the tab
/// strip's, Home's): each row is its `access.*` name, if it takes a key, and its label. As in the
/// file list's menu a key belongs to one row: the first to have it, so a row never lights up
/// together with another.
pub(crate) fn assign_access(rows: &[(Option<&'static str>, &str)]) -> Vec<Option<Access>> {
    let mut taken: Vec<char> = Vec::new();
    rows.iter()
        .map(|&(name, label)| {
            let access = own_access(name?, label, None)?;
            let key = access.key.to_lowercase().next()?;
            if taken.contains(&key) {
                return None;
            }
            taken.push(key);
            Some(access)
        })
        .collect()
}

/// Whether access keys are drawn underlined, by the Windows rule: not in a menu opened with the
/// mouse, until a key is pressed in it; from the start in one opened from the keyboard, or when
/// Windows is set to always underline them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cues(bool);

impl Cues {
    /// A menu just opened, from the keyboard or not, with Windows' "always underline" as it is.
    pub(crate) const fn opened(from_keyboard: bool, always: bool) -> Self {
        Self(from_keyboard || always)
    }

    pub(crate) const fn shown(self) -> bool {
        self.0
    }

    /// The keyboard is in use in the menu.
    pub(crate) const fn pressed(&mut self) {
        self.0 = true;
    }
}

/// What a letter typed in a menu level comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessHit {
    /// No enabled item has that key.
    Nothing,
    /// One item or icon button has it: run it.
    Run(MenuCommand),
    /// One submenu has it: open it (its row).
    Open(usize),
    /// Several rows have it: the highlight goes to this one, the next after the highlighted row.
    Move(usize),
}

/// Looks `typed` up among the access keys of `entries` (a menu level), whose row `highlighted` is
/// highlighted. Disabled rows are skipped. Icon buttons count too, but only a lone match runs
/// them: the highlight can't rest on a button.
pub(crate) fn access_hit(
    entries: &[MenuEntry],
    highlighted: Option<usize>,
    typed: char,
) -> AccessHit {
    let has = |access: Option<Access>| access.is_some_and(|a| a.matches(typed));
    let mut rows: Vec<usize> = Vec::new();
    let mut buttons: Vec<MenuCommand> = Vec::new();
    for (ix, entry) in entries.iter().enumerate() {
        match entry {
            MenuEntry::Item(i) if i.enabled && has(i.access) => rows.push(ix),
            MenuEntry::Submenu {
                enabled: true,
                access,
                ..
            } if has(*access) => rows.push(ix),
            MenuEntry::Actions(items) => buttons.extend(
                items
                    .iter()
                    .filter(|i| i.enabled && has(i.access))
                    .map(|i| i.command),
            ),
            _ => {}
        }
    }
    match (rows.as_slice(), buttons.as_slice()) {
        ([], [command]) => AccessHit::Run(*command),
        ([ix], []) => match &entries[*ix] {
            MenuEntry::Item(i) => AccessHit::Run(i.command),
            _ => AccessHit::Open(*ix),
        },
        ([first, ..], _) => {
            let next = highlighted
                .and_then(|h| rows.iter().copied().find(|&ix| ix > h))
                .unwrap_or(*first);
            AccessHit::Move(next)
        }
        _ => AccessHit::Nothing,
    }
}

/// `hit` with Shift held: Delete's key then deletes permanently, as Shift+Delete does. Every other
/// key is the same with or without it.
pub(super) const fn shift_hit(hit: AccessHit, shift: bool) -> AccessHit {
    match hit {
        AccessHit::Run(MenuCommand::Delete) if shift => AccessHit::Run(MenuCommand::DeleteForever),
        other => other,
    }
}

/// Adds rows to a menu already made (what the pane row folded into "⋯", #474). A row keeps its
/// access key only if no row already there has it, as two rows never share one (#422); "Sort by"
/// beside a folder's Open loses its O. Sharing with a top-row button is fine, as everywhere.
pub(super) fn add_rows(entries: &mut Vec<MenuEntry>, added: Vec<MenuEntry>) {
    let key = |entry: &MenuEntry| match entry {
        MenuEntry::Item(row) => row.access.and_then(|a| a.key.to_lowercase().next()),
        MenuEntry::Submenu { access, .. } => access.and_then(|a| a.key.to_lowercase().next()),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    };
    for mut entry in added {
        if let Some(mine) = key(&entry)
            && entries.iter().any(|row| key(row) == Some(mine))
        {
            match &mut entry {
                MenuEntry::Item(row) => row.access = None,
                MenuEntry::Submenu { access, .. } => *access = None,
                MenuEntry::Actions(_) | MenuEntry::Separator => {}
            }
        }
        entries.push(entry);
    }
}

/// The command a click runs: Shift+click on Delete deletes permanently, as in File Explorer.
pub(super) const fn click_command(command: MenuCommand, shift: bool) -> MenuCommand {
    match command {
        MenuCommand::Delete if shift => MenuCommand::DeleteForever,
        other => other,
    }
}

/// The text a row with `access` draws, and where the key is in it: the label, with the key
/// after it as `(O)` in the CJK form.
pub(super) fn drawn_text(label: SharedString, access: Access) -> (SharedString, usize) {
    if let Some(at) = access.at {
        (label, at)
    } else {
        let at = label.len() + 1;
        (format!("{label}({})", access.key).into(), at)
    }
}

/// The key an icon button underlines in its label: only one that is a letter of it. The CJK form,
/// `(N)` after the text, would crowd the small buttons, so [`button_key`] shows that one instead
/// (#422).
pub(super) const fn button_text_access(access: Option<Access>) -> Option<Access> {
    match access {
        Some(Access { at: Some(_), .. }) => access,
        _ => None,
    }
}

/// The key an icon button shows beside its icon: one that isn't a letter of its label, and only
/// while the underlines are shown.
pub(super) const fn button_key(access: Option<Access>, cues: Cues) -> Option<char> {
    match access {
        Some(Access { key, at: None }) if cues.shown() => Some(key),
        _ => None,
    }
}

/// Access keys in Arke's own menus (#422).
#[cfg(test)]
mod access_tests {
    use super::super::{MenuItem, action, decorate, item};
    use super::*;

    /// No key for these: every letter of their words was taken by something they share a menu
    /// with.
    const NO_KEY: [(&str, &str); 18] = [
        ("en", "tags"),
        ("de", "tags"),
        ("ru", "tags"),
        ("vi", "tags"),
        ("it", "tags"),
        ("uk", "tags"),
        ("fr", "fav_file_remove"),
        ("es", "copy_rel"),
        ("es", "link"),
        ("es", "keep"),
        ("es", "free"),
        ("es", "compare"),
        ("pt-BR", "compare"),
        ("pl", "sync"),
        ("pt-BR", "move_group"),
        ("fr", "move_group"),
        ("it", "move_group"),
        ("vi", "move_group"),
    ];

    /// The own items each menu can show at once, by their `access.*` key. An item that never shows
    /// with another (a folder's "Add to favorites" and "Remove from favorites") is in its own
    /// copy of the menu. "Open with <app>", the pane items and the PC search ones have no key.
    const BUTTONS: &[&str] = &["cut", "copy", "rename", "delete"];

    const MENUS: &[(&str, &str)] = &[
        (
            "folder",
            "open open_tab new search_folder fav_add terminal compress move_new new_window tags \
         shelf copy_path reveal props more new_folder cut copy rename delete copy_rel link keep \
         free",
        ),
        (
            "folder_rm",
            "open open_tab new search_folder fav_remove terminal compress move_new new_window \
         tags shelf copy_path reveal props more new_folder cut copy rename delete copy_rel link \
         keep free",
        ),
        (
            "file_archive",
            "open compress move_new choose_app fav_file_add tags shelf copy_path reveal props more cut \
         copy rename delete extract_to extract_here copy_rel link keep free",
        ),
        (
            "file_archive_rm",
            "open compress move_new choose_app fav_file_remove tags shelf copy_path reveal props more \
         cut copy rename delete extract_to extract_here copy_rel link keep free",
        ),
        (
            "files_archives",
            "open compress move_new tags shelf copy_path reveal props more cut copy rename delete \
         extract_each extract_here copy_rel keep free",
        ),
        (
            "file_image",
            "open compress move_new choose_app fav_file_add tags shelf copy_path reveal props more cut \
         copy rename delete set_bg copy_rel link keep free",
        ),
        (
            "file_image_rm",
            "open compress move_new choose_app fav_file_remove tags shelf copy_path reveal props more \
         cut copy rename delete set_bg copy_rel link keep free",
        ),
        (
            "file_json",
            "open compress move_new choose_app fav_file_add tags shelf copy_path reveal props more cut \
         copy rename delete import copy_rel link keep free",
        ),
        (
            "file_lnk",
            "open compress move_new choose_app fav_file_add tags shelf copy_path reveal props more cut \
         copy rename delete file_location copy_rel link keep free",
        ),
        (
            "background",
            "new paste redo_op view sort_by refresh copy_path open_explorer terminal fav_add \
         props more undo paste_shortcut",
        ),
        (
            "background_rm",
            "new paste redo_op view sort_by refresh copy_path open_explorer terminal fav_remove \
         props more undo paste_shortcut",
        ),
        (
            "view_sub",
            "view_details view_list view_icons view_columns view_photos",
        ),
        // A file's "Open with" (#821): the apps come with their own names, without a key.
        ("open_with_sub", "choose_other"),
        // The folder's "New": Folder, Shortcut and the text document (the other file types
        // Windows registers come with their own names, without a key).
        ("new_bg", "new_sub_folder new_shortcut new_text"),
        ("new_in", "new_file_in new_folder_in"),
        ("sort_sub", "asc desc"),
        (
            "path",
            "copy_address copy_as_path edit_address clear_history",
        ),
        ("drop", "drop_move drop_copy drop_shortcut drop_cancel"),
        ("header", "fit_col fit_cols reset_cols"),
        // The status row's, with tags on and off.
        ("status", "tags_off"),
        ("status_off", "tags_on"),
        (
            "background_op",
            "new paste redo_op view sort_by refresh copy_path open_explorer terminal fav_add \
         props more undo_op",
        ),
        (
            "background_rm_op",
            "new paste redo_op view sort_by refresh copy_path open_explorer terminal fav_remove \
         props more undo_op",
        ),
        // The sidebar's, Home's and the tab strip's menus (#795). A drive or network place has its
        // own rows; a folder in it has "Copy" instead (D#774).
        (
            "side_folder",
            "open_tab fav_add move_list move_tiles rename disconnect eject format cleanup \
         search_net forget secure terminal open_explorer copy_path props",
        ),
        (
            "side_folder_rm",
            "open_tab fav_remove move_list move_tiles move_group rename change_icon reset_icon disconnect \
         eject format cleanup search_net forget secure terminal open_explorer copy_path props",
        ),
        (
            "side_subfolder",
            "open_tab fav_add move_list move_tiles rename terminal open_explorer copy_item \
         copy_path props",
        ),
        (
            "side_subfolder_rm",
            "open_tab fav_remove move_list move_tiles move_group rename change_icon reset_icon terminal \
         open_explorer copy_item copy_path props",
        ),
        // A folder of the tree, with the list's icon buttons.
        (
            "side_tree",
            "open_tab new_window open_split fav_add terminal open_explorer copy_path props more \
         cut copy rename delete",
        ),
        // A recent file on Home, and a favorite that is a file.
        (
            "side_file",
            "open file_location fav_file_add copy_item copy_path props more",
        ),
        (
            "side_file_rm",
            "open file_location fav_file_remove move_group rename change_icon reset_icon copy_item copy_path \
         props more",
        ),
        (
            "side_tab",
            "pin_tab rename_tab dup_tab fav_add close_tab close_others close_right close_dups \
         close_all reopen_tab unsplit close_side save_ws",
        ),
        (
            "side_tab_rm",
            "pin_tab rename_tab dup_tab fav_remove close_tab close_others close_right \
         close_dups close_all reopen_tab unsplit close_side save_ws",
        ),
        // With the window in two sides, and with one folder shown.
        (
            "side_tab_sides",
            "pin_tab rename_tab dup_tab fav_add close_tab close_others close_right close_dups \
         close_all reopen_tab tab_side tab_copy_side unsplit save_ws",
        ),
        (
            "side_tab_sides_rm",
            "pin_tab rename_tab dup_tab fav_remove close_tab close_others close_right \
         close_dups close_all reopen_tab tab_side tab_copy_side unsplit save_ws",
        ),
        (
            "side_tab_beside",
            "pin_tab rename_tab dup_tab fav_add close_tab close_others close_right close_dups \
         close_all reopen_tab tab_beside tab_copy_side save_ws",
        ),
        (
            "side_tab_beside_rm",
            "pin_tab rename_tab dup_tab fav_remove close_tab close_others close_right \
         close_dups close_all reopen_tab tab_beside tab_copy_side save_ws",
        ),
        (
            "side_window",
            "reopen_tab win_min win_max win_restore win_close settings",
        ),
        ("side_recycle", "open_tab fav_remove"),
        // The Recycle Bin page's menu (#844).
        ("recycle", "restore open_from purge"),
    ];

    /// The `access.*` key of each row and the `menu.*`-style key of the label it comes with.
    const LABELS: &str = "open=menu.open open_tab=menu.open_in_new_tab new=menu.new new_folder=menu.new_folder \
         new_sub_folder=menu.new_sub_folder new_shortcut=menu.new_shortcut \
         new_text=menu.new_text_file new_file_in=menu.new_file_in \
         new_folder_in=menu.new_folder_in search_folder=menu.search_in_folder \
         fav_add=sidebar.add_favorite fav_remove=sidebar.remove_favorite \
         fav_file_add=sidebar.add_favorite fav_file_remove=sidebar.remove_favorite \
         terminal=menu.open_terminal extract_to=menu.extract_to extract_each=menu.extract_each \
         extract_here=menu.extract_here set_bg=menu.set_background \
         import=menu.import_settings compress=menu.compress move_new=menu.move_to_new_folder \
         new_window=menu.open_new_window link=menu.go_to_link_target \
         file_location=menu.open_file_location choose_app=menu.open_with_menu \
         choose_other=menu.choose_another_app \
         tags=tag.list tags_off=tag.turn_off tags_on=tag.turn_on shelf=menu.add_to_shelf copy_path=menu.copy_path copy_rel=menu.copy_relative_path \
         reveal=menu.reveal_in_explorer props=menu.properties more=menu.more_options \
         keep=menu.keep_on_device free=menu.free_up_space cut=menu.cut copy=menu.copy \
         copy_item=menu.copy \
         rename=menu.rename delete=menu.delete paste=menu.paste \
         paste_shortcut=menu.paste_shortcut undo=menu.undo \
         undo_op=menu.undo_op redo_op=menu.redo_op refresh=menu.refresh \
         open_explorer=menu.open_in_explorer view=menu.view view_details=menu.view_details \
         view_list=view.list view_icons=view.icons view_columns=settings.view_columns \
         view_photos=view.photos \
         sort_by=settings.sort_by \
         asc=settings.ascending desc=settings.descending copy_address=menu.copy_address \
         copy_as_path=menu.copy_as_path edit_address=menu.edit_address \
         clear_history=menu.clear_history reset_cols=menu.reset_column_order \
         fit_col=menu.fit_column fit_cols=menu.fit_columns \
         drop_move=dnd.menu_move drop_copy=dnd.menu_copy drop_shortcut=dnd.menu_shortcut \
         drop_cancel=dnd.menu_cancel sync=compare.sync_tip compare=compare.compare_tip \
         move_list=sidebar.move_to_list move_tiles=sidebar.move_to_tiles \
         move_group=sidebar.move_to_group \
         change_icon=sidebar.change_icon reset_icon=sidebar.reset_icon \
         disconnect=sidebar.disconnect_drive eject=sidebar.eject format=menu.format_drive \
         cleanup=menu.disk_cleanup search_net=sidebar.search_network \
         forget=sidebar.forget_share secure=sidebar.require_secure pin_tab=sidebar.pin_tab \
         dup_tab=sidebar.duplicate_tab close_tab=sidebar.close_tab \
         close_others=sidebar.close_other_tabs close_all=sidebar.close_all_tabs \
         close_right=sidebar.close_tabs_right close_dups=sidebar.close_duplicate_tabs \
         rename_tab=menu.rename \
         reopen_tab=sidebar.reopen_closed_tab unsplit=sidebar.unsplit \
         close_side=sidebar.close_side tab_side=sidebar.tab_side \
         tab_beside=sidebar.tab_beside tab_copy_side=sidebar.tab_copy_side save_ws=workspaces.save_tabs \
         win_min=window.minimize win_max=window.maximize \
         win_restore=window.restore win_close=window.close settings=settings.menu \
         restore=recycle.restore open_from=recycle.open_from purge=recycle.purge";

    /// The pane row's "⋯" adds to a menu (#474): "Sort by" to the selection's, and in a split
    /// tab synchronized browsing and compare to it or to the folder's.
    fn more_menus() -> Vec<(String, String)> {
        const SELECTION: [&str; 7] = [
            "folder",
            "folder_rm",
            "file_archive",
            "files_archives",
            "file_image",
            "file_json",
            "file_lnk",
        ];
        MENUS
            .iter()
            .filter_map(|(menu, names)| {
                let added = if menu.starts_with("background") {
                    "sync compare"
                } else if SELECTION.contains(menu) {
                    // "Sort by" comes too, but keeps its key only where no row has it
                    // (`add_rows`): beside Open, every language's is taken.
                    "sync compare"
                } else {
                    return None;
                };
                Some((format!("{menu}, from ⋯"), format!("{names} {added}")))
            })
            .collect()
    }

    fn letter(locale: &str, name: &str) -> Option<char> {
        let key = access_key(name);
        let text = t!(key.as_str(), locale = locale);
        assert!(text != key.as_str(), "{locale}: {key} is not translated");
        text.chars().next().filter(|c| c.is_alphanumeric())
    }

    /// Row `name`'s label key from [`LABELS`] (`label_key`), or on Linux the file manager rows'
    /// own words ([`access_key`]).
    fn label_of(name: &str, label_key: &'static str) -> &'static str {
        match name {
            "reveal" if cfg!(target_os = "linux") => "menu.reveal_in_file_manager",
            "open_explorer" if cfg!(target_os = "linux") => "menu.open_in_file_manager",
            _ => label_key,
        }
    }

    /// On Linux, "Show in File Manager" in the languages where a row of the file menus has every
    /// letter of it: File Explorer's X, after the text (`access.reveal_linux`).
    const LINUX_AFTER_THE_TEXT: [(&str, &str); 4] = [
        ("en", "reveal"),
        ("de", "reveal"),
        ("fr", "reveal"),
        ("it", "reveal"),
    ];

    #[test]
    fn no_two_items_of_a_menu_share_an_access_key() {
        let menus: Vec<(String, String)> = MENUS
            .iter()
            .map(|(menu, names)| ((*menu).to_owned(), (*names).to_owned()))
            .chain(more_menus())
            .collect();
        for locale in arke_lang::codes() {
            for (menu, names) in &menus {
                let mut seen: Vec<(char, &str)> = Vec::new();
                for name in names.split_whitespace() {
                    let Some(letter) = letter(locale, name) else {
                        assert!(
                            NO_KEY.iter().any(|&(l, n)| l == locale && n == name),
                            "{locale}: access.{name} has no letter"
                        );
                        continue;
                    };
                    // Unicode lower case: a Russian letter is Cyrillic, not ASCII.
                    let letter = letter.to_lowercase().next().unwrap_or(letter);
                    // A row may share its letter with a top-row button: the letter only
                    // highlights the row (`access_hit`). Two rows or two buttons may not.
                    let is_button = |n: &str| BUTTONS.contains(&n);
                    let button = is_button(name);
                    if let Some((_, other)) = seen
                        .iter()
                        .find(|(l, o)| *l == letter && is_button(o) == button)
                    {
                        panic!("{locale}, {menu}: {other} and {name} share the key {letter}");
                    }
                    seen.push((letter, name));
                }
            }
        }
    }

    /// Letters taken from File Explorer that its own words have and ours don't: "Pin to Quick
    /// access" is Q there, and so is our "Add to favorites" (#702), shown as `(Q)` after the text.
    const AFTER_THE_TEXT: [(&str, &str); 4] = [
        ("en", "fav_add"),
        ("en", "fav_remove"),
        ("en", "fav_file_add"),
        ("en", "fav_file_remove"),
    ];

    /// A letter that is not in its label would fall back to `(K)` after the text, which is right
    /// but not what our own languages are meant to do: every language whose keys are `InWord`
    /// (the Western ones, and Russian: Cyrillic letters of its words, not Latin ones after the
    /// text) has its letter in its word. Chinese, Japanese, Korean and Thai write it after.
    #[test]
    fn every_letter_of_a_language_with_keys_in_its_words_is_in_its_label() {
        for lang in arke_lang::LANGS
            .iter()
            .filter(|lang| !lang.keys_after_text())
        {
            let locale = lang.code;
            for pair in LABELS.split_whitespace() {
                let (name, label_key) = pair.split_once('=').expect("name=key");
                let Some(letter) = letter(locale, name) else {
                    continue;
                };
                if AFTER_THE_TEXT.contains(&(locale, name))
                    || cfg!(target_os = "linux") && LINUX_AFTER_THE_TEXT.contains(&(locale, name))
                {
                    continue;
                }
                let label_key = label_of(name, label_key);
                let label = t!(label_key, locale = locale, name = "", dest = "", op = "");
                let access = access_in(locale, name, &label, None).expect("a letter");
                assert!(
                    access
                        .at
                        .is_some_and(|at| label[at..].starts_with(access.key)),
                    "{locale}: {letter} is not in {label:?} ({name})"
                );
            }
        }
    }

    /// The letters File Explorer's menu has for the same commands (#702, M-1): Open with H, Copy
    /// path A, Pin to Quick access Q, New › Folder F and Shortcut S; Arke's own ones made way
    /// (the shelf L), File Explorer itself is X everywhere, and More options keeps I. Chinese uses
    /// the same letters, written as `(H)` after the text.
    #[test]
    fn the_letters_follow_file_explorer() {
        let want = [
            ("choose_app", 'H'),
            ("shelf", 'L'),
            ("copy_path", 'A'),
            ("fav_add", 'Q'),
            ("fav_remove", 'Q'),
            ("open_explorer", 'X'),
            ("reveal", 'X'),
            ("new", 'W'),
            ("new_sub_folder", 'F'),
            ("new_shortcut", 'S'),
            ("more", 'I'),
        ];
        // Not every language: these are the ones compared with File Explorer's menu; the letters
        // of the others were chosen by hand to fit their words.
        for locale in ["en", "zh-TW", "zh-CN"] {
            for (name, letter_wanted) in want {
                // On Linux the row naming the desktop's file manager takes a letter of that
                // (`access_key`).
                if cfg!(target_os = "linux") && locale == "en" && name == "open_explorer" {
                    continue;
                }
                assert_eq!(
                    letter(locale, name),
                    Some(letter_wanted),
                    "{locale}: access.{name}"
                );
            }
        }
    }

    #[test]
    fn a_language_with_keys_after_its_text_writes_every_key_there() {
        for lang in arke_lang::LANGS
            .iter()
            .filter(|lang| lang.keys_after_text())
        {
            let locale = lang.code;
            for pair in LABELS.split_whitespace() {
                let (name, label_key) = pair.split_once('=').expect("name=key");
                let label_key = label_of(name, label_key);
                let label = t!(label_key, locale = locale, name = "", dest = "", op = "");
                let access = access_in(locale, name, &label, None).expect("a letter");
                assert_eq!(access.at, None, "{locale}: {name}");
                assert!(access.key.is_ascii_uppercase(), "{locale}: {name}");
            }
        }
    }

    #[test]
    fn the_key_is_the_first_occurrence_of_the_letter_outside_what_was_put_in() {
        let at = |letter, label, skip| derive_access(letter, label, skip, false);
        assert_eq!(
            at('c', "Copy", None),
            Access {
                key: 'C',
                at: Some(0)
            }
        );
        assert_eq!(
            at('P', "Copy path", None),
            Access {
                key: 'p',
                at: Some(2)
            }
        );
        // The name put in is passed over: "Move to a" has its own `o` first.
        assert_eq!(at('o', "Move to Zoo", Some("Zoo")).at, Some(1));
        assert_eq!(at('z', "Move to Zoo", Some("Zoo")).at, None);
        // A letter the label doesn't have, and a language that writes it after the text.
        assert_eq!(at('q', "Copy", None), Access { key: 'Q', at: None });
        assert_eq!(
            derive_access('c', "複製", None, true),
            Access { key: 'C', at: None }
        );
    }

    fn keyed(label: &str, letter: char, command: MenuCommand) -> MenuEntry {
        match item(label.to_owned(), None, command) {
            MenuEntry::Item(row) => MenuEntry::Item(MenuItem {
                access: Some(derive_access(letter, label, None, false)),
                ..row
            }),
            other => other,
        }
    }

    fn off(label: &str, letter: char, command: MenuCommand) -> MenuEntry {
        match keyed(label, letter, command) {
            MenuEntry::Item(row) => MenuEntry::Item(MenuItem {
                enabled: false,
                ..row
            }),
            other => other,
        }
    }

    fn button(label: &str, letter: char, command: MenuCommand, enabled: bool) -> MenuItem {
        MenuItem {
            access: Some(derive_access(letter, label, None, false)),
            ..action(label.to_owned(), command, enabled)
        }
    }

    fn submenu(label: &str, letter: char, enabled: bool) -> MenuEntry {
        MenuEntry::Submenu {
            label: label.to_owned().into(),
            access: Some(derive_access(letter, label, None, false)),
            enabled,
            icon: None,
            glyph: None,
            children: Vec::new(),
            shell: false,
            lazy: None,
            key: None,
            pin: None,
        }
    }

    /// Rows "⋯" adds keep their key only where no row has it yet (#474).
    #[test]
    fn rows_added_to_a_menu_give_up_a_key_a_row_has() {
        use MenuCommand as C;
        let mut entries = vec![
            keyed("Open", 'o', C::Open),
            MenuEntry::Actions(vec![button("Rename", 'm', C::Rename, true)]),
        ];
        add_rows(
            &mut entries,
            vec![
                MenuEntry::Separator,
                submenu("Sort by", 'o', true),
                keyed("Synchronized browsing", 'n', C::ToggleSync),
                keyed("Compare folders", 'm', C::ToggleCompare),
            ],
        );
        let keys: Vec<Option<char>> = entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item(row) => row.access.map(|a| a.key),
                MenuEntry::Submenu { access, .. } => access.map(|a| a.key),
                _ => None,
            })
            .collect();
        // Sort by loses the O Open has; Compare keeps the M it shares with a button.
        assert_eq!(keys, [Some('O'), None, None, None, Some('n'), Some('m')]);
        assert_eq!(access_hit(&entries, None, 'o'), AccessHit::Run(C::Open));
    }

    /// A key belongs to the first row to have it: the menus built outside the file list's never
    /// light two rows with one letter (#795).
    #[test]
    fn a_menu_gives_a_key_to_one_row_only() {
        let keys = assign_access(&[
            (Some("terminal"), "Open in Terminal"),
            (None, "Loading…"),
            (Some("terminal"), "Open in Terminal"),
            (Some("props"), "Properties"),
        ]);
        assert_eq!(keys[0].map(|a| a.key), Some('T'));
        assert_eq!(keys[1], None);
        assert_eq!(keys[2], None, "the second T gives it up");
        assert_eq!(keys[3].map(|a| a.key), Some('r'));
    }

    #[test]
    fn a_letter_with_one_match_runs_it_shift_or_not() {
        use MenuCommand as C;
        let entries = [
            keyed("Open", 'o', C::Open),
            keyed("Cut", 't', C::Cut),
            keyed("Copy", 'c', C::Copy),
        ];
        assert_eq!(access_hit(&entries, None, 'c'), AccessHit::Run(C::Copy));
        assert_eq!(access_hit(&entries, Some(0), 'C'), AccessHit::Run(C::Copy));
        assert_eq!(access_hit(&entries, None, 'T'), AccessHit::Run(C::Cut));
    }

    #[test]
    fn open_in_terminal_takes_t_and_shares_it_with_cut() {
        use MenuCommand as C;
        let label = t!("menu.open_terminal", locale = "en");
        let access = access_in("en", "terminal", &label, None).expect("a letter");
        assert_eq!(access.key, 'T');
        let entries = [
            keyed("Cut", 't', C::Cut),
            keyed("Open in Terminal", 't', C::OpenTerminal),
        ];
        // The first T lights one, the next moves to the other, and a third wraps.
        assert_eq!(access_hit(&entries, None, 't'), AccessHit::Move(0));
        assert_eq!(access_hit(&entries, Some(0), 't'), AccessHit::Move(1));
        assert_eq!(access_hit(&entries, Some(1), 't'), AccessHit::Move(0));
        // Alone, it runs at once.
        assert_eq!(
            access_hit(&entries[1..], None, 't'),
            AccessHit::Run(C::OpenTerminal)
        );
    }

    #[test]
    fn shift_with_deletes_key_deletes_for_good_and_nothing_else_changes() {
        use MenuCommand as C;
        let buttons = MenuEntry::Actions(vec![
            button("Cut", 't', C::Cut, true),
            button("Delete", 'd', C::Delete, true),
        ]);
        let entries = [keyed("Open", 'o', C::Open), buttons];
        let hit = |typed, shift| shift_hit(access_hit(&entries, None, typed), shift);
        assert_eq!(hit('D', true), AccessHit::Run(C::DeleteForever));
        assert_eq!(hit('d', false), AccessHit::Run(C::Delete));
        assert_eq!(hit('T', true), AccessHit::Run(C::Cut));
        assert_eq!(hit('O', true), AccessHit::Run(C::Open));
        assert_eq!(hit('Z', true), AccessHit::Nothing);
    }

    #[test]
    fn a_button_sharing_a_rows_key_is_not_underlined() {
        use MenuCommand as C;
        let mut entries = [
            keyed("Open in Terminal", 't', C::OpenTerminal),
            MenuEntry::Actions(vec![
                button("Cut", 't', C::Cut, true),
                button("Copy", 'c', C::Copy, true),
            ]),
        ];
        decorate(&mut entries);
        let MenuEntry::Actions(items) = &entries[1] else {
            return;
        };
        assert_eq!(items[0].access, None);
        assert!(items[1].access.is_some());
        // The row is now the only T, so it runs at once.
        assert_eq!(
            access_hit(&entries, None, 't'),
            AccessHit::Run(C::OpenTerminal)
        );
    }

    #[test]
    fn a_submenu_with_the_key_is_opened() {
        use MenuCommand as C;
        let entries = [keyed("Open", 'o', C::Open), submenu("New", 'w', true)];
        assert_eq!(access_hit(&entries, None, 'w'), AccessHit::Open(1));
    }

    #[test]
    fn rows_sharing_a_key_take_turns_and_wrap() {
        use MenuCommand as C;
        let entries = [
            keyed("Copy", 'c', C::Copy),
            keyed("Open", 'o', C::Open),
            keyed("Copy path", 'c', C::CopyPath),
            keyed("Cut", 't', C::Cut),
        ];
        assert_eq!(access_hit(&entries, None, 'c'), AccessHit::Move(0));
        assert_eq!(access_hit(&entries, Some(0), 'c'), AccessHit::Move(2));
        assert_eq!(access_hit(&entries, Some(2), 'c'), AccessHit::Move(0));
        // From a row that doesn't have the key: the next one after it.
        assert_eq!(access_hit(&entries, Some(1), 'c'), AccessHit::Move(2));
    }

    #[test]
    fn a_key_nothing_has_does_nothing() {
        use MenuCommand as C;
        let entries = [
            keyed("Open", 'o', C::Open),
            keyed("Cut", 't', C::Cut),
            MenuEntry::Separator,
        ];
        assert_eq!(access_hit(&entries, Some(1), 'z'), AccessHit::Nothing);
        assert_eq!(access_hit(&[], None, 'o'), AccessHit::Nothing);
    }

    #[test]
    fn disabled_rows_are_skipped() {
        use MenuCommand as C;
        let entries = [
            off("Copy", 'c', C::Copy),
            keyed("Copy path", 'c', C::CopyPath),
        ];
        assert_eq!(access_hit(&entries, None, 'c'), AccessHit::Run(C::CopyPath));
        let entries = [off("Copy", 'c', C::Copy), off("Cut", 't', C::Cut)];
        assert_eq!(access_hit(&entries, None, 'c'), AccessHit::Nothing);
        assert_eq!(
            access_hit(&[submenu("View", 'v', false)], None, 'v'),
            AccessHit::Nothing
        );
    }

    #[test]
    fn the_icon_row_takes_part_with_its_own_letters() {
        use MenuCommand as C;
        let buttons = MenuEntry::Actions(vec![
            button("Cut", 't', C::Cut, true),
            button("Delete", 'd', C::Delete, false),
            button("Rename", 'n', C::Rename, true),
        ]);
        let entries = [keyed("Open", 'o', C::Open), buttons.clone()];
        assert_eq!(access_hit(&entries, None, 't'), AccessHit::Run(C::Cut));
        assert_eq!(access_hit(&entries, None, 'n'), AccessHit::Run(C::Rename));
        // Disabled, like the rows.
        assert_eq!(access_hit(&entries, None, 'd'), AccessHit::Nothing);
        // A row and a button with the same key: the row takes the highlight, nothing runs.
        let entries = [keyed("Cut all", 't', C::Open), buttons];
        assert_eq!(access_hit(&entries, None, 't'), AccessHit::Move(0));
    }

    #[test]
    fn the_underlines_follow_how_the_menu_opened() {
        // Opened with the mouse: hidden, until a key is pressed in it.
        let mut cues = Cues::opened(false, false);
        assert!(!cues.shown());
        cues.pressed();
        assert!(cues.shown());
        // Opened from the keyboard, or with Windows set to always underline them: shown.
        assert!(Cues::opened(true, false).shown());
        assert!(Cues::opened(false, true).shown());
        assert!(!Cues::default().shown());
    }

    #[test]
    fn icon_buttons_never_write_their_key_after_the_text() {
        let off = Cues::opened(false, false);
        let on = Cues::opened(true, false);
        // The CJK form: no "(N)" in the text; N shows beside the icon, with the underlines only.
        let cjk = Some(derive_access('n', "新增資料夾", None, true));
        assert_eq!(button_text_access(cjk), None);
        assert_eq!(
            (button_key(cjk, off), button_key(cjk, on)),
            (None, Some('N'))
        );
        // A letter of the label: underlined in it, as in the rows, and nothing beside the icon.
        let latin = Some(derive_access('n', "New folder", None, false));
        assert_eq!(button_text_access(latin), latin);
        assert_eq!(button_key(latin, on), None);
        // A Latin label without the letter shows it beside the icon too.
        let missing = Some(derive_access('x', "Delete", None, false));
        assert_eq!(button_text_access(missing), None);
        assert_eq!(button_key(missing, on), Some('X'));
        assert_eq!(
            (button_text_access(None), button_key(None, on)),
            (None, None)
        );
    }
}
