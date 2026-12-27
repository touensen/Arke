// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The drop policy: what letting go of a drag does where the pointer is, and what the drag shows
//! on its way there. [`decide`] is a pure function of the drag and the place under the pointer;
//! every surface that takes drops classifies its place ([`Target`], [`Zone`], [`Dest`]), asks it,
//! and applies the answer: `can_drop` and the highlight, the drag card's line, the cursor Windows
//! shows for a drag from another program, the spring-loaded countdown, and the drop itself. This
//! comment is the specification; the table in the tests holds a row for each rule.
//!
//! # Principles
//!
//! 1. Keys and behavior match File Explorer, unless Arke has a reason written down here.
//! 2. The same object behaves the same wherever it is shown (a folder in the list, the columns,
//!    the path bar, the sidebar's tree or favorites, the rail, a tab, a Home card) and wherever
//!    the drag came from (Arke's list, the shelf, another program, a touch screen).
//! 3. The feedback tells the truth: the highlight, the drag card's line and the cursor say what
//!    the drop will do, and over a place that takes nothing they say so.
//! 4. Esc cancels fully: nothing is dropped, and spring-loaded folders and live reorders go back
//!    to how they were when the drag started. This function isn't asked then; each surface keeps
//!    what it needs to go back.
//!
//! # Keys, on a folder
//!
//! - No key: a move on the same volume, a copy to another volume, to or from a server, a phone or
//!   an archive ([`Payload::volume`], [`Dest::volume`]: a server's or a phone's volume is its
//!   origin and an archive's the archive, so a move within one stays a move).
//! - Ctrl copies, Shift moves, Ctrl+Shift makes shortcuts. Shortcuts can only be made in folders
//!   Windows' shell has ([`DestKind::Local`], [`DestKind::Unc`]); on a server, on a phone or in an
//!   archive Ctrl+Shift copies.
//! - Only a zip takes anything, or gives something away in a move. Over any other archive
//!   ([`DestKind::FixedArchive`]) the card says it can't be changed.
//! - A phone or other device takes what it said it can: over a storage it said is read-only, or
//!   its top, the card says it takes nothing ([`DestKind::FixedPhone`]), as File Explorer offers
//!   no drop there. Nothing is taken there to fail afterwards (#737).
//! - Alt, or a drag with the right button, asks with Arke's own menu ([`Op::Ask`]). Its first
//!   item (its `default`) is what the same drop would do with no key held (in the folder the
//!   items are in already, where that is nothing, a copy: see Folders). This holds for
//!   every drag that ends in a folder: Arke's own, files from another program, virtual files and
//!   shell drops alike, and for the Recycle Bin (see there).
//!   Reason for not following File Explorer (where Alt makes shortcuts): dragging with the right
//!   button is hard on a touchpad, and Alt is the way to the menu that works everywhere. Ctrl+Shift
//!   still makes shortcuts, as in File Explorer.
//! - A drag on a touch screen ([`Button::Touch`]) follows the same rules as the left button.
//! - What another program lets be done with its files ([`Allowed`]) bounds all of this: what it
//!   doesn't allow becomes a copy, and the menu doesn't offer it. Files that can only be copied
//!   (virtual files, and files a program extracted to the temp folder for the drop, which Arke
//!   holds and moves in itself) are copied whatever the keys; a menu still asks, with a copy
//!   only.
//! - A shell drop names no files, so it has no volume: with no key it is a copy. The keys (or what
//!   the menu chose) go to the folder's own drop target in the shell, which does the drop. Servers
//!   and phones have no such drop target and take no shell drop.
//! - With Alt or the right button a shell drop still goes to the shell, with the menu's default:
//!   the program checks the outcome as soon as the drop returns, so it can't wait for a menu.
//! - Folders among files dragged in from another program are known only once a background check
//!   answers; over 64 items it isn't run, and such a drag adds nothing to the favorites.
//!
//! # The drag default
//!
//! [`DragDefault`] is what a drag with no key does. [`DragDefault::Explorer`] (the default) follows
//! the volume rule above. [`DragDefault::Copy`] always copies, as Total Commander and Double
//! Commander do; Shift still moves. It is the setting `drag_default`, which the setup guide's
//! Total / Double Commander preset sets to [`DragDefault::Copy`] (`onboarding.rs`, with its basis
//! in `docs/onboarding-presets.md`); Settings has no row for it yet.
//!
//! # The shelf
//!
//! - Files let go on the shelf (its sidebar row, the rail's Shelf button) join it
//!   ([`Op::AddToShelf`]): nothing is moved or copied, so the keys don't matter there. Virtual
//!   files and shell drops aren't anywhere the shelf could point to, and the shelf's own items are
//!   on it already: it takes none of them.
//! - Shelf items dragged into a folder are copied unless Shift is held, whatever the volumes: the
//!   shelf only holds them, and they stay where they are unless asked. Ctrl+Shift makes shortcuts.
//!   The menu's first item is the copy, the same as the drop with no key.
//! - Dragged out to another program, shelf items are offered as a copy or shortcuts, and as a move
//!   only while Shift is held ([`Op::HandOut`]) when the drag leaves the window: Windows takes the
//!   offer then, and keys pressed later don't change it.
//!
//! # Tags
//!
//! - A picture, an icon, a program or a shortcut let go on a saved workspace's icon becomes that
//!   icon ([`Op::SetIcon`]) and stays where it is.
//! - Files let go on a tag in the list of tags get it ([`Op::AddTag`]) and stay where they are, so
//!   the keys don't matter there either. Only what is on the disk to stay can have one.
//!
//! # Folders
//!
//! Every place that shows a folder takes the same drags in the same way: Arke's files, the shelf's,
//! files from another program, virtual files and shell drops. A folder doesn't take a drop into
//! the folder the items are in already, or into one of the dragged folders ([`Dest::useful`]), and
//! one in an archive that can't be changed takes none. A zip's own icon takes them as the folder
//! it is (#1490), also among the favorites ([`Role::FavoriteZip`]).
//! With Alt or the right button, the folder the items are in already ([`Dest::here`]) asks
//! with a copy first and shortcuts, and no move, as File Explorer's right drag offers "Copy
//! here" and "Create shortcuts here" there (#667). Ctrl alone there makes a copy beside the items
//! ("a - Copy.txt", which Windows names), as File Explorer's Ctrl drag does; Shift and
//! Ctrl+Shift do nothing there.
//!
//! # The Recycle Bin
//!
//! - Files let go on the Recycle Bin (its sidebar row, its rail icon) are recycled; with Shift
//!   held they are deleted permanently, after the usual confirm. As in File Explorer.
//! - Alt and the right button ask, as on every other place; File Explorer too shows a menu on a
//!   right-drag onto the bin. The menu offers to recycle or to delete permanently
//!   ([`Offers::Deletes`]); its first item is what the drop would do without Alt and the right
//!   button: the permanent delete while Shift is held, else the recycle.
//! - So the keys matter here (Shift, Alt), and the keys hint is the bin's own
//!   ([`DropDecision::keys_hint`]).
//! - Virtual files, shell drops and files held in the temp folder aren't anywhere to recycle from,
//!   and a program that doesn't let its files be moved doesn't let them be recycled.
//!
//! # Items dragged out of the Recycle Bin
//!
//! - They go into a folder on this computer (a drive or a share): a move out of the bin, which
//!   restores them there ([`Source::Recycled`], #739). Keys and the button change nothing: the bin
//!   has no copy, no shortcuts and no menu, as in File Explorer. A server or a phone takes no
//!   restore.
//! - Dragged out of the window they go on in Windows, offered as a move only
//!   ([`Op::HandOut`]).
//! - They aren't added to the favorites or the shelf, aren't recycled again, and open no program.
//!
//! # Favorites
//!
//! - A folder target in the favorites (a tile or a pinned row) takes a drop into the folder, like
//!   any folder. Only thin bands at an item's edges ([`Zone::EdgeBefore`], [`Zone::EdgeAfter`]),
//!   the gaps between items, the Favorites heading and the "Add to favorites" slot
//!   ([`Target::FavoritesGap`]) add the dragged items to the favorites there. How thick the bands
//!   are is the view's business, and that a tile's are none for a program: a file has no tile.
//! - Only folders, programs and shortcuts are added ([`Folders::OrPrograms`], #1444). If any
//!   dragged item is something else, or it is not known yet whether one is ([`Folders::Unknown`]:
//!   the feedback mustn't promise an insertion the drop may not do), nothing is inserted: an edge
//!   drops into the folder, and a gap takes nothing. Another file becomes a favorite from its menu
//!   only: files are mostly dragged to a favorite to go into it, all of its row then.
//! - Paths in the temp folder are never added: they are gone once the program that put them there
//!   is done.
//! - Over the Recycle Bin row (always last in the pinned list) the edges add above it.
//! - A tab showing a folder is added wherever it is let go over the favorites: it has nothing to
//!   drop into a folder. A tab showing a page adds nothing.
//! - A favorite dragged over the favorites (or the Recycle Bin row) is moved there. Let go on any
//!   other place that takes drops, or on the sidebar's empty space, it does nothing and goes back.
//!   It leaves the favorites when let go where nothing takes it ([`Target::Nothing`],
//!   [`Target::Outside`]) and on a list's blank space ([`Role::ListBackground`]: the list and the
//!   columns' background, the preview pane): the list fills the window, so if it kept the favorite
//!   there, one could only be taken off by dragging it out of the window. Over a folder in the
//!   list it stays. Where it would leave, the drag card shows so, and Undo brings it back.
//!
//! # Programs
//!
//! - Files let go on a program, a batch script (`.exe`, `.bat`, `.cmd`) or a shortcut to a file
//!   ([`Target::Program`], its list row or tile) are opened with it, as File Explorer does
//!   ([`Op::OpenWith`]): it starts with the files as its arguments, in its own folder. A shortcut
//!   starts what it points to; one to a folder is that folder (see Shortcuts).
//! - Nothing is moved or copied, so the keys and the button don't matter: Alt and a right drag
//!   open them too. The card says "Open with" and the program's name ([`Label::OpenWith`]); the
//!   cursor shows a copy, as File Explorer's does.
//! - Only files on disk can be handed to a program: not virtual files or a shell drop, which
//!   aren't anywhere yet, and not files on a server or a phone. A program on a server or a phone
//!   isn't run, and a program dragged onto itself does nothing ([`Dest::useful`]).
//! - A PowerShell script isn't one: File Explorer doesn't run one on a drop (it registers no drop
//!   handler), and Arke starts PowerShell only for "Open in Terminal".
//! - Programs don't spring: there is nothing to open on the way.
//!
//! # Shortcuts
//!
//! - A shortcut to a folder is that folder, as in File Explorer (#1786): everything under Keys and
//!   Folders holds with the folder it leads to as the destination, its volume included, and the
//!   card names that folder. It is a [`Role::ListRow`] wherever it is shown: it doesn't spring. A
//!   link the disk itself follows (a symbolic link, a junction) is a folder already.
//! - Any other shortcut is what it was: in a list, a program (see there). Among search results and
//!   in the columns left of the current one, where programs take nothing themselves, it is the
//!   place behind it.
//! - Where it leads is read from the shortcut, in the background, the first time a drag comes over
//!   it. Until that is known ([`Target::UnreadShortcut`]) the card says the shortcut is being
//!   read, and promises neither a move nor a program. Let go then, the drop waits for the answer
//!   and does what it would have done with it, with the keys and the button it was let go with
//!   ([`Op::WaitForShortcut`]). Drops that must be handed on before they return can't wait: a shell
//!   drop, and files of a program that allows no shortcuts to them, which may be placeholders for
//!   the shell's copy (#699). Nothing takes those until the answer is there.
//! - A shortcut records whether its target is a folder. On a fixed disk the target is looked at
//!   first. Elsewhere (a server that may not answer, a stick) the record counts at once: a file's
//!   isn't touched, and a folder's is put right if a look finds otherwise.
//! - If the folder it leads to is gone ([`Target::BrokenShortcut`]) nothing is taken, and the card
//!   says the shortcut leads nowhere. One to a file that is gone stays a program: Windows looks for
//!   the file where it moved to, or says that it is missing. Without a record, a path with no
//!   extension or with a separator at its end was a folder's.
//! - A shortcut among the dragged items isn't read: let go on itself it does nothing.
//!
//! # Spring-loading
//!
//! Holding a drag over some places acts after [`SPRING_DELAY`], the same for every place and for
//! drags from Arke or from another program. It is undone when the drag ends without a drop.
//! - A sidebar tree row whose folder has subfolders expands ([`SpringAction::Expand`]), as File
//!   Explorer's navigation pane does: the subfolders are right there to drop on, and the list
//!   doesn't change under the user.
//! - Other places that show a folder open it in the tab ([`SpringAction::Open`]): a tree row
//!   without subfolders, a favorite, a path bar segment (not the last one, which is open already),
//!   a rail icon, a Home card.
//! - A tab that isn't the active one comes forward ([`SpringAction::Activate`]), the Back button
//!   goes back, and the path bar's "..." lists its levels as places to drop on.
//! - Folders in the list, the columns and the levels menu don't spring, as in File Explorer's
//!   file list: the list would change under the pointer.
//! - No countdown runs while an edge would add to the favorites, nor for favorites and tabs, which
//!   are reordered rather than dropped.
//!
//! # The split button
//!
//! - One folder let go on a pane's split button opens beside that pane, two open side by side, the
//!   first in that pane (#2405). Nothing is moved or copied, so the keys don't matter there.
//! - Files, more folders than there are sides, and folders held in the temp folder aren't taken.
//!   What isn't known yet to be a folder isn't either.
//!
//! # Where nothing takes the drop
//!
//! `accepts` is false, nothing is highlighted, and the cursor shows no drop
//! ([`DropDecision::ole_effect`] is `None`). The card says to drag onto a folder.
//!
//! # Feedback
//!
//! - The highlight depends on what the drop does ([`Highlight`]), never on where the drag came
//!   from. The list's background isn't highlighted: a wash over the whole list says nothing; the
//!   card names its folder.
//! - The card's line ([`Label`]) is a locale key; Move and Copy name the folder. The keys hint
//!   shows only where the keys change the drop ([`DropDecision::keys_matter`]), and names the keys
//!   that do ([`DropDecision::keys_hint`]).
//! - The cursor for a drag from another program shows [`DropDecision::ole_effect`]. A shell drop
//!   shows what its keys ask for; the shell says what it does only once dropped.
//!
//! # Outside this function
//!
//! - Windows hears that a drop from another program was a copy, whatever Arke did: Arke moves the
//!   files itself, and a program told they were moved may delete them.
//! - A drop menu on a folder ([`Op::Ask`] with [`Offers::Transfers`]) also lists, after Arke's own
//!   items, what the folder's drag-and-drop handlers add (an archiver's "Extract here"), as File
//!   Explorer's does; they run in the menu host (`explorer/menu/drop_parts.rs`).
//! - Reorders of tabs, Home cards, column headers and menu rows are their lists' own business, as
//!   are the tab strip, the split zone and tabs dragged to other windows.

use std::time::Duration;

use crate::platform::DropEffect;

/// How long a drag rests over a place before it springs ([`Spring`]): one delay for every place.
pub(crate) const SPRING_DELAY: Duration = Duration::from_millis(800);

/// Where a drag comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// Files dragged from a listing in Arke: list rows and tiles, the columns, search results.
    Files,
    /// Items dragged from the shelf, which only holds them.
    Shelf,
    /// Files another program names (File Explorer, the desktop, an archiver).
    External,
    /// Files another program has that aren't on disk yet (an Outlook attachment, a browser image,
    /// a zip folder): read from it while the drop is handled, so they can only be copied.
    Virtual,
    /// A drag from another program that lists files but names none (#553): the drop goes to the
    /// folder's own drop target in the shell.
    Shell,
    /// Items dragged out of the Recycle Bin page. They can only be moved out of the bin (restored
    /// where they are let go), as in File Explorer: there is no copy and no shortcut, and the
    /// keys and the button change nothing.
    Recycled,
    /// A favorite dragged from the sidebar. Never a file drag.
    Favorite,
    /// A tab, `folder` when it shows a folder (not Home, Settings or the Recycle Bin).
    Tab { folder: bool },
}

/// Whether the dragged items are folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Folders {
    All,
    /// They are folders and programs (or shortcuts), or programs alone.
    OrPrograms,
    /// At least one is something else.
    NotAll,
    /// Not known yet (files from another program, checked in the background).
    Unknown,
}

/// What a file drag carries, as far as the policy cares. Read when the drag starts, never again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Payload<'a> {
    /// How many items it has, as far as they have names.
    pub(crate) count: usize,
    pub(crate) folders: Folders,
    /// Files another program extracted to the temp folder for this drop, which Arke holds: they
    /// are gone from where they were once the drop returns.
    pub(crate) in_temp: bool,
    /// It is one file, of a kind an icon can be made from.
    pub(crate) gives_icon: bool,
    /// The volume every dragged item is on (a drive or share root, lowercased; a server's or a
    /// phone's origin). `None` when they are on several or it isn't known.
    pub(crate) volume: Option<&'a str>,
}

/// What another program lets be done with the files it drags (`DROPEFFECT` of its `DoDragDrop`).
/// Arke's own drags allow everything. Also what a drop menu on a folder offers
/// ([`Offers::Transfers`]) and what is offered to another program ([`Op::HandOut`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Allowed {
    pub(crate) copy: bool,
    pub(crate) moves: bool,
    pub(crate) links: bool,
}

impl Allowed {
    /// Copy, move and shortcuts.
    pub(crate) const ALL: Self = Self {
        copy: true,
        moves: true,
        links: true,
    };

    /// A copy only (a browser's files).
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "what a program allows is read from its drag")
    )]
    pub(crate) const COPY: Self = Self {
        copy: true,
        moves: false,
        links: false,
    };

    const fn has(self, transfer: Transfer) -> bool {
        match transfer {
            Transfer::Copy => self.copy,
            Transfer::Move => self.moves,
            Transfer::Link => self.links,
        }
    }

    /// `wanted` if allowed, else the first allowed of copy, move and shortcuts.
    fn pick(self, wanted: Transfer) -> Option<Transfer> {
        if self.has(wanted) {
            return Some(wanted);
        }
        [Transfer::Copy, Transfer::Move, Transfer::Link]
            .into_iter()
            .find(|t| self.has(*t))
    }

    fn count(self) -> usize {
        usize::from(self.copy) + usize::from(self.moves) + usize::from(self.links)
    }
}

/// The place under the pointer, as the surface classifies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// A place that shows a folder; [`DropInput::dest`] says which.
    Folder(Role),
    /// A program, a batch script or a shortcut to a file in the list (a row or a tile), which
    /// opens files dropped on it; [`DropInput::dest`] is it.
    Program,
    /// A shortcut that isn't read yet: it may lead to a folder or to a file.
    UnreadShortcut,
    /// A shortcut to a folder that is gone.
    BrokenShortcut,
    /// The Recycle Bin: its sidebar row or rail icon.
    RecycleBin,
    /// The shelf: its sidebar row or the rail's Shelf button.
    Shelf,
    /// A tag in the list of tags: files let go there get it.
    Tag,
    /// A saved workspace's icon: a picture, an icon, a program or a shortcut let go there becomes
    /// it.
    Workspace,
    /// A pane's split button.
    Split,
    /// Where folders are added to the favorites and nothing else: a gap between favorites, the
    /// Favorites heading, the "Add to favorites" slot.
    FavoritesGap,
    /// A Back button.
    Back,
    /// The path bar's "..." (its collapsed levels).
    MoreLevels,
    /// A tab showing a page (Home, Settings, the Recycle Bin).
    TabPage { active: bool },
    /// The sidebar, where nothing under the pointer takes a drop.
    SidebarSpace,
    /// Outside the window: the drag goes on in Windows.
    Outside,
    /// Nothing that takes a drop, outside the sidebar.
    Nothing,
}

/// Which kind of place shows the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// A folder row in the list (or a file row inside an expanded folder, for that folder).
    ListRow,
    /// A folder tile in the list.
    Tile,
    /// The list's background or the preview pane: the folder the list shows.
    ListBackground,
    /// A row of the columns view (parent column, drive roots) or its background.
    Column,
    /// A path bar segment; `current` for the last one, the folder shown.
    Crumb { current: bool },
    /// A row of the path bar's levels menu.
    Levels,
    /// A sidebar tree row (This PC, drives, network places); `children` when it has subfolders.
    Tree { children: bool },
    /// A favorite: a tile or a pinned row.
    Favorite,
    /// A zip among the favorites, on its row or on the rail: drops go into it as on its icon in a
    /// list. It doesn't open under a drag, since a click may hand it to a program.
    FavoriteZip,
    /// A folder, favorite or drive icon on the collapsed rail.
    Rail,
    /// A tab showing a folder.
    Tab { active: bool },
    /// A favorite's card on the Home page.
    HomeCard,
}

/// Which part of the place the pointer is in. Only favorites and the Recycle Bin row have edges;
/// elsewhere it is always [`Zone::Middle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Zone {
    Middle,
    /// The thin band at an item's start (top of a row, left of a tile).
    EdgeBefore,
    /// The thin band at an item's end.
    EdgeAfter,
}

/// What kind of place a folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DestKind {
    /// On a drive of this machine.
    Local,
    /// On a network share.
    Unc,
    /// On an SFTP or WebDAV server.
    Remote,
    /// On a phone or other portable device.
    Phone,
    /// On a device where it said nothing can go: a read-only storage (an iPhone, a camera, a
    /// locked card), or its top, which holds only its storages (#737).
    FixedPhone,
    /// In a zip, the top of one included.
    Archive,
    /// In an archive that can't be changed: nothing goes into it, whatever is dragged.
    FixedArchive,
}

impl DestKind {
    /// Windows' shell has the folder: shortcuts can be made in it, and it has a drop target of
    /// its own for shell drops.
    const fn in_shell(self) -> bool {
        matches!(self, Self::Local | Self::Unc)
    }
}

/// The folder a drop would go into.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dest<'a> {
    pub(crate) kind: DestKind,
    /// Its volume, as [`Payload::volume`].
    pub(crate) volume: Option<&'a str>,
    /// False when the dragged items are in this folder already, or it is one of them or inside
    /// one: such a drop does nothing.
    pub(crate) useful: bool,
    /// The dragged items are all in this folder already: a move does nothing, but the menu (Alt,
    /// the right button) can still copy them or make shortcuts here.
    pub(crate) here: bool,
}

/// The keys held: for a drag from another program, those the drag reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Keys {
    pub(crate) ctrl: bool,
    pub(crate) shift: bool,
    pub(crate) alt: bool,
}

impl From<gpui::Modifiers> for Keys {
    fn from(modifiers: gpui::Modifiers) -> Self {
        Self {
            ctrl: modifiers.control,
            shift: modifiers.shift,
            alt: modifiers.alt,
        }
    }
}

/// What drags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    Left,
    Right,
    /// A finger, after a press and hold. Can't be handed to Windows: its drag loop reads the
    /// mouse button, which a finger doesn't hold.
    Touch,
}

/// What a drag with no key does ([`Keys`] and [`Button`] change it). The setting `drag_default`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DragDefault {
    /// File Explorer's rule: a move on the same volume, a copy across.
    #[default]
    Explorer,
    /// Always a copy, as in Total Commander and Double Commander.
    Copy,
}

/// Everything [`decide`] looks at.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DropInput<'a> {
    pub(crate) source: Source,
    pub(crate) payload: Payload<'a>,
    pub(crate) allowed: Allowed,
    pub(crate) target: Target,
    pub(crate) zone: Zone,
    /// The folder of a [`Target::Folder`], the program of a [`Target::Program`].
    pub(crate) dest: Option<Dest<'a>>,
    pub(crate) keys: Keys,
    pub(crate) button: Button,
    pub(crate) drag_default: DragDefault,
}

/// What a drop into a folder does to the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transfer {
    Move,
    Copy,
    /// Shortcuts to them are made.
    Link,
}

impl Transfer {
    const fn effect(self) -> DropEffect {
        match self {
            Self::Move => DropEffect::Move,
            Self::Copy => DropEffect::Copy,
            Self::Link => DropEffect::Link,
        }
    }

    const fn label(self) -> Label {
        match self {
            Self::Move => Label::Move,
            Self::Copy => Label::Copy,
            Self::Link => Label::Shortcut,
        }
    }
}

/// One item of a drop menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Transfer(Transfer),
    Recycle,
    DeletePermanently,
}

/// What a drop menu offers (it adds Cancel itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Offers {
    /// On a folder: these of move, copy and shortcuts.
    Transfers(Allowed),
    /// On the Recycle Bin: recycle and delete permanently.
    Deletes,
}

impl Offers {
    /// Whether the menu has `choice`.
    pub(crate) const fn has(self, choice: Choice) -> bool {
        match (self, choice) {
            (Self::Transfers(allowed), Choice::Transfer(transfer)) => allowed.has(transfer),
            (Self::Deletes, Choice::Recycle | Choice::DeletePermanently) => true,
            (Self::Transfers(_), Choice::Recycle | Choice::DeletePermanently)
            | (Self::Deletes, Choice::Transfer(_)) => false,
        }
    }
}

/// What letting go does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// Nothing happens.
    Nothing,
    /// Into the folder.
    Transfer(Transfer),
    /// A menu asks, offering `offers`, with `default` first.
    Ask {
        default: Choice,
        offers: Offers,
    },
    /// Handed to the folder's drop target in the shell, with the keys asking for this.
    Shell(Transfer),
    Recycle,
    /// After a confirm.
    DeletePermanently,
    AddToShelf,
    /// The items get the tag; they stay where they are.
    AddTag,
    /// The item's picture becomes the workspace's icon; it stays where it is.
    SetIcon,
    /// The dragged folders open side by side, or the one beside the folder shown.
    OpenBeside,
    /// The program dropped on starts with the files.
    OpenWith,
    /// The drop waits until it is known where the shortcut leads, and is then decided again.
    WaitForShortcut,
    /// The dragged folders join the favorites where the [`Highlight::Insert`] mark is.
    AddFavorite,
    /// The dragged favorite moves within the favorites.
    MoveFavorite,
    /// The dragged favorite goes back where it was.
    KeepFavorite,
    /// The dragged favorite leaves the favorites (with Undo).
    RemoveFavorite,
    /// The drag goes on in Windows, offering `offers` to the program it ends in.
    HandOut {
        offers: Allowed,
    },
}

/// How the place under the pointer is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Highlight {
    Off,
    /// A drop into it: wash and border.
    Into,
    /// It adds to a collection (the shelf): wash.
    AddTo,
    /// The insertion mark.
    Insert(Insert),
}

/// Where the insertion mark goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Insert {
    /// At the item's start.
    Before,
    /// At the item's end.
    After,
    /// Where the place puts it (a gap, the heading, the slot).
    Here,
}

/// The drag card's line: a locale key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Label {
    Move,
    Copy,
    Shortcut,
    Choose,
    AddToShelf,
    AddTag,
    SetIcon,
    AddFavorite,
    Recycle,
    DeletePermanently,
    OpenBeside,
    /// "Open with" the program.
    OpenWith,
    /// Over an archive nothing can be put into.
    FixedArchive,
    /// Over a device's folder nothing can be put into.
    FixedPhone,
    /// Over a shortcut it isn't known yet where leads.
    ReadingShortcut,
    /// Over a shortcut to a folder that is gone.
    BrokenShortcut,
    NoTarget,
}

impl Label {
    /// The key in `locales/`.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Move => "dnd.menu_move",
            Self::Copy => "dnd.menu_copy",
            Self::Shortcut => "dnd.menu_shortcut",
            Self::Choose => "dnd.will_ask",
            Self::AddToShelf => "menu.add_to_shelf",
            Self::AddTag => "tag.add",
            Self::SetIcon => "dnd.set_icon",
            Self::AddFavorite => "sidebar.add_favorite",
            Self::Recycle => "op.recycle",
            Self::DeletePermanently => "recycle.purge",
            Self::OpenBeside => "dnd.open_beside",
            Self::OpenWith => "dnd.open_with",
            Self::FixedArchive => "dnd.archive_fixed",
            Self::FixedPhone => "dnd.phone_fixed",
            Self::ReadingShortcut => "dnd.reading_shortcut",
            Self::BrokenShortcut => "error.shortcut_folder_gone",
            Self::NoTarget => "dnd.no_target",
        }
    }

    /// Whether the text names the folder or the program (`%{dest}`).
    pub(crate) const fn takes_dest(self) -> bool {
        matches!(self, Self::Move | Self::Copy | Self::OpenWith)
    }
}

/// What a spring-loaded place does when the countdown ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpringAction {
    /// Opens the folder in the tab.
    Open,
    /// Expands the tree row.
    Expand,
    /// Brings the tab forward.
    Activate,
    Back,
    /// Lists the path bar's collapsed levels as places to drop on.
    Levels,
}

/// A countdown while the drag rests over the place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spring {
    pub(crate) action: SpringAction,
    pub(crate) delay: Duration,
}

/// The answer for one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DropDecision {
    pub(crate) op: Op,
    /// The place takes the drag (`can_drop`). False where letting go does nothing, and where a
    /// favorite would leave the favorites.
    pub(crate) accepts: bool,
    /// What the cursor shows for a drag from another program; `None` shows no drop.
    pub(crate) ole_effect: Option<DropEffect>,
    pub(crate) highlight: Highlight,
    /// The drag card's line; `None` where the drag has no card or Windows draws it.
    pub(crate) label: Option<Label>,
    /// The keys change the drop here: the card shows the keys hint ([`Self::keys_hint`]).
    pub(crate) keys_matter: bool,
    pub(crate) spring: Option<Spring>,
}

impl DropDecision {
    /// The keys hint's locale key, where the keys matter: the Recycle Bin's keys (Shift deletes
    /// permanently, Alt chooses) or a folder's (Ctrl, Shift, Alt).
    pub(crate) const fn keys_hint(&self) -> Option<&'static str> {
        if !self.keys_matter {
            return None;
        }
        Some(match self.op {
            Op::Recycle
            | Op::DeletePermanently
            | Op::Ask {
                offers: Offers::Deletes,
                ..
            } => "dnd.keys_delete",
            Op::Nothing
            | Op::Transfer(_)
            | Op::Ask {
                offers: Offers::Transfers(_),
                ..
            }
            | Op::Shell(_)
            | Op::AddToShelf
            | Op::AddTag
            | Op::SetIcon
            | Op::OpenBeside
            | Op::OpenWith
            | Op::WaitForShortcut
            | Op::AddFavorite
            | Op::MoveFavorite
            | Op::KeepFavorite
            | Op::RemoveFavorite
            | Op::HandOut { .. } => "dnd.keys",
        })
    }
}

/// What letting go of the drag described by `input` would do, and how to show it.
pub(crate) fn decide(input: &DropInput<'_>) -> DropDecision {
    match input.source {
        Source::Favorite => favorite(input.target),
        Source::Tab { folder } => tab(input, folder),
        Source::Files
        | Source::Shelf
        | Source::External
        | Source::Virtual
        | Source::Shell
        | Source::Recycled => files(input),
    }
}

/// Items of the Recycle Bin let go on a folder: moved out of the bin, restoring them there. The
/// keys and the button don't matter (there is no copy or shortcut to choose, and no menu); a
/// server or a phone can't take them.
fn restore_into(input: &DropInput<'_>, role: Role) -> DropDecision {
    let spring = folder_spring(role);
    let takes = input
        .dest
        .is_some_and(|d| d.useful && d.kind.in_shell() && input.allowed.moves);
    if !takes {
        return refused(Some(Label::NoTarget), spring);
    }
    DropDecision {
        op: Op::Transfer(Transfer::Move),
        accepts: true,
        ole_effect: Some(DropEffect::Move),
        highlight: if role == Role::ListBackground {
            Highlight::Off
        } else {
            Highlight::Into
        },
        label: Some(Label::Move),
        keys_matter: false,
        spring,
    }
}

/// A drag that carries files (or stands for some).
fn files(input: &DropInput<'_>) -> DropDecision {
    match input.target {
        Target::Folder(role) if input.source == Source::Recycled => restore_into(input, role),
        Target::Folder(Role::Favorite | Role::FavoriteZip) | Target::RecycleBin
            if input.zone != Zone::Middle && can_pin(input) =>
        {
            add_favorite(insert_at(input.zone), input.allowed)
        }
        Target::FavoritesGap if can_pin(input) => add_favorite(Insert::Here, input.allowed),
        Target::Folder(role) => into_folder(input, role),
        Target::Program => open_with(input),
        Target::UnreadShortcut => wait_for_shortcut(input),
        Target::BrokenShortcut => refused(Some(Label::BrokenShortcut), None),
        Target::RecycleBin => recycle(input),
        Target::Shelf => shelf(input),
        Target::Tag => add_tag(input),
        Target::Workspace => set_icon(input),
        Target::Split => open_beside(input),
        Target::Back => refused(Some(Label::NoTarget), Some(spring(SpringAction::Back))),
        Target::MoreLevels => refused(Some(Label::NoTarget), Some(spring(SpringAction::Levels))),
        Target::TabPage { active } => {
            let countdown = if active {
                None
            } else {
                Some(spring(SpringAction::Activate))
            };
            refused(Some(Label::NoTarget), countdown)
        }
        Target::Outside => hand_out(input),
        Target::FavoritesGap | Target::SidebarSpace | Target::Nothing => {
            refused(Some(Label::NoTarget), None)
        }
    }
}

/// The dragged items can join the favorites: folders and programs on disk, all of them, known to
/// be.
fn can_pin(input: &DropInput<'_>) -> bool {
    matches!(
        input.source,
        Source::Files | Source::Shelf | Source::External
    ) && matches!(input.payload.folders, Folders::All | Folders::OrPrograms)
        && !input.payload.in_temp
}

const fn insert_at(zone: Zone) -> Insert {
    match zone {
        Zone::EdgeBefore => Insert::Before,
        Zone::EdgeAfter => Insert::After,
        Zone::Middle => Insert::Here,
    }
}

fn into_folder(input: &DropInput<'_>, role: Role) -> DropDecision {
    let spring = folder_spring(role);
    let fixed = |kind: DestKind| match kind {
        DestKind::FixedArchive => Some(Label::FixedArchive),
        DestKind::FixedPhone => Some(Label::FixedPhone),
        _ => None,
    };
    if let Some(dest) = input.dest
        && let Some(label) = fixed(dest.kind)
    {
        // Over the list it starts in, a drag only looks for a place to go.
        let label = if dest.here { Label::NoTarget } else { label };
        return refused(Some(label), spring);
    }
    let asks = input.keys.alt || input.button == Button::Right;
    // Ctrl alone in the folder the items are in already makes a copy beside them, as File Explorer
    // does ("a - Copy.txt"). Without a key, or with Shift, there is still nothing to do there.
    let duplicates = input.keys.ctrl && !input.keys.shift && !asks;
    let Some(dest) = input
        .dest
        .filter(|d| d.useful || ((asks || duplicates) && d.here))
    else {
        return refused(Some(Label::NoTarget), spring);
    };
    if input.source == Source::Shell && !dest.kind.in_shell() {
        return refused(Some(Label::NoTarget), spring);
    }
    let offers = offers_for(input, dest);
    let Some(plain) = offers.pick(plain_transfer(input, dest)) else {
        return refused(Some(Label::NoTarget), spring);
    };
    let highlight = if role == Role::ListBackground {
        Highlight::Off
    } else {
        Highlight::Into
    };
    let keys_matter = offers.count() > 1;
    if asks {
        // The cursor shows what the menu offers first.
        return DropDecision {
            op: Op::Ask {
                default: Choice::Transfer(plain),
                offers: Offers::Transfers(offers),
            },
            accepts: true,
            ole_effect: Some(plain.effect()),
            highlight,
            label: Some(Label::Choose),
            keys_matter,
            spring,
        };
    }
    let chosen = keyed(input.keys)
        .and_then(|wanted| offers.pick(wanted))
        .unwrap_or(plain);
    let op = if input.source == Source::Shell {
        Op::Shell(chosen)
    } else {
        Op::Transfer(chosen)
    };
    DropDecision {
        op,
        accepts: true,
        ole_effect: Some(chosen.effect()),
        highlight,
        label: Some(chosen.label()),
        keys_matter,
        spring,
    }
}

/// What can be done with the dragged items in `dest`.
fn offers_for(input: &DropInput<'_>, dest: Dest<'_>) -> Allowed {
    // Held files are Arke's own copies of what the program extracted: a move of them is a copy.
    let held = input.source == Source::External && input.payload.in_temp;
    let on_disk = !held && input.source != Source::Virtual;
    Allowed {
        // A program that gives such files away may let them only be moved (#2499).
        copy: input.allowed.copy || (held && input.allowed.moves),
        // Where they are already, a move would do nothing.
        moves: input.allowed.moves && on_disk && !dest.here,
        links: input.allowed.links && on_disk && dest.kind.in_shell(),
    }
}

/// What a drop with no key held does.
fn plain_transfer(input: &DropInput<'_>, dest: Dest<'_>) -> Transfer {
    let copies = match input.source {
        Source::Shelf | Source::Virtual | Source::Shell => true,
        Source::External => input.payload.in_temp,
        Source::Files | Source::Recycled | Source::Favorite | Source::Tab { .. } => false,
    };
    let same_volume = input.payload.volume.is_some() && input.payload.volume == dest.volume;
    if copies || input.drag_default == DragDefault::Copy || !same_volume {
        Transfer::Copy
    } else {
        Transfer::Move
    }
}

/// What the keys ask for, if anything (Alt asks with the menu instead).
const fn keyed(keys: Keys) -> Option<Transfer> {
    match (keys.ctrl, keys.shift) {
        (true, true) => Some(Transfer::Link),
        (true, false) => Some(Transfer::Copy),
        (false, true) => Some(Transfer::Move),
        (false, false) => None,
    }
}

fn folder_spring(role: Role) -> Option<Spring> {
    let action = match role {
        Role::ListRow
        | Role::Tile
        | Role::ListBackground
        | Role::Column
        | Role::Levels
        | Role::FavoriteZip
        | Role::Crumb { current: true }
        | Role::Tab { active: true } => return None,
        Role::Tree { children: true } => SpringAction::Expand,
        Role::Tree { children: false }
        | Role::Crumb { current: false }
        | Role::Favorite
        | Role::Rail
        | Role::HomeCard => SpringAction::Open,
        Role::Tab { active: false } => SpringAction::Activate,
    };
    Some(spring(action))
}

const fn spring(action: SpringAction) -> Spring {
    Spring {
        action,
        delay: SPRING_DELAY,
    }
}

/// Files let go on a program: it opens them, whatever the keys.
fn open_with(input: &DropInput<'_>) -> DropDecision {
    let on_disk = match input.source {
        Source::Files | Source::Shelf | Source::External => true,
        Source::Virtual
        | Source::Shell
        | Source::Recycled
        | Source::Favorite
        | Source::Tab { .. } => false,
    };
    let runs = input
        .dest
        .is_some_and(|program| program.useful && program.kind.in_shell());
    // Windows hears a copy; one the program doesn't allow shows as what it does allow.
    let Some(shown) = input
        .allowed
        .pick(Transfer::Copy)
        .filter(|_| on_disk && runs)
    else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::OpenWith,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::Into,
        label: Some(Label::OpenWith),
        keys_matter: false,
        spring: None,
    }
}

/// Files let go on a shortcut that isn't read yet: the drop waits for where it leads, unless it has
/// to be handed on before it returns.
fn wait_for_shortcut(input: &DropInput<'_>) -> DropDecision {
    let can_wait = match input.source {
        Source::Files | Source::Shelf | Source::Virtual | Source::Recycled => true,
        // Files no shortcut may be made to may be a program's placeholders (#699).
        Source::External => input.allowed.links,
        Source::Shell | Source::Favorite | Source::Tab { .. } => false,
    };
    // What the drop will do isn't known: the cursor shows a copy, which promises the least.
    let Some(shown) = input.allowed.pick(Transfer::Copy).filter(|_| can_wait) else {
        return refused(Some(Label::ReadingShortcut), None);
    };
    DropDecision {
        op: Op::WaitForShortcut,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::Into,
        label: Some(Label::ReadingShortcut),
        keys_matter: false,
        spring: None,
    }
}

fn recycle(input: &DropInput<'_>) -> DropDecision {
    let on_disk = match input.source {
        Source::Files | Source::Shelf => true,
        Source::External => !input.payload.in_temp,
        Source::Virtual
        | Source::Shell
        | Source::Recycled
        | Source::Favorite
        | Source::Tab { .. } => false,
    };
    if !on_disk || !input.allowed.moves {
        return refused(Some(Label::NoTarget), None);
    }
    let plain = if input.keys.shift {
        Choice::DeletePermanently
    } else {
        Choice::Recycle
    };
    let (op, label) = if input.keys.alt || input.button == Button::Right {
        (
            Op::Ask {
                default: plain,
                offers: Offers::Deletes,
            },
            Label::Choose,
        )
    } else if input.keys.shift {
        (Op::DeletePermanently, Label::DeletePermanently)
    } else {
        (Op::Recycle, Label::Recycle)
    };
    DropDecision {
        op,
        accepts: true,
        ole_effect: Some(DropEffect::Move),
        highlight: Highlight::Into,
        label: Some(label),
        // Shift deletes permanently, Alt asks.
        keys_matter: true,
        spring: None,
    }
}

fn shelf(input: &DropInput<'_>) -> DropDecision {
    if !matches!(input.source, Source::Files | Source::External) {
        return refused(Some(Label::NoTarget), None);
    }
    // The shelf holds references: what the cursor shows is a shortcut, or a copy if the program
    // doesn't allow one.
    let Some(shown) = input.allowed.pick(Transfer::Link) else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::AddToShelf,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::AddTo,
        label: Some(Label::AddToShelf),
        keys_matter: false,
        spring: None,
    }
}

/// Items let go on a tag: they get it, and go nowhere. Not what isn't a file yet, nor one a
/// program made only for the drag.
fn add_tag(input: &DropInput<'_>) -> DropDecision {
    let takes = matches!(
        input.source,
        Source::Files | Source::Shelf | Source::External
    ) && !input.payload.in_temp;
    let Some(shown) = input.allowed.pick(Transfer::Link).filter(|_| takes) else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::AddTag,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::AddTo,
        label: Some(Label::AddTag),
        keys_matter: false,
        spring: None,
    }
}

/// A file let go on a workspace's icon: its picture is the icon from now on, and the file goes
/// nowhere. One a program made only for the drag does too: it is held until it was read.
fn set_icon(input: &DropInput<'_>) -> DropDecision {
    let takes = matches!(
        input.source,
        Source::Files | Source::Shelf | Source::External
    ) && input.payload.gives_icon;
    let Some(shown) = input.allowed.pick(Transfer::Link).filter(|_| takes) else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::SetIcon,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::AddTo,
        label: Some(Label::SetIcon),
        keys_matter: false,
        spring: None,
    }
}

/// Folders let go on a pane's split button: as many as there are sides.
fn open_beside(input: &DropInput<'_>) -> DropDecision {
    let opens = can_pin(input)
        && input.payload.folders == Folders::All
        && matches!(input.payload.count, 1 | 2);
    // They are only opened, as a shortcut to them would be.
    let Some(shown) = input.allowed.pick(Transfer::Link).filter(|_| opens) else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::OpenBeside,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::Into,
        label: Some(Label::OpenBeside),
        keys_matter: false,
        spring: None,
    }
}

fn add_favorite(at: Insert, allowed: Allowed) -> DropDecision {
    // A favorite is a reference to the folder, as a shortcut is.
    let Some(shown) = allowed.pick(Transfer::Link) else {
        return refused(Some(Label::NoTarget), None);
    };
    DropDecision {
        op: Op::AddFavorite,
        accepts: true,
        ole_effect: Some(shown.effect()),
        highlight: Highlight::Insert(at),
        label: Some(Label::AddFavorite),
        keys_matter: false,
        spring: None,
    }
}

/// The drag leaves the window.
fn hand_out(input: &DropInput<'_>) -> DropDecision {
    if input.button == Button::Touch {
        return refused(None, None);
    }
    let offers = match input.source {
        Source::Files => Allowed::ALL,
        // Shelf items stay where they are unless Shift asks for a move.
        Source::Shelf => Allowed {
            copy: true,
            moves: input.keys.shift,
            links: true,
        },
        // Out of the bin there is a move only, as File Explorer's bin offers.
        Source::Recycled => Allowed {
            copy: false,
            moves: true,
            links: false,
        },
        Source::External
        | Source::Virtual
        | Source::Shell
        | Source::Favorite
        | Source::Tab { .. } => return refused(None, None),
    };
    DropDecision {
        op: Op::HandOut { offers },
        accepts: true,
        ole_effect: None,
        highlight: Highlight::Off,
        label: None,
        keys_matter: false,
        spring: None,
    }
}

fn favorite(target: Target) -> DropDecision {
    let op = match target {
        Target::Folder(Role::Favorite | Role::FavoriteZip)
        | Target::FavoritesGap
        | Target::RecycleBin => Op::MoveFavorite,
        Target::Outside | Target::Nothing | Target::Folder(Role::ListBackground) => {
            Op::RemoveFavorite
        }
        Target::Folder(_)
        | Target::Program
        | Target::UnreadShortcut
        | Target::BrokenShortcut
        | Target::Shelf
        | Target::Tag
        | Target::Workspace
        | Target::Split
        | Target::Back
        | Target::MoreLevels
        | Target::TabPage { .. }
        | Target::SidebarSpace => Op::KeepFavorite,
    };
    DropDecision {
        op,
        accepts: op != Op::RemoveFavorite,
        ole_effect: None,
        highlight: Highlight::Off,
        label: None,
        keys_matter: false,
        spring: None,
    }
}

fn tab(input: &DropInput<'_>, folder: bool) -> DropDecision {
    let favorites = matches!(
        input.target,
        Target::Folder(Role::Favorite | Role::FavoriteZip)
            | Target::FavoritesGap
            | Target::RecycleBin
    );
    if folder && favorites {
        add_favorite(insert_at(input.zone), input.allowed)
    } else {
        refused(None, None)
    }
}

/// Letting go here does nothing.
const fn refused(label: Option<Label>, spring: Option<Spring>) -> DropDecision {
    DropDecision {
        op: Op::Nothing,
        accepts: false,
        ole_effect: None,
        highlight: Highlight::Off,
        label,
        keys_matter: false,
        spring,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: Target = Target::Folder(Role::ListRow);
    const FAV: Target = Target::Folder(Role::Favorite);
    const TREE: Target = Target::Folder(Role::Tree { children: true });
    const PROGRAM: Target = Target::Program;

    const MOVE: Op = Op::Transfer(Transfer::Move);
    const COPY: Op = Op::Transfer(Transfer::Copy);
    const LINK: Op = Op::Transfer(Transfer::Link);

    const INTO: Highlight = Highlight::Into;
    const OFF: Highlight = Highlight::Off;

    const MOVE_TO: &str = "dnd.menu_move";
    const COPY_TO: &str = "dnd.menu_copy";
    const SHORTCUTS: &str = "dnd.menu_shortcut";
    const CHOOSE: &str = "dnd.will_ask";
    const NO_TARGET: &str = "dnd.no_target";
    const FIXED: &str = "dnd.archive_fixed";
    const PHONE_FIXED: &str = "dnd.phone_fixed";
    const ADD_FAVORITE: &str = "sidebar.add_favorite";
    const ADD_TO_SHELF: &str = "menu.add_to_shelf";
    const ADD_TAG: &str = "tag.add";
    const RECYCLE: &str = "op.recycle";
    const DELETE: &str = "recycle.purge";
    const OPEN_BESIDE: &str = "dnd.open_beside";
    const OPEN_WITH: &str = "dnd.open_with";
    const READING: &str = "dnd.reading_shortcut";
    const BROKEN: &str = "error.shortcut_folder_gone";

    /// What a server or a phone offers: no shortcuts.
    const NO_LINKS: Allowed = Allowed {
        copy: true,
        moves: true,
        links: false,
    };

    /// What the folder the items are in already offers: no move.
    const COPY_OR_LINK: Allowed = Allowed {
        copy: true,
        moves: false,
        links: true,
    };

    /// A plain left drag of `source` over `target`, of items that aren't all folders, all on C:,
    /// into a local folder on C: that can take them.
    fn drag(source: Source, target: Target) -> DropInput<'static> {
        DropInput {
            source,
            payload: Payload {
                count: 1,
                folders: Folders::NotAll,
                in_temp: false,
                gives_icon: true,
                volume: Some("c:"),
            },
            allowed: Allowed::ALL,
            target,
            zone: Zone::Middle,
            dest: matches!(target, Target::Folder(_) | Target::Program).then_some(Dest {
                kind: DestKind::Local,
                volume: Some("c:"),
                useful: true,
                here: false,
            }),
            keys: Keys::default(),
            button: Button::Left,
            drag_default: DragDefault::Explorer,
        }
    }

    impl DropInput<'static> {
        fn ctrl(mut self) -> Self {
            self.keys.ctrl = true;
            self
        }

        fn shift(mut self) -> Self {
            self.keys.shift = true;
            self
        }

        fn alt(mut self) -> Self {
            self.keys.alt = true;
            self
        }

        fn button(mut self, button: Button) -> Self {
            self.button = button;
            self
        }

        /// Into a folder of `kind` on `volume`.
        fn to(mut self, kind: DestKind, volume: &'static str) -> Self {
            if let Some(dest) = &mut self.dest {
                dest.kind = kind;
                dest.volume = Some(volume);
            }
            self
        }

        /// The dragged items are on `volume` (`None`: on several).
        fn on(mut self, volume: Option<&'static str>) -> Self {
            self.payload.volume = volume;
            self
        }

        /// Into the folder they are in already.
        fn useless(mut self) -> Self {
            if let Some(dest) = &mut self.dest {
                dest.useful = false;
                dest.here = true;
            }
            self
        }

        /// Into one of the dragged folders, or a folder inside one.
        fn into_itself(mut self) -> Self {
            if let Some(dest) = &mut self.dest {
                dest.useful = false;
                dest.here = false;
            }
            self
        }

        fn folders(mut self, folders: Folders) -> Self {
            self.payload.folders = folders;
            self
        }

        fn count(mut self, count: usize) -> Self {
            self.payload.count = count;
            self
        }

        fn in_temp(mut self) -> Self {
            self.payload.in_temp = true;
            self
        }

        fn allowing(mut self, allowed: Allowed) -> Self {
            self.allowed = allowed;
            self
        }

        fn copy_default(mut self) -> Self {
            self.drag_default = DragDefault::Copy;
            self
        }

        fn zone(mut self, zone: Zone) -> Self {
            self.zone = zone;
            self
        }
    }

    /// The parts of a [`DropDecision`] the table pins down.
    #[derive(Debug, PartialEq)]
    struct Expect {
        op: Op,
        accepts: bool,
        highlight: Highlight,
        label: Option<&'static str>,
        spring: Option<SpringAction>,
    }

    impl Expect {
        fn of(decision: DropDecision) -> Self {
            Self {
                op: decision.op,
                accepts: decision.accepts,
                highlight: decision.highlight,
                label: decision.label.map(Label::key),
                spring: decision.spring.map(|s| s.action),
            }
        }

        const fn springs(mut self, action: SpringAction) -> Self {
            self.spring = Some(action);
            self
        }
    }

    const fn takes(op: Op, highlight: Highlight, label: &'static str) -> Expect {
        Expect {
            op,
            accepts: true,
            highlight,
            label: Some(label),
            spring: None,
        }
    }

    const fn refuses(label: Option<&'static str>) -> Expect {
        Expect {
            op: Op::Nothing,
            accepts: false,
            highlight: OFF,
            label,
            spring: None,
        }
    }

    /// A drag with no card: a favorite, a tab, or files handed to Windows.
    const fn quiet(op: Op) -> Expect {
        Expect {
            op,
            accepts: !matches!(op, Op::Nothing | Op::RemoveFavorite),
            highlight: OFF,
            label: None,
            spring: None,
        }
    }

    const fn ask(default: Transfer, offers: Allowed) -> Op {
        Op::Ask {
            default: Choice::Transfer(default),
            offers: Offers::Transfers(offers),
        }
    }

    const fn ask_bin(default: Choice) -> Op {
        Op::Ask {
            default,
            offers: Offers::Deletes,
        }
    }

    const fn insert(at: Insert) -> Expect {
        takes(Op::AddFavorite, Highlight::Insert(at), ADD_FAVORITE)
    }

    /// One row per rule: what a drag does over a place, keys, button and volumes included.
    #[expect(clippy::too_many_lines, reason = "one row per rule of the policy")]
    fn table() -> Vec<(&'static str, DropInput<'static>, Expect)> {
        use Source::{External, Favorite, Files, Recycled, Shelf, Shell, Tab, Virtual};
        let folder = Target::Folder;
        let all = Allowed::ALL;
        vec![
            // Keys, on a folder.
            (
                "no key, same volume: move",
                drag(Files, ROW),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "no key, other volume: copy",
                drag(Files, ROW).to(DestKind::Local, "d:"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, items on several volumes: copy",
                drag(Files, ROW).on(None),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, to a share: copy",
                drag(Files, ROW).to(DestKind::Unc, r"\\nas\share"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, within one server: move",
                drag(Files, ROW)
                    .on(Some("sftp://u@h"))
                    .to(DestKind::Remote, "sftp://u@h"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "no key, to another server: copy",
                drag(Files, ROW)
                    .on(Some("sftp://u@h"))
                    .to(DestKind::Remote, "sftp://u@other"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, to a phone: copy",
                drag(Files, ROW).to(DestKind::Phone, "mtp://phone"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, within one phone: move",
                drag(Files, ROW)
                    .on(Some("mtp://phone"))
                    .to(DestKind::Phone, "mtp://phone"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a device that can't be written to takes nothing, and says so",
                drag(Files, ROW).to(DestKind::FixedPhone, "mtp://camera"),
                refuses(Some(PHONE_FIXED)),
            ),
            (
                "not with a menu, nor from another program",
                drag(External, ROW)
                    .alt()
                    .to(DestKind::FixedPhone, "mtp://camera"),
                refuses(Some(PHONE_FIXED)),
            ),
            (
                "nor items of the Recycle Bin",
                drag(Recycled, ROW).to(DestKind::FixedPhone, "mtp://camera"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "where a drag out of the device begins, it says what to do",
                drag(Files, folder(Role::ListBackground))
                    .on(Some("mtp://camera"))
                    .to(DestKind::FixedPhone, "mtp://camera")
                    .useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "no key, into a zip: copy",
                drag(Files, ROW).to(DestKind::Archive, "c:/pack.zip"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "no key, inside a zip: move",
                drag(Files, ROW)
                    .on(Some("c:/pack.zip"))
                    .to(DestKind::Archive, "c:/pack.zip"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "Ctrl+Shift into a zip copies: no shortcuts there",
                drag(Files, ROW)
                    .ctrl()
                    .shift()
                    .to(DestKind::Archive, "c:/pack.zip"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "virtual files go into a zip",
                drag(Virtual, ROW).to(DestKind::Archive, "c:/pack.zip"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "an archive that can't be changed takes nothing, and says so",
                drag(Files, ROW).to(DestKind::FixedArchive, "c:/pack.7z"),
                refuses(Some(FIXED)),
            ),
            (
                "not with a menu either",
                drag(External, ROW)
                    .alt()
                    .to(DestKind::FixedArchive, "c:/pack.7z"),
                refuses(Some(FIXED)),
            ),
            (
                "where a drag out of it begins, it says what to do",
                drag(Files, folder(Role::ListBackground))
                    .to(DestKind::FixedArchive, "c:/pack.7z")
                    .useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "Ctrl copies",
                drag(Files, ROW).ctrl(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "Shift moves",
                drag(Files, ROW).shift().to(DestKind::Local, "d:"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "Ctrl+Shift makes shortcuts",
                drag(Files, ROW).ctrl().shift(),
                takes(LINK, INTO, SHORTCUTS),
            ),
            (
                "Ctrl+Shift makes shortcuts on a share",
                drag(Files, ROW)
                    .ctrl()
                    .shift()
                    .to(DestKind::Unc, r"\\nas\share"),
                takes(LINK, INTO, SHORTCUTS),
            ),
            (
                "Ctrl+Shift copies to a server",
                drag(Files, ROW)
                    .ctrl()
                    .shift()
                    .to(DestKind::Remote, "sftp://u@h"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "Ctrl+Shift copies to a phone",
                drag(Files, ROW)
                    .ctrl()
                    .shift()
                    .to(DestKind::Phone, "mtp://phone"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "Alt asks, the move first on the same volume",
                drag(Files, ROW).alt(),
                takes(ask(Transfer::Move, all), INTO, CHOOSE),
            ),
            (
                "Alt asks, the copy first across volumes",
                drag(Files, ROW).alt().to(DestKind::Local, "d:"),
                takes(ask(Transfer::Copy, all), INTO, CHOOSE),
            ),
            (
                "Alt beats Ctrl+Shift",
                drag(Files, ROW).alt().ctrl().shift(),
                takes(ask(Transfer::Move, all), INTO, CHOOSE),
            ),
            (
                "the right button asks",
                drag(Files, ROW).button(Button::Right),
                takes(ask(Transfer::Move, all), INTO, CHOOSE),
            ),
            (
                "the menu offers no shortcuts on a server",
                drag(Files, ROW)
                    .button(Button::Right)
                    .to(DestKind::Remote, "sftp://u@h"),
                takes(ask(Transfer::Copy, NO_LINKS), INTO, CHOOSE),
            ),
            (
                "a touch drag is a left drag",
                drag(Files, ROW).button(Button::Touch),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a touch drag with Ctrl copies",
                drag(Files, ROW).button(Button::Touch).ctrl(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "into the folder they are in: nothing",
                drag(Files, ROW).useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the right button in the folder they are in asks: a copy or shortcuts (#667)",
                drag(Files, folder(Role::ListBackground))
                    .button(Button::Right)
                    .useless(),
                takes(ask(Transfer::Copy, COPY_OR_LINK), OFF, CHOOSE),
            ),
            (
                "Ctrl in the folder they are in makes a copy beside them, as File Explorer does",
                drag(Files, folder(Role::ListBackground)).ctrl().useless(),
                takes(COPY, OFF, COPY_TO),
            ),
            (
                "Ctrl+Shift there still does nothing",
                drag(Files, folder(Role::ListBackground))
                    .ctrl()
                    .shift()
                    .useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "Shift there does nothing either",
                drag(Files, folder(Role::ListBackground)).shift().useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "Ctrl into one of the dragged folders: nothing",
                drag(Files, ROW).ctrl().into_itself(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "Alt in the folder they are in asks the same",
                drag(Files, ROW).alt().useless(),
                takes(ask(Transfer::Copy, COPY_OR_LINK), INTO, CHOOSE),
            ),
            (
                "so does a right drag from another program",
                drag(External, ROW).button(Button::Right).useless(),
                takes(ask(Transfer::Copy, COPY_OR_LINK), INTO, CHOOSE),
            ),
            (
                "the right button into one of the dragged folders: nothing",
                drag(Files, ROW).button(Button::Right).into_itself(),
                refuses(Some(NO_TARGET)),
            ),
            // The drag default.
            (
                "copy default: no key copies on the same volume",
                drag(Files, ROW).copy_default(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "copy default: Shift still moves",
                drag(Files, ROW).copy_default().shift(),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "copy default: the menu offers the copy first",
                drag(Files, ROW).copy_default().alt(),
                takes(ask(Transfer::Copy, all), INTO, CHOOSE),
            ),
            // Shelf items into a folder.
            (
                "shelf items copy on the same volume",
                drag(Shelf, ROW),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "shelf items move with Shift",
                drag(Shelf, ROW).shift(),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "shelf items: Ctrl+Shift makes shortcuts",
                drag(Shelf, ROW).ctrl().shift(),
                takes(LINK, INTO, SHORTCUTS),
            ),
            (
                "shelf items: the menu offers the copy first",
                drag(Shelf, ROW).alt(),
                takes(ask(Transfer::Copy, all), INTO, CHOOSE),
            ),
            // Files from another program.
            (
                "another program's files: no key moves on the same volume",
                drag(External, ROW),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "another program's files: Ctrl copies",
                drag(External, ROW).ctrl(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "another program's files: the right button asks",
                drag(External, ROW).button(Button::Right),
                takes(ask(Transfer::Move, all), INTO, CHOOSE),
            ),
            (
                "a copy-only program: Shift copies",
                drag(External, ROW).allowing(Allowed::COPY).shift(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "a copy-only program: the menu offers the copy only",
                drag(External, ROW).allowing(Allowed::COPY).alt(),
                takes(ask(Transfer::Copy, Allowed::COPY), INTO, CHOOSE),
            ),
            (
                "files held in the temp folder copy",
                drag(External, ROW).in_temp(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "files held in the temp folder copy from a program that only lets them be moved",
                drag(External, ROW).in_temp().allowing(Allowed {
                    copy: false,
                    moves: true,
                    links: true,
                }),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "files held in the temp folder stay when their program only allows shortcuts",
                drag(External, ROW).in_temp().allowing(Allowed {
                    copy: false,
                    moves: false,
                    links: true,
                }),
                refuses(Some(NO_TARGET)),
            ),
            (
                "files held in the temp folder copy with Shift",
                drag(External, ROW).in_temp().shift(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "files held in the temp folder copy with Ctrl+Shift",
                drag(External, ROW).in_temp().ctrl().shift(),
                takes(COPY, INTO, COPY_TO),
            ),
            // Virtual files.
            (
                "virtual files copy",
                drag(Virtual, ROW),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "virtual files copy with Shift",
                drag(Virtual, ROW).shift(),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "virtual files: Alt asks, offering the copy",
                drag(Virtual, ROW).alt(),
                takes(ask(Transfer::Copy, Allowed::COPY), INTO, CHOOSE),
            ),
            // Shell drops.
            (
                "a shell drop with no key: a copy, by the shell",
                drag(Shell, ROW),
                takes(Op::Shell(Transfer::Copy), INTO, COPY_TO),
            ),
            (
                "a shell drop with Shift: the shell is asked to move",
                drag(Shell, ROW).shift(),
                takes(Op::Shell(Transfer::Move), INTO, MOVE_TO),
            ),
            (
                "a shell drop with Ctrl+Shift: the shell is asked for shortcuts",
                drag(Shell, ROW).ctrl().shift(),
                takes(Op::Shell(Transfer::Link), INTO, SHORTCUTS),
            ),
            (
                "a shell drop with Alt: Arke's menu",
                drag(Shell, ROW).alt(),
                takes(ask(Transfer::Copy, all), INTO, CHOOSE),
            ),
            (
                "a shell drop on a server: nothing",
                drag(Shell, ROW).to(DestKind::Remote, "sftp://u@h"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a shell drop on a phone: nothing",
                drag(Shell, ROW).to(DestKind::Phone, "mtp://phone"),
                refuses(Some(NO_TARGET)),
            ),
            // Every place that shows a folder, and its spring.
            (
                "a tile",
                drag(Files, folder(Role::Tile)),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "the list's background isn't highlighted",
                drag(Files, folder(Role::ListBackground)),
                takes(MOVE, OFF, MOVE_TO),
            ),
            (
                "a column row",
                drag(Files, folder(Role::Column)),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a levels menu row",
                drag(Files, folder(Role::Levels)),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a path bar segment opens",
                drag(Files, folder(Role::Crumb { current: false })),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "the last path bar segment is open already",
                drag(External, folder(Role::Crumb { current: true })),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a tree row with subfolders expands",
                drag(Files, TREE),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Expand),
            ),
            (
                "a tree row expands for another program's drag too",
                drag(External, TREE).ctrl(),
                takes(COPY, INTO, COPY_TO).springs(SpringAction::Expand),
            ),
            (
                "a tree row without subfolders opens",
                drag(Files, folder(Role::Tree { children: false })),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "a favorite's middle drops into it and opens",
                drag(Files, FAV),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "a zip among the favorites takes drops and stays closed",
                drag(Files, folder(Role::FavoriteZip)).to(DestKind::Archive, "c:/pack.zip"),
                takes(COPY, INTO, COPY_TO),
            ),
            (
                "at its edge a folder joins the favorites, as at a folder's",
                drag(Files, folder(Role::FavoriteZip))
                    .folders(Folders::All)
                    .zone(Zone::EdgeAfter),
                insert(Insert::After),
            ),
            (
                "a rail icon opens",
                drag(Files, folder(Role::Rail)),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "a Home card opens",
                drag(Virtual, folder(Role::HomeCard)),
                takes(COPY, INTO, COPY_TO).springs(SpringAction::Open),
            ),
            (
                "a background tab comes forward",
                drag(Files, folder(Role::Tab { active: false })),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Activate),
            ),
            (
                "the active tab doesn't spring",
                drag(Files, folder(Role::Tab { active: true })),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "a folder that takes nothing still springs",
                drag(Files, TREE).useless(),
                refuses(Some(NO_TARGET)).springs(SpringAction::Expand),
            ),
            // The Recycle Bin.
            (
                "the Recycle Bin recycles",
                drag(Files, Target::RecycleBin),
                takes(Op::Recycle, INTO, RECYCLE),
            ),
            (
                "the Recycle Bin with Shift deletes permanently",
                drag(Files, Target::RecycleBin).shift(),
                takes(Op::DeletePermanently, INTO, DELETE),
            ),
            (
                "the Recycle Bin asks with Alt, the recycle first",
                drag(Files, Target::RecycleBin).alt(),
                takes(ask_bin(Choice::Recycle), INTO, CHOOSE),
            ),
            (
                "the Recycle Bin asks with the right button",
                drag(Files, Target::RecycleBin).button(Button::Right),
                takes(ask_bin(Choice::Recycle), INTO, CHOOSE),
            ),
            (
                "the Recycle Bin asks with Alt and Shift, the permanent delete first",
                drag(Files, Target::RecycleBin).alt().shift(),
                takes(ask_bin(Choice::DeletePermanently), INTO, CHOOSE),
            ),
            (
                "the Recycle Bin asks another program's right-drag too",
                drag(External, Target::RecycleBin).button(Button::Right),
                takes(ask_bin(Choice::Recycle), INTO, CHOOSE),
            ),
            (
                "a touch drag on the Recycle Bin recycles",
                drag(Files, Target::RecycleBin).button(Button::Touch),
                takes(Op::Recycle, INTO, RECYCLE),
            ),
            (
                "the Recycle Bin recycles shelf items",
                drag(Shelf, Target::RecycleBin),
                takes(Op::Recycle, INTO, RECYCLE),
            ),
            (
                "the Recycle Bin recycles another program's files",
                drag(External, Target::RecycleBin),
                takes(Op::Recycle, INTO, RECYCLE),
            ),
            (
                "the Recycle Bin: a copy-only program's files stay",
                drag(External, Target::RecycleBin).allowing(Allowed::COPY),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the Recycle Bin: files held in the temp folder stay",
                drag(External, Target::RecycleBin).in_temp(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the Recycle Bin: virtual files aren't anywhere",
                drag(Virtual, Target::RecycleBin),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the Recycle Bin: a shell drop isn't anywhere",
                drag(Shell, Target::RecycleBin),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the Recycle Bin row's edge adds folders above it",
                drag(Files, Target::RecycleBin)
                    .folders(Folders::All)
                    .zone(Zone::EdgeBefore),
                insert(Insert::Before),
            ),
            (
                "the Recycle Bin row's edge recycles files",
                drag(Files, Target::RecycleBin).zone(Zone::EdgeBefore),
                takes(Op::Recycle, INTO, RECYCLE),
            ),
            // The shelf.
            (
                "the shelf adds",
                drag(Files, Target::Shelf),
                takes(Op::AddToShelf, Highlight::AddTo, ADD_TO_SHELF),
            ),
            (
                "the shelf ignores Shift",
                drag(Files, Target::Shelf).shift(),
                takes(Op::AddToShelf, Highlight::AddTo, ADD_TO_SHELF),
            ),
            (
                "the shelf ignores Alt",
                drag(Files, Target::Shelf).alt(),
                takes(Op::AddToShelf, Highlight::AddTo, ADD_TO_SHELF),
            ),
            (
                "the shelf adds another program's files",
                drag(External, Target::Shelf),
                takes(Op::AddToShelf, Highlight::AddTo, ADD_TO_SHELF),
            ),
            (
                "the shelf has its own items already",
                drag(Shelf, Target::Shelf),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the shelf can't point to virtual files",
                drag(Virtual, Target::Shelf),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the shelf can't point to a shell drop",
                drag(Shell, Target::Shelf),
                refuses(Some(NO_TARGET)),
            ),
            // A tag.
            (
                "a tag is put on files, whatever the keys",
                drag(Files, Target::Tag).shift(),
                takes(Op::AddTag, Highlight::AddTo, ADD_TAG),
            ),
            (
                "a tag is put on another program's files",
                drag(External, Target::Tag),
                takes(Op::AddTag, Highlight::AddTo, ADD_TAG),
            ),
            (
                "a tag is put on what the shelf holds",
                drag(Shelf, Target::Tag),
                takes(Op::AddTag, Highlight::AddTo, ADD_TAG),
            ),
            (
                "virtual files can't have a tag",
                drag(Virtual, Target::Tag),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items can't have a tag",
                drag(Recycled, Target::Tag),
                refuses(Some(NO_TARGET)),
            ),
            // A workspace's icon.
            (
                "a picture becomes a workspace's icon, whatever the keys",
                drag(Files, Target::Workspace).ctrl(),
                takes(Op::SetIcon, Highlight::AddTo, "dnd.set_icon"),
            ),
            (
                "so does another program's",
                drag(External, Target::Workspace),
                takes(Op::SetIcon, Highlight::AddTo, "dnd.set_icon"),
            ),
            (
                "bin items can't be an icon",
                drag(Recycled, Target::Workspace),
                refuses(Some(NO_TARGET)),
            ),
            // The split button.
            (
                "the split button opens a folder beside",
                drag(Files, Target::Split).folders(Folders::All),
                takes(Op::OpenBeside, INTO, OPEN_BESIDE),
            ),
            (
                "the split button opens two folders, whatever the keys",
                drag(External, Target::Split)
                    .folders(Folders::All)
                    .count(2)
                    .ctrl(),
                takes(Op::OpenBeside, INTO, OPEN_BESIDE),
            ),
            (
                "the split button has two sides",
                drag(Files, Target::Split).folders(Folders::All).count(3),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the split button takes no files",
                drag(Shelf, Target::Split),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the split button waits until folders are known to be",
                drag(External, Target::Split).folders(Folders::Unknown),
                refuses(Some(NO_TARGET)),
            ),
            // Adding to the favorites.
            (
                "folders at a favorite's top edge go in before it",
                drag(Files, FAV)
                    .folders(Folders::All)
                    .zone(Zone::EdgeBefore),
                insert(Insert::Before),
            ),
            (
                "folders at a favorite's bottom edge go in after it",
                drag(Files, FAV).folders(Folders::All).zone(Zone::EdgeAfter),
                insert(Insert::After),
            ),
            (
                "folders in a favorite's middle drop into it",
                drag(Files, FAV).folders(Folders::All),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "Alt doesn't matter when adding",
                drag(Files, FAV)
                    .folders(Folders::All)
                    .zone(Zone::EdgeBefore)
                    .alt(),
                insert(Insert::Before),
            ),
            (
                "files and folders at an edge drop into the favorite",
                drag(Files, FAV).zone(Zone::EdgeBefore),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "not yet known to be folders: into the favorite",
                drag(External, FAV)
                    .folders(Folders::Unknown)
                    .zone(Zone::EdgeAfter),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "another program's folders at an edge are added",
                drag(External, FAV)
                    .folders(Folders::All)
                    .zone(Zone::EdgeAfter),
                insert(Insert::After),
            ),
            (
                "folders in the temp folder are never added",
                drag(External, FAV)
                    .folders(Folders::All)
                    .in_temp()
                    .zone(Zone::EdgeAfter),
                takes(COPY, INTO, COPY_TO).springs(SpringAction::Open),
            ),
            (
                "virtual files at an edge are copied into the favorite",
                drag(Virtual, FAV).zone(Zone::EdgeBefore),
                takes(COPY, INTO, COPY_TO).springs(SpringAction::Open),
            ),
            (
                "a tree row has no edges",
                drag(Files, TREE)
                    .folders(Folders::All)
                    .zone(Zone::EdgeBefore),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Expand),
            ),
            (
                "folders on the favorites' gap are added",
                drag(Files, Target::FavoritesGap).folders(Folders::All),
                insert(Insert::Here),
            ),
            (
                "programs at a favorite's bottom edge go in after it",
                drag(Files, FAV)
                    .folders(Folders::OrPrograms)
                    .zone(Zone::EdgeAfter),
                insert(Insert::After),
            ),
            (
                "programs in a favorite's middle drop into it",
                drag(Files, FAV).folders(Folders::OrPrograms),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "another program's programs on the favorites' gap are added",
                drag(External, Target::FavoritesGap).folders(Folders::OrPrograms),
                insert(Insert::Here),
            ),
            (
                "files on the favorites' gap: nothing",
                drag(Files, Target::FavoritesGap),
                refuses(Some(NO_TARGET)),
            ),
            (
                "folders in the temp folder on the gap: nothing",
                drag(External, Target::FavoritesGap)
                    .folders(Folders::All)
                    .in_temp(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "virtual files on the gap: nothing",
                drag(Virtual, Target::FavoritesGap),
                refuses(Some(NO_TARGET)),
            ),
            // Programs.
            (
                "files dropped on a program open with it",
                drag(Files, PROGRAM),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a program ignores Ctrl+Shift",
                drag(Files, PROGRAM).ctrl().shift(),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a program ignores Alt",
                drag(Files, PROGRAM).alt(),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a program ignores the right button",
                drag(External, PROGRAM).button(Button::Right),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a program on another drive opens them too",
                drag(Files, PROGRAM).to(DestKind::Local, "d:"),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a program on a share opens them",
                drag(Files, PROGRAM).to(DestKind::Unc, r"\\nas\share"),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "shelf items open with a program",
                drag(Shelf, PROGRAM),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "another program's files open with a program",
                drag(External, PROGRAM),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "files held in the temp folder open with a program",
                drag(External, PROGRAM).in_temp(),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "a copy-only program's files open with a program",
                drag(External, PROGRAM).allowing(Allowed::COPY),
                takes(Op::OpenWith, INTO, OPEN_WITH),
            ),
            (
                "virtual files can't be handed to a program",
                drag(Virtual, PROGRAM),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a shell drop can't be handed to a program",
                drag(Shell, PROGRAM),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a program dragged onto itself: nothing",
                drag(Files, PROGRAM).useless(),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a program on a server isn't run",
                drag(Files, PROGRAM).to(DestKind::Remote, "sftp://u@h"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a program on a phone isn't run",
                drag(Files, PROGRAM).to(DestKind::Phone, "mtp://phone"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "a favorite over a program goes back",
                drag(Favorite, PROGRAM),
                quiet(Op::KeepFavorite),
            ),
            (
                "a tab over a program drops nothing",
                drag(Tab { folder: true }, PROGRAM),
                quiet(Op::Nothing),
            ),
            // Shortcuts. One to a folder is the folder: the rows of a folder are its rows.
            (
                "a drop on a shortcut that isn't read yet waits",
                drag(Files, Target::UnreadShortcut),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "whatever the keys and the button: they count once it is read",
                drag(Files, Target::UnreadShortcut)
                    .ctrl()
                    .alt()
                    .button(Button::Right),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "so do shelf items",
                drag(Shelf, Target::UnreadShortcut),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "so do another program's files",
                drag(External, Target::UnreadShortcut),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "so do virtual files, which a folder would take",
                drag(Virtual, Target::UnreadShortcut),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "so do bin items",
                drag(Recycled, Target::UnreadShortcut),
                takes(Op::WaitForShortcut, INTO, READING),
            ),
            (
                "what may be a program's placeholders can't wait",
                drag(External, Target::UnreadShortcut).allowing(Allowed::COPY),
                refuses(Some(READING)),
            ),
            (
                "nor can a shell drop",
                drag(Shell, Target::UnreadShortcut),
                refuses(Some(READING)),
            ),
            (
                "a shortcut to a folder that is gone takes nothing, and says so",
                drag(Files, Target::BrokenShortcut),
                refuses(Some(BROKEN)),
            ),
            (
                "not with a menu, nor from another program",
                drag(External, Target::BrokenShortcut).button(Button::Right),
                refuses(Some(BROKEN)),
            ),
            (
                "a favorite over a shortcut goes back",
                drag(Favorite, Target::UnreadShortcut),
                quiet(Op::KeepFavorite),
            ),
            // A dragged favorite.
            (
                "a favorite over a folder goes back",
                drag(Favorite, ROW),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over a tree row goes back",
                drag(Favorite, TREE),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over a tab goes back",
                drag(Favorite, folder(Role::Tab { active: false })),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over the sidebar's empty space goes back",
                drag(Favorite, Target::SidebarSpace),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over the shelf goes back",
                drag(Favorite, Target::Shelf),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over Back goes back, without springing",
                drag(Favorite, Target::Back),
                quiet(Op::KeepFavorite),
            ),
            (
                "a favorite over another moves there",
                drag(Favorite, FAV).zone(Zone::EdgeBefore),
                quiet(Op::MoveFavorite),
            ),
            (
                "a favorite over the gap moves there",
                drag(Favorite, Target::FavoritesGap),
                quiet(Op::MoveFavorite),
            ),
            (
                "a favorite over the Recycle Bin goes last",
                drag(Favorite, Target::RecycleBin),
                quiet(Op::MoveFavorite),
            ),
            (
                "a favorite where nothing takes it leaves",
                drag(Favorite, Target::Nothing),
                quiet(Op::RemoveFavorite),
            ),
            (
                "a favorite out of the window leaves",
                drag(Favorite, Target::Outside),
                quiet(Op::RemoveFavorite),
            ),
            (
                "a favorite on a list's blank space leaves",
                drag(Favorite, folder(Role::ListBackground)),
                quiet(Op::RemoveFavorite),
            ),
            // A dragged tab.
            (
                "a tab's folder joins the favorites anywhere over one",
                drag(Tab { folder: true }, FAV),
                insert(Insert::Here),
            ),
            (
                "a tab's folder at a favorite's edge",
                drag(Tab { folder: true }, FAV).zone(Zone::EdgeBefore),
                insert(Insert::Before),
            ),
            (
                "a tab's folder on the gap",
                drag(Tab { folder: true }, Target::FavoritesGap),
                insert(Insert::Here),
            ),
            (
                "a tab showing a page adds nothing",
                drag(Tab { folder: false }, FAV),
                quiet(Op::Nothing),
            ),
            (
                "a tab over a folder drops nothing",
                drag(Tab { folder: true }, ROW),
                quiet(Op::Nothing),
            ),
            // Places that only spring.
            (
                "Back goes back",
                drag(Files, Target::Back),
                refuses(Some(NO_TARGET)).springs(SpringAction::Back),
            ),
            (
                "Back goes back for another program's drag",
                drag(External, Target::Back),
                refuses(Some(NO_TARGET)).springs(SpringAction::Back),
            ),
            (
                "the path bar's ... lists its levels",
                drag(Files, Target::MoreLevels),
                refuses(Some(NO_TARGET)).springs(SpringAction::Levels),
            ),
            (
                "a background tab showing a page comes forward",
                drag(Shell, Target::TabPage { active: false }),
                refuses(Some(NO_TARGET)).springs(SpringAction::Activate),
            ),
            (
                "the active tab showing a page does nothing",
                drag(Files, Target::TabPage { active: true }),
                refuses(Some(NO_TARGET)),
            ),
            // Nothing takes it.
            (
                "nothing",
                drag(Files, Target::Nothing),
                refuses(Some(NO_TARGET)),
            ),
            (
                "nothing, for another program's drag",
                drag(External, Target::Nothing),
                refuses(Some(NO_TARGET)),
            ),
            (
                "the sidebar's empty space",
                drag(Files, Target::SidebarSpace),
                refuses(Some(NO_TARGET)),
            ),
            // Out of the window.
            (
                "files go on in Windows",
                drag(Files, Target::Outside),
                quiet(Op::HandOut { offers: all }),
            ),
            (
                "shelf items go on as a copy or shortcuts",
                drag(Shelf, Target::Outside),
                quiet(Op::HandOut {
                    offers: Allowed {
                        copy: true,
                        moves: false,
                        links: true,
                    },
                }),
            ),
            (
                "shelf items go on as a move too with Shift",
                drag(Shelf, Target::Outside).shift(),
                quiet(Op::HandOut { offers: all }),
            ),
            (
                "a touch drag stays in the window",
                drag(Files, Target::Outside).button(Button::Touch),
                refuses(None),
            ),
            (
                "another program's drag going back out",
                drag(External, Target::Outside),
                refuses(None),
            ),
            // Items dragged out of the Recycle Bin: moved out of it, whatever the keys.
            (
                "bin items into a folder: moved out of the bin, which restores them",
                drag(Recycled, ROW).on(None),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "bin items into a folder on another drive: still a move",
                drag(Recycled, ROW).to(DestKind::Local, "d:"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "bin items: Ctrl doesn't copy them",
                drag(Recycled, ROW).ctrl(),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "bin items: Alt and the right button ask nothing",
                drag(Recycled, ROW).alt().button(Button::Right),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "bin items into a share",
                drag(Recycled, ROW).to(DestKind::Unc, r"\\nas\share"),
                takes(MOVE, INTO, MOVE_TO),
            ),
            (
                "bin items can't go to a server",
                drag(Recycled, ROW).to(DestKind::Remote, "sftp://u@h"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items can't go to a phone",
                drag(Recycled, ROW).to(DestKind::Phone, "mtp://phone"),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items on a tree row that expands",
                drag(Recycled, TREE),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Expand),
            ),
            (
                "bin items on the list's background: moved, nothing highlighted",
                drag(Recycled, folder(Role::ListBackground)),
                takes(MOVE, OFF, MOVE_TO),
            ),
            (
                "bin items on the Recycle Bin",
                drag(Recycled, Target::RecycleBin),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items on the shelf",
                drag(Recycled, Target::Shelf),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items on a program",
                drag(Recycled, PROGRAM),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items on the favorites' gap add nothing",
                drag(Recycled, Target::FavoritesGap).folders(Folders::All),
                refuses(Some(NO_TARGET)),
            ),
            (
                "bin items at a favorite's edge add nothing, and drop in as on any folder",
                drag(Recycled, FAV)
                    .folders(Folders::All)
                    .zone(Zone::EdgeBefore),
                takes(MOVE, INTO, MOVE_TO).springs(SpringAction::Open),
            ),
            (
                "bin items go on in Windows as a move only",
                drag(Recycled, Target::Outside),
                quiet(Op::HandOut {
                    offers: Allowed {
                        copy: false,
                        moves: true,
                        links: false,
                    },
                }),
            ),
        ]
    }

    #[test]
    fn every_rule() {
        for (name, input, expected) in table() {
            assert_eq!(Expect::of(decide(&input)), expected, "{name}");
        }
    }

    #[test]
    fn what_nothing_takes_shows_no_drop() {
        for (name, input, _) in table() {
            let decision = decide(&input);
            if !decision.accepts {
                assert_eq!(decision.ole_effect, None, "{name}");
                assert_eq!(decision.highlight, OFF, "{name}");
                assert!(!decision.keys_matter, "{name}");
            }
        }
    }

    #[test]
    fn one_spring_delay() {
        for (name, input, _) in table() {
            if let Some(spring) = decide(&input).spring {
                assert_eq!(spring.delay, SPRING_DELAY, "{name}");
            }
        }
    }

    /// The menu's first item is what the same drop does with no key held; on the Recycle Bin,
    /// with Shift still held (without Alt and the right button). In the folder the items are in
    /// already, where that drop does nothing, a copy.
    #[test]
    fn the_menu_offers_the_plain_drop_first() {
        for (name, input, _) in table() {
            let Op::Ask { default, offers } = decide(&input).op else {
                continue;
            };
            assert!(offers.has(default), "{name}");
            if input.dest.is_some_and(|d| d.here) {
                assert_eq!(default, Choice::Transfer(Transfer::Copy), "{name}");
                continue;
            }
            let keys = match offers {
                Offers::Transfers(_) => Keys::default(),
                Offers::Deletes => Keys {
                    alt: false,
                    ..input.keys
                },
            };
            let plain = DropInput {
                keys,
                button: Button::Left,
                ..input
            };
            let op = decide(&plain).op;
            let same = match default {
                Choice::Transfer(t) => op == Op::Transfer(t) || op == Op::Shell(t),
                Choice::Recycle => op == Op::Recycle,
                Choice::DeletePermanently => op == Op::DeletePermanently,
            };
            assert!(same, "{name}: {op:?}");
        }
    }

    #[test]
    fn a_menu_offers_only_what_its_place_does() {
        let deletes = [Choice::Recycle, Choice::DeletePermanently];
        for choice in deletes {
            assert!(Offers::Deletes.has(choice));
            assert!(!Offers::Transfers(Allowed::ALL).has(choice));
        }
        assert!(!Offers::Deletes.has(Choice::Transfer(Transfer::Move)));
        assert!(Offers::Transfers(Allowed::COPY).has(Choice::Transfer(Transfer::Copy)));
        assert!(!Offers::Transfers(Allowed::COPY).has(Choice::Transfer(Transfer::Link)));
    }

    /// Every place that shows a folder takes every drag of files the same way, highlighted the
    /// same whatever the drag came from.
    #[test]
    fn every_folder_takes_the_same_drags() {
        let roles = [
            Role::ListRow,
            Role::Tile,
            Role::ListBackground,
            Role::Column,
            Role::Crumb { current: false },
            Role::Crumb { current: true },
            Role::Levels,
            Role::Tree { children: true },
            Role::Tree { children: false },
            Role::Favorite,
            Role::FavoriteZip,
            Role::Rail,
            Role::Tab { active: false },
            Role::Tab { active: true },
            Role::HomeCard,
        ];
        let sources = [
            Source::Files,
            Source::Shelf,
            Source::External,
            Source::Virtual,
            Source::Shell,
        ];
        for role in roles {
            let highlight = decide(&drag(Source::Files, Target::Folder(role))).highlight;
            for source in sources {
                let reference = decide(&drag(source, ROW));
                let decision = decide(&drag(source, Target::Folder(role)));
                assert!(decision.accepts, "{source:?} on {role:?}");
                assert_eq!(decision.op, reference.op, "{source:?} on {role:?}");
                assert_eq!(decision.label, reference.label, "{source:?} on {role:?}");
                assert_eq!(decision.highlight, highlight, "{source:?} on {role:?}");
            }
        }
    }

    #[test]
    fn the_cursor_says_what_the_drop_does() {
        let effect = |input: DropInput<'static>| decide(&input).ole_effect;
        assert_eq!(effect(drag(Source::External, ROW)), Some(DropEffect::Move));
        assert_eq!(
            effect(drag(Source::External, ROW).ctrl().shift()),
            Some(DropEffect::Link)
        );
        // With Alt, what the menu offers first.
        assert_eq!(
            effect(drag(Source::External, ROW).alt().to(DestKind::Local, "d:")),
            Some(DropEffect::Copy)
        );
        assert_eq!(
            effect(drag(Source::Shell, ROW).shift()),
            Some(DropEffect::Move)
        );
        assert_eq!(
            effect(drag(Source::External, Target::RecycleBin)),
            Some(DropEffect::Move)
        );
        // The shelf and the favorites hold references.
        assert_eq!(
            effect(drag(Source::External, Target::Shelf)),
            Some(DropEffect::Link)
        );
        assert_eq!(
            effect(drag(Source::External, Target::Shelf).allowing(Allowed::COPY)),
            Some(DropEffect::Copy)
        );
        assert_eq!(
            effect(drag(Source::External, Target::FavoritesGap).folders(Folders::All)),
            Some(DropEffect::Link)
        );
        assert_eq!(effect(drag(Source::External, Target::Nothing)), None);
    }

    /// #1474: the keys win over the drives, as in File Explorer: Shift moves and Ctrl copies on
    /// the same drive and across, and Ctrl+Shift makes shortcuts, for Arke's own files, the
    /// shelf's and another program's alike. The cursor shows the same.
    #[test]
    fn the_keys_win_over_the_drives() {
        for source in [Source::Files, Source::Shelf, Source::External] {
            for (volume, drive) in [("c:", "the same drive"), ("d:", "another drive")] {
                let plain = drag(source, ROW).to(DestKind::Local, volume);
                let answer = |input: DropInput<'static>| {
                    let decision = decide(&input);
                    (decision.op, decision.ole_effect)
                };
                assert_eq!(
                    answer(plain.shift()),
                    (MOVE, Some(DropEffect::Move)),
                    "{source:?}, Shift, {drive}"
                );
                assert_eq!(
                    answer(plain.ctrl()),
                    (COPY, Some(DropEffect::Copy)),
                    "{source:?}, Ctrl, {drive}"
                );
                assert_eq!(
                    answer(plain.ctrl().shift()),
                    (LINK, Some(DropEffect::Link)),
                    "{source:?}, Ctrl+Shift, {drive}"
                );
            }
        }
    }

    #[test]
    fn the_keys_hint_shows_where_keys_change_the_drop() {
        let matter = |input: DropInput<'static>| decide(&input).keys_matter;
        assert!(matter(drag(Source::Files, ROW)));
        assert!(matter(drag(Source::Shell, ROW)));
        assert!(matter(
            drag(Source::Files, ROW).to(DestKind::Remote, "sftp://u@h")
        ));
        assert!(!matter(drag(Source::Virtual, ROW)));
        assert!(!matter(drag(Source::External, ROW).allowing(Allowed::COPY)));
        assert!(!matter(drag(Source::External, ROW).in_temp()));
        assert!(!matter(drag(Source::Files, Target::Shelf)));
        assert!(!matter(drag(Source::Files, Target::UnreadShortcut)));
        assert!(matter(drag(Source::Files, Target::RecycleBin)));
        assert!(matter(drag(Source::Files, Target::RecycleBin).alt()));
        assert!(!matter(
            drag(Source::Files, FAV)
                .folders(Folders::All)
                .zone(Zone::EdgeAfter)
        ));
    }

    #[test]
    fn the_keys_hint_names_the_keys_of_the_place() {
        let hint = |input: DropInput<'static>| decide(&input).keys_hint();
        assert_eq!(hint(drag(Source::Files, ROW)), Some("dnd.keys"));
        assert_eq!(hint(drag(Source::Files, ROW).alt()), Some("dnd.keys"));
        assert_eq!(
            hint(drag(Source::Files, Target::RecycleBin)),
            Some("dnd.keys_delete")
        );
        assert_eq!(
            hint(drag(Source::Files, Target::RecycleBin).shift()),
            Some("dnd.keys_delete")
        );
        assert_eq!(
            hint(drag(Source::Files, Target::RecycleBin).alt()),
            Some("dnd.keys_delete")
        );
        assert_eq!(hint(drag(Source::Virtual, ROW)), None);
        assert_eq!(hint(drag(Source::Files, Target::Shelf)), None);
        assert_eq!(hint(drag(Source::Files, Target::Nothing)), None);
    }

    #[test]
    fn keys_come_from_the_modifiers() {
        let keys = Keys::from(gpui::Modifiers {
            control: true,
            alt: true,
            ..gpui::Modifiers::default()
        });
        assert_eq!(
            keys,
            Keys {
                ctrl: true,
                shift: false,
                alt: true,
            }
        );
    }

    #[test]
    fn every_label_is_translated() {
        let labels = [
            Label::Move,
            Label::Copy,
            Label::Shortcut,
            Label::Choose,
            Label::AddToShelf,
            Label::AddFavorite,
            Label::Recycle,
            Label::DeletePermanently,
            Label::OpenBeside,
            Label::OpenWith,
            Label::FixedArchive,
            Label::FixedPhone,
            Label::ReadingShortcut,
            Label::BrokenShortcut,
            Label::NoTarget,
        ];
        for locale in arke_lang::codes() {
            for label in labels {
                let key = label.key();
                let text = rust_i18n::t!(key, locale = locale, dest = "@@").into_owned();
                assert!(!text.is_empty() && !text.contains(key), "{locale}: {key}");
                assert_eq!(text.contains("@@"), label.takes_dest(), "{locale}: {key}");
            }
            for key in ["dnd.keys", "dnd.keys_delete"] {
                let text = rust_i18n::t!(key, locale = locale).into_owned();
                assert!(!text.is_empty() && !text.contains(key), "{locale}: {key}");
            }
        }
    }
}
