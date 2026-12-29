# Features

What Arke does, in more detail than the [README](../README.md). What changed when is in the
[changelog](../CHANGELOG.md), every shortcut in the [keyboard guide](keyboard.md).

*Experimental* features are covered by automated tests and local test servers but not yet widely
used. Feedback in [issues](https://github.com/Koimsurai/Arke/issues) is welcome.

## Browse

- Details, List, icons (any size up to 256 px; Ctrl+mouse wheel or a pinch zooms through Details, List, then the icon sizes), columns and Photos views; the
  size icons and pictures open at in folders without one of their own is a slider beside the
  default view in Settings › Browsing. In
  Details, folders can expand in place, and you can sort by several columns, reorder columns (by
  dragging the headers, or the column labels in Settings › Browsing, which show the same order and
  also move with Alt and the arrow keys) and show link targets, the dimensions of pictures and videos (a video filmed upright as you see it)
  or the length and bitrate of videos and audio files (a video's total bitrate, an audio file's
  encoding bitrate; read in the background for the rows on screen, once however many of these
  columns show, never from online-only cloud files or servers). Items can be
  grouped by the sort column or another one ("Group by" under Sort). By name or a date, folders go
  into the same groups as files, or form a group of their own if you like (the same choices in Settings › Browsing set the default for every
  folder that has none of its own); a click on a group's header collapses it, and its
  right-click menu collapses or expands them all.
- Shortcuts (`.lnk`, `.url`) are shown by their name alone, even with file extensions shown, as in
  File Explorer.
- File icons of Arke's own that tell about 40 kinds of file apart by shape; source code, PDF and
  scripts say what they are even in a list, and zip, rar and 7z differ in color. In the icons view
  they carry the icon of the app that opens the file in a corner. Types Arke has no icon for get
  Windows' icon, or their extension on a page when Windows has none. "File icons" in Settings ›
  Appearance draws files, folders and drives with Windows' own icons instead.
- The Photos view (Ctrl+Shift+9) lays pictures out in close columns at their own shapes, none
  cropped, with the month on top and the years along the scrollbar. A program's or a shortcut's
  icon takes all the room its name leaves in the tile, unless Windows has it only small.
- The List view (Ctrl+Shift+5), as in File Explorer: small icons and names running down a column
  and on into the next, so a folder of hundreds of files fits on a few screens side by side. It
  scrolls sideways, the mouse wheel too; Left and Right move between the columns. Each column is
  as wide as its own longest name needs, up to the width of the list; a longer name is cut off
  and shows whole when you point at it.
- The columns view has a column for every level of the path, from the drives down, with the folder
  you went into marked in each, then the current folder and the preview. The levels above stay in
  view as far as they fit beside a roomy current folder; scroll sideways (Shift+mouse wheel, a
  touchpad or the scrollbar) for the rest. A click goes to any folder in them, and they take drops and drag out like the list.
- Each folder remembers its view, sort, grouping, where its folders go and its Details columns
  (which ones, their order and widths). They are for that folder alone; a folder you never set
  shows the defaults in Settings. "Also apply to subfolders" at the bottom of the Sort panel passes
  all of them on to every folder inside, new ones too, except the ones you set themselves. Folders
  that are mostly pictures and videos open in Icons unless you picked another view there.
- The Sort panel has the columns to sort by, two in a row, an arrow up and one down for the
  direction, what to group by and where folders go, each one click away; "Other" under "Group by"
  lists the columns to group by instead of the sort's.
- The Recycle Bin says how many of its items it couldn't read, when there are any.
- The Recycle Bin shows Details or icons at any size, with thumbnails of what was deleted, and
  remembers which; its Sort button sorts either, as a folder's does. Its items are selected, shown
  and pointed at as a folder's: by keys, rectangles, check boxes or typing a name, at the row
  density chosen, with a tip that says where an item was. An open Recycle Bin follows deletes and
  restores made anywhere (Arke, File Explorer, other programs) on every drive, and Refresh lists it
  again.
- Dates follow Windows' regional format, and the Size column can show every size in KB, like
  File Explorer.
- Workspaces: the open tabs under a name, an icon and a color, both panes and the pinned tabs with
  them. "+" makes one on a small card, with a name to take or type over. Each
  is an icon in the sidebar's bottom row: a click goes to it, and what was open stays where it was
  left, for the way back. Tabs that are in no workspace are kept too, under an icon of their own,
  without a question. A workspace remembers its tabs as you work; turned off in its menu, it opens
  each time as it was saved (as the ones saved before 0.15 do) until "Update with current tabs". The
  menu also opens one in a new window, has Arke start with it, renames or deletes it, and picks its
  icon: the first letter of its name, a dot or one of Arke's, in one of the tag colors or your own,
  or any picture, icon file, program or shortcut, which can be let go right on it. What is picked
  stays with a click elsewhere, not with Cancel or Esc. A click on the one you are in lists them
  all.
- Tabs you can pin or name, in the sidebar, on top or in the title bar. A tab
  shows its folder's own icon, as the favorites do, and so do the folders of the sidebar's tree, the
  path bar's lists, the shelf and the name conflict dialog. Desktop, Downloads and the other user folders
  keep their names and icons in the list, path bar and tabs wherever they were moved to. A folder
  renamed through its desktop.ini (read-only or system folders only, as in File Explorer) has that
  name in the tab and path bar once it is open, not only in the list.
  Middle-click or Ctrl+click a folder in the sidebar, on Home or in the address bar to open it in a
  new tab (Ctrl+double-click in the file list); Ctrl+middle-click opens it and switches to it. A
  shortcut to a folder opens its target that way too. Folders opened from other programs or the
  API follow "One tab per folder" like any other, as do a folder picked on Home (over any tab)
  and a path typed in the Go to folder box; only that box's first row (nothing typed) asks for a
  second tab on the current folder.
  The menu of several selected folders opens each in a tab or a window of its own, up to 8.
  Settings › Tabs and windows can have a double click close a tab (never a pinned one).
  Ctrl+Shift+T reopens a closed tab with its Back and Forward history, each side of a split tab
  with its own, and a tab moved to another window keeps its history too. Both keep what the tab was
  searched for as well.
- Two folders side by side, with one shared preview, synchronized browsing and folder compare. Each
  pane has its own row with Up, its path and its view buttons, so each side keeps its own filter.
  Home opened in one side takes only that side.
  - With the tabs on top or in the title bar, each side has its own row of tabs. New tabs, Ctrl+Tab,
    Ctrl+1–9 and "Close other tabs" stay on the side in use. Drag a tab to the other row, or use its
    menu ("Move to the other side", "Open on the other side too"). Closing a side's last tab leaves
    one side; closing the split puts all the tabs in one row.
  - With the tabs in the sidebar, one tab holds both folders. Two tabs dragged together, or put
    together with "Show beside the current tab", come apart into the same two tabs when you close
    the split.
  - A window too narrow for two folders shows the one in use, and the other comes back when there is
    room again.
  - Drop one folder on the split button to open it beside the current one, two to open both.
  - The commands to split, swap the two panes and open this folder in the other pane have no keys
    until you give them some in Settings › Keyboard shortcuts.
  - Archives extract to the other pane, and files compress to it, from the menu.
  - A new window opens split when the one used last was.
- Drag a tab out to give it a window of its own, or drop files on a tab to copy or move them into
  its folder.
- Favorites at the top of the sidebar and on Home, as tiles and a list, or all as a list ("Show
  all as list" on the Favorites heading): add a folder or a tab from its menu, or drag it there. A
  file is added from its menu, a program or a shortcut by dragging it too: a row of the list that
  opens it.
  Drag them to reorder or out to remove them, rename them without renaming the folder, and give
  them an icon of their own from any picture, icon file or program ("Change icon…").
  Put them in groups with a title of your own ("Move to group ›" in a favorite's menu, or drop them
  on a group's block): a click on the title folds the group to one line that says how many it
  holds, dragging it changes the groups' order, and deleting a group only sets its favorites free.
  The collapsed sidebar parts the groups with a line.
  Folders pinned to Quick Access in File Explorer show up in the list too. Their menus (and the
  drives' and places') open a folder in a tab, a window or a split pane, and
  paste into it. A folder of the tree is cut, renamed and deleted from its menu too, as in the file
  list.
- A Home page with your favorites, recent files, drives (phones and other portable devices too,
  coming and going as they are plugged in, or mounted by a program) and network locations, each with its own
  right-click menu (drives get eject, Format, Disk Cleanup and Properties). Settings › Sidebar and
  Home › Home, or a right click on its heading, hides any of those parts on its own (a hidden part
  isn't built or read). A click on a heading folds its part to one row that says how many items it
  has. The same card turns the page off: so does hiding the last part, or Home in the sidebar. While it is off nothing opens
  it, and what would (a new window or tab, Win+E) opens the user folder.
- Spring-loaded folders, and a Shelf for collecting files from different folders. Its card in the
  sidebar stays open while you change folders and shows each item with the folder it is in. Items
  select as in the file list (Ctrl, Shift, Ctrl+A), and Copy and Move put the selected ones, or all
  of them, into the folder you are in; a drag takes the selected ones too, and a double-click opens
  an item. "Open as a tab" lists the items as a file list with where each one is; Delete there, as
  on the card, takes items off the Shelf and leaves the files where they are. The tab follows the
  Shelf and comes back with the session. A drag that rests is told of the Shelf, three times at
  most. From the keyboard too: "Show shelf", "Shelf: copy items here", "Shelf: move items here" and
  "Clear shelf" are in the command palette and can be given keys.
- One window by default: folders from other apps, Win+E and starting Arke again add a tab to the
  window you used last. Turn off "Single window" in Settings for a window each. Only a window on the
  virtual desktop you are on is used: with none there, a new window opens on it. Shift+click on
  Arke's taskbar button opens a new window, as it does for File Explorer. With "Open folders in
  Arke" on, File Explorer's "Open in new window" gives a tab too, because Windows asks the same way
  for a plain open on some PCs; Arke's own "Open in new window" still opens a window.
- New windows can open on a folder you choose, and so can new tabs, each on its own (Settings › Tabs
  and windows). The "+" buttons do what that setting says, as Ctrl+T does, and their tooltip names
  the shortcut that does the same ("New tab: go to folder" while they open the Go to folder box),
  by the name it has in Settings › Shortcuts.
- With "New windows open to: Last tabs", the windows open when you quit Arke (or Windows shuts
  down) come back with their tabs, in their order on the taskbar and stacked as they were. A window
  you close while others stay open isn't kept.
- Opening folders and moving windows write nothing to the disk: the tabs, window places, recent
  folders and the network shares opened lately (the one used last first) are saved (in
  `session.json`, beside the settings) when you switch to another program, close a window, quit,
  or the PC sleeps or shuts down, and only when they changed. They aren't part of a settings
  backup.
- The › before the drive in the path bar jumps to Home, Documents, any drive or a network share you
  opened; the ⌄ at its end lists the folders you visited last.
- Swipe with two fingers on a touchpad to go back and forward, pinch to size the icons.
- On a touch screen a finger scrolls the file list the way it can scroll; swiped across that way,
  it selects the items it passes, and swiping on selected items drags them, to other programs too.
- "New folder" stays in the toolbar while items are selected; where the pane is too narrow it is
  the first button to move into "⋯".
- "Paste shortcut" in the menu of a folder's empty space, while files are on the clipboard, makes
  a shortcut to each of them there.
- A status row under the list: the item count, and for a selection its count and size, with the
  modified and created dates when it is one item. With folder sizes off, "Calculate size" works
  out just the selected folders', and the preview pane's folder size waits for a click too.
- Rest the mouse on an item and a tip below the pointer says what it is: the type, a program's
  description and version, a picture's or video's size in pixels, the length and bitrate, then size
  and date, its tags, and the whole name where the view cuts it off. The preview pane and Properties
  list a program's description, version and company too.

## Arrange the window

- The layout editor, the pen beside Refresh: drag the pane bar's buttons and the sidebar's sections
  where you want them and hide what you don't use, Back, Forward and the sidebar's button too (with
  all of them gone, the sidebar's top row goes). It works from the keyboard too, and Reset all puts
  everything back.
- The sidebar can be made wider by dragging its edge and collapses to a column of icons (Ctrl+B,
  or its edge dragged most of the way in; the column's edge drags it open again), which can open
  over the content when you rest the pointer on it, or only at the window's left edge (off by
  default); the column has the same places (drives, Linux distributions, phones, cloud folders, and the network
  places with the first two letters of their names), and a favorite's
  button, the Recycle Bin's and the Shelf's have their right-click menus. Settings, the workspaces,
  the Shelf and the Recycle Bin are icons in one row at its foot, wherever the tabs are; the last two
  can be moved up into the list with "Edit layout" or from their menus. The Shelf's shows how many
  items it holds, the Recycle Bin's whether something is in it. The sidebar's
  sections collapse with a click on their heading, and the folder tree follows the folder you're
  in (also when it is a favorite, which stays the marked row, or on a mapped drive under
  Network); what it opens on the way stays open until you close it. Network drives show how full
  they are like local ones. Any drive, the user folder, a cloud folder or a WSL distribution can be
  hidden on its own from its menu, and "Edit layout" puts them in the order you like, which Home
  and the path bar follow. A favorite removed by mistake comes back with Undo, and the
  Favorites heading's menu adds back Desktop, Downloads and Windows' other folders, wherever they
  are kept.
- The window can be as narrow as 500 pixels, for a snap layout or a corner of the screen. The
  sidebar is a column of icons while there is no room for it, where Ctrl+B or its button opens it
  over the folder; it comes back by itself in a wider window. Settings' categories turn to icons
  too, and resting the pointer on them shows their names.
- Light, dark, dark gray and pure black themes (black for OLED screens, without the window material
  and tint), accent colors, and a background tint or image.
- Interface scale from 80% to 150%, on top of Windows' own scale.
- The text alone can be larger or smaller: it follows "Text size" in Windows' accessibility settings, or a size of its own. Rows, buttons and columns grow with it.
- Any installed font for the interface, in any of its weights up to semibold.
- A command palette (Ctrl+Shift+P) for every command, and shortcuts you can change: as many keys for
  a command as you like. "Invert selection" is one of them, without a key until you give it one.

## Preview

- A resizable preview pane and Quick Look (Space) for images (SVG too), camera raw files, PDF, Word,
  Excel and PowerPoint, text and code with syntax highlighting, Markdown, archives, `.gz` files and
  folders. Quick Look also plays videos and audio files.
- The details under the preview stand beside their labels, or under them where the pane is too
  narrow for both (long labels, as in German or Russian).
- Camera raw files (CR2, CR3, NEF, ARW, DNG, RAF, ORF, RW2 and more) show the preview they carry,
  with the camera and exposure, without any raw codec installed.
- HEIC, AVIF and JPEG XL pictures show what Windows makes of them, as File Explorer does (it needs
  the codec for the format installed). A JPEG XL file's size is read from the file itself, for the
  Dimensions column and the preview's details.
- A file of a type Arke doesn't know shows the picture its program makes for Windows, if one is
  installed (CorelDRAW, CAD, fonts...), or its content when that is text (`.ahk`, `.csproj`,
  `.vbs`...).
- Text in a preview can be selected and copied. In Quick Look the Select all key takes all of the
  text shown (text and code, Markdown, Word, the slide shown).
- Videos show a frame, PDFs their first page and EPUB books their cover as their thumbnail.
- In the icons view a shortcut to a picture or video shows the target's thumbnail with the
  shortcut arrow, as File Explorer does. Only targets on fixed local disks are looked at: one on a
  server, a removable drive or online-only keeps the shortcut's icon.
- The icons of programs and shortcuts are as big as thumbnails in the icons view, as in File
  Explorer, and as big as their name leaves room for in the photos view.
- In the icons view a folder shows the pictures it holds on its icon, or frames of its videos, or
  else the type of a file in it; one with nothing in it looks empty (on local drives).
- Quick Look zooms text, documents and PDF pages (Ctrl+wheel), and Space can go to another preview
  program, such as QuickLook, instead.

## Search

- As you type, in this folder, its subfolders or the whole computer: the names with the words as
  typed, which are marked in them, then similar ones on request, with filters for type, size, date
  and tag ([search syntax](search.md)).
- Whole-computer results keep up by themselves: a file made, deleted, renamed or moved anywhere it
  covers comes or goes within a moment, and the list, the selection and the cursor stay where they
  are.
- Whole-computer search leaves out by default the temporary files, caches and browser profiles
  under AppData and ProgramData and Windows' own stores (each can be added back in Settings);
  excluding a folder or adding one back changes the index without rebuilding it. Renaming or
  moving a folder, however large, shows in its results at once, without reading the folder again.
  Network drives are added automatically, except WebDAV ones (a SharePoint library), which only
  join when you add them by hand.
- On Linux, whole-computer search covers the computer's fixed disks: the btrfs subvolumes mounted
  below `/` (`/home`, `/root`, `/srv`, `/var/log`...) count as part of `/`, and a disk mounted
  where the sidebar shows no drive (a `/home` on a partition of its own) has its own root. Never
  btrfs snapshots, the btrfs top level, shares, removable disks or `/proc`, `/sys`, `/dev`, `/run`.
- Search inside files, including PDF and Office documents, in a folder and its subfolders.
- A search of a folder's subfolders goes through every item below it however many there are, and
  lets go of the memory it used as soon as you leave the search.
- A tab keeps its search, each side of a split tab its own: the text, the filters and where it
  searches come back with the last tabs, with a saved workspace and with a reopened tab. Only these
  are saved, never the results: the search runs again when the tab is first shown, and a tab in the
  background starts nothing. When the tab's folder can't be opened, the page says so and the search
  waits for it; when the folder searched is gone, isn't connected or can't be read, the list says
  that rather than that nothing matches.
- Results can be renamed in place, several at once too. A renamed one stays listed until you search
  for something else, also when its new name no longer matches.
- Files and folders you open often come first in whole-computer results. What Arke remembers (what
  you open, the folders you visit, the commands you run) has a switch each in Settings, and Home's
  recent files can be hidden.

## Tags

- Files and folders can have any number of tags, each with a name and a color. Put them on from the
  menu's "Tags" (type to find one or make it), by dragging a tag onto an item or items onto a tag,
  or take a tag along (double-click it, or its brush) and click item after item; Space does it from
  the keyboard, Esc ends it, and it is one step to undo.
- Every view shows a small bookmark for each beside the name, or the names themselves if you like.
- The list of tags in the lower right corner, which stays there with the status row hidden, counts
  the items below the folder shown.
  Pointing at a tag lights what has it, fades the rest, says on each folder how many are inside, and
  marks the places along the scrollbar; a click keeps it so while you go from folder to folder, and
  "List all" finds whatever has it on the whole computer, and says how many aren't there now.
- Tags go along with what Arke renames, moves, copies, deletes and brings back. They are also kept
  with the file itself on NTFS drives and Linux file systems that can, without changing its date, so
  a file moved by another program is found again. Files that came with tags while Arke was closed,
  copied from another drive or PC, show them when you open their folder: only what changed since is
  looked at, in the background, on drives of this PC. Not in files of sync folders or online-only
  files: there they are kept in Arke's own list alone.
- Not in archives or on phones. Turn the feature off by right-clicking the status row or the list's
  icon, or in Settings › Browsing: nothing is lost.

## Files

- Copy and move through the Windows shell engine with progress, undo and redo. Large copies on the
  same drive queue up, while deletes and small copies go straight ahead; the queue can be paused,
  and so can each running job and resumed where it stopped, with optional verify after copy or
  hand-off to another copy program
  such as TeraCopy (experimental). Many small files between local SSDs are copied several at a time,
  much faster than one by one; to and from Windows network shares too, four at a time, asking the
  network to compress files that aren't compressed already (text, code, disk images). Folders with
  paths longer than 260 characters, which the Windows engine can't copy or move, are copied and
  moved by Arke itself to any drive. Hidden Windows attributes a NAS doesn't keep are left behind, as in File Explorer,
  instead of stopping the copy.
- Big folders go to the Recycle Bin at once on local drives, since Windows doesn't check every file
  first. Restore works as usual, and anything Arke can't vouch for (network drives, OneDrive, files
  in use, policies) is left to Windows. It can be turned off in Settings. Loose files take a few
  milliseconds each, still two to six times faster than Windows.
- When some of what you delete doesn't fit the Recycle Bin, Arke asks before anything moves: delete
  all of it, only what fits, or nothing. Where a sync folder (a phone's, for one) lets nothing go to
  the Recycle Bin, it asks whether to delete permanently.
- Ctrl+drag in the same folder makes a copy beside the files ("name - Copy"), as in File Explorer.
- While dragging, Shift moves, Ctrl copies and Ctrl+Shift makes shortcuts, on any drive, as in File
  Explorer; the drag card says so as soon as a key goes down or up.
- Files dropped on a shortcut to a folder go into that folder, as in File Explorer; on a program or a
  shortcut to one they open with it, and a script (`.bat`, `.py`, `.vbs`...) runs with them.
- Batch rename, "Move to new folder", and a move/copy/shortcut menu when you drag with the right mouse
  button or drop with Alt held.
- A rename the system refuses (a name taken, a file in use) brings the rename box back with what you
  typed, unless you have gone on to something else.
- Renaming a file to a name another file has asks whether to use the first free number instead
  ("two (2).txt"). Renaming a folder to a name another folder has asks whether to merge them: files
  of the same name inside are asked about as in any move, what you skip stays in the old folder, and
  Ctrl+Z brings the old folder back. Both as in File Explorer; renaming several items at once skips
  the numbers already taken.
- Files dragged in from FTP and SFTP programs that download them themselves once they know where
  they were let go are downloaded into that folder, as in File Explorer.
- A mail attachment or other file dragged out of a web page is saved as the file the browser
  downloads, with its name and its mark of the web, not as a link, as in File Explorer.
- Pasting a picture or text makes a new file of it.
- A Properties window of its own (Alt+Enter): sizes, where a folder's space goes, attributes, the app
  a file opens with, SHA-256, unblocking downloaded files, and whether a folder is shared on the
  network, with Windows' window for sharing it. Windows' own is one click away. A whole
  drive is counted in seconds, from the search index or, with the search service, from the drive's
  file table the way WizTree does.

## Places

- Network shares that fail fast when a server is offline and show the last known contents;
  `\\server` lists its shares (Windows only). On Linux, Add network location and a typed
  `\\server\share` or `smb://server/share` mount the share through gvfs (`gio`, with gvfs's SMB
  backend installed), signing in when it asks, and the share then shows up under Network as
  "share on server", as one the desktop mounted does. SFTP, WebDAV and FTP locations (experimental; plain http and FTP
  only after you allow the unencrypted connection for that location, and an SFTP server that signs
  only with the outdated SHA-1 likewise; FTP is plain FTP, passive
  mode, with names in UTF-8 or GBK, no FTPS yet; servers that need no sign-in and servers that
  answer oddly about an item that is not there are read by the standard replies). An address typed with its password
  (`ftp://user:password@host`) signs in with it for the session, as File Explorer does, without
  the password showing anywhere. Mapped drives and network places can get names of their own,
  kept in Arke only.
- A shared folder can be added as a network location without a drive letter (choose None in "Add
  network location"): it is kept as one of Windows' own network locations, listed under Network as
  "share on server", signed in with Windows' stored credentials, and still there after a restart.
- Network shares and mapped drives get thumbnails too (Settings › Browsing, "Thumbnails on network
  locations"; never SFTP, WebDAV, FTP or phones). They are read through a lane of their own: one
  file at a time from a server, the rest queued, never every thread that reads pictures, only what
  is on screen (a big picture's read stops once it scrolls away), not while Arke copies from or to
  that server, and nothing at all for a thumbnail Arke already keeps. Files of any size get one:
  camera raw and design files are read only where their preview is, and videos, Office documents
  and PDFs are asked of Windows. Programs show their own icons; shortcuts there keep the plain one.
- Files on a server or a phone can be dragged to other programs. Those that read the contents (File
  Explorer, browsers, VS Code) get them straight from there; for the others Arke downloads the files
  (up to 4 GB) as you let go, with progress and Cancel.
- OneDrive and other cloud folders with sync status. Previews never download online-only files.
- In a Git or Subversion working copy, a mark after the name of what is as committed (a green check),
  was changed, added, isn't under version control yet or has a conflict, in every view; a folder has
  the mark of what is in it, and so has a submodule. Ignored items have none, nor has what can't be
  told for sure. A project has its mark in the folder it is in, too. Arke reads the records itself,
  so neither program has to be installed.
- What other programs mark files with in File Explorer (Google Drive's sync state, the lock of a
  program that encrypts files) stands there too. Each program is asked in a process of its own: a
  slow one delays only its own marks, and one that hangs is left out until Arke is started again.
  Both kinds can be turned off in Settings › Browsing.
- Phones, e-book readers, cameras and other devices connected by USB show under This PC: browse
  them, open files, copy and move to and from them, and rename, delete (for good, after asking) and
  make folders on them, as far as each device allows. What a device can't do (an iPhone or camera
  that is read-only, a locked card) isn't offered, and a copy that doesn't fit is refused before it
  starts. A file cut off partway is removed from the device, or named when it can't be. When
  Windows stops to read a whole device again (minutes on a full phone), the status bar says so
  instead of failing after a minute; the tab can go elsewhere meanwhile, and quitting Arke never
  leaves the device stuck until it is plugged in again.
- Drives are drawn as what they are: a disk in the computer, one on a cable, a stick, a disc drive
  with or without a disc (which goes by the disc's name), a mapped drive. Servers show what they
  speak (SFTP, WebDAV, FTP). A drive that was given an icon in Windows keeps it.
- A network drive Windows remembers but hasn't connected (after a restart, or away from its network)
  is listed as File Explorer lists it, in the sidebar, on Home and in the path bar's list: with a
  cross on its icon and the words "Not connected", which screen readers read out. Opening or
  expanding it connects it, and says why when that fails. Listing asks no server, only Windows'
  own record, and follows when File Explorer, a VPN or another program connects, disconnects or
  removes a drive. Disconnect in its menu removes it for good, also while it isn't connected.
- Opening a disc drive from Home runs the program an installation disc names (its `autorun.inf`),
  as a double-click in File Explorer's This PC does; the sidebar and "Open in new tab" browse it.
- A BitLocker drive that is locked has an Unlock button where its contents would be, which shows
  Windows' own dialog and opens the drive once it is unlocked.
- A drive Windows can't read (an unformatted or damaged stick) is listed like File Explorer lists
  it; opening it says why, with Try again and Format (Windows' own dialog). A card reader with no
  card in it stays hidden, as File Explorer hides empty drives by default.
- A folder you have no permission to open offers "Get access permanently…", File Explorer's
  Continue: after administrator approval your account is added to the folder's permissions and
  the folder opens. Windows' own folders, which File Explorer can't open either, say so instead.
- Archives open as folders, with their own place in the path bar, tabs, history and favorites. A
  double click goes in unless another program is the default for the type (Settings › Browsing has
  it always go in); "Open as a folder" in the menu always does. `arke.exe pack.zip`, a path
  through an archive, and an archive another program opens as a folder (with "Open folders in
  Arke" on) lead into it too. A zip shows compressed size and ratio as columns, and what needs a
  password has a lock. Properties shows what the archive
  says of an item, and "Extract" in the toolbar and the background menu extracts all of it.
- Out of an archive, files open, copy, drag to folders and other programs, compress and preview
  like any others. Programs get a copy, so changes aren't saved back. A password is asked for once,
  when something is taken out or the archive hides its names, and kept until Arke quits.
- A zip can be changed like a folder: paste into it, drop files in it or on its icon (in a list or
  among the sidebar's favorites), cut or move items out (dragged into another program they are
  always copied, as from a server; cut and paste moves them there), rename, delete (for good, after asking), make folders and files, and undo all but a
  deletion or a replaced file, as long as nothing else changed the zip. Arke writes the new zip
  beside the old one, reads it back and only then puts it in its place, so a full disk, a cancel or
  a crash leaves the old one whole; what isn't touched is copied as it is, without compressing it
  again. What goes into a zip with a password gets the same password. Other formats, split or
  signed zips and archives in archives say why they can't be changed, and don't offer it.
- Archives: preview and extract zip and 7z (password-protected ones too), tar (.gz, .xz, .bz2, .zst)
  and RAR, compress to zip. Files out of a downloaded archive keep its mark of the web, as in
  File Explorer, whichever way they come out. RAR and the xz / bzip2 / zstd tars need Windows 11 (they use the
  libarchive built into it; 23H2 and later reads them all). The format is told by the file's first
  bytes, the extension only when they say nothing, so a compressed tar called `.tar` opens too.
  Where only administrators may write, compressing, extracting and copying or moving out of an archive
  ask for permission before they start; the archive itself is read and written without it, and only
  the result is put in place with it. A move takes out of the archive only what got there.
  Extracting into the folder itself asks about files whose names are taken there (Keep both,
  Replace, Skip), as a copy does; the rest comes out without asking.

## Windows

- Arke's windows are made without the system menu style, so tools that extend the window frame
  into the client area can't draw Windows' own caption buttons over Arke's. The system menu itself
  (Restore, Move, Size, Minimize, Maximize, Close) still opens with Alt+Space, a right click on the
  title bar and Shift+right-click on the taskbar button; Arke shows it.
- A double-click on the empty title bar maximizes or restores the window, also when a program such
  as a mouse or macro tool sends it.
- A context menu of its own, with the full Windows menu under "More options" or, if you like, in the
  main menu. Windows commands you pin (Git Bash, Windows Terminal, VS Code, 7-Zip, NanaZip...) show as
  soon as the menu opens, and Shift+right-click shows the whole Windows menu at once, extended
  commands included, as in File Explorer. Other programs' items are in the menu from the start, as they
  were the last time for that kind of item; one picked before Windows has answered runs as soon as it
  has. The first menu of a type of file has the items every file's menu has; the ones that don't
  apply leave once Windows has answered. Where two programs name a command alike, pinning one
  leaves the other in the menu. While a menu is open the keyboard is its own, as in
  Windows: shortcuts such as F2, Delete or Ctrl+V do nothing until it closes.
  A picture opened in Photos or Windows Photo Viewer, with a double-click or from "Open with", steps
  through its folder in Arke's sort order, as from File Explorer.
  "Copy path" writes paths in quotes, as they are, or with forward slashes, as you choose. "Add to
  Start menu", where the Windows menu has "Pin to Start", puts the item in the Start menu's list of
  apps.
  Settings › Context menu › Customize menu order shows each kind of menu (a file's, a folder's, the
  empty space's, several items', in an archive, on a server or phone, a search result's, the
  sidebar's) as a right click shows it: drag its rows into one order shared by all of them, Cut,
  Copy, Rename and Delete out of the icon row or back, pinned commands of other programs among
  Arke's own, add or remove separators, and drag what you don't use into Hidden items. Any item with
  an icon and no submenu can go into the icon row too, pinned commands of other programs included.
  With anything but Cut, Copy, Rename and Delete there the row shows icons only, in every language,
  each with its name while the pointer rests on it or the keyboard is on it; without, the names are
  back. It is one line: when it is full, an item let go on a button swaps with it. What is there
  isn't in the menu below; another program's button is there, grayed out, until the program answers.
  From the keyboard the menu (its icon-row buttons first) and Hidden items are one Tab stop each,
  with Add group and Add separator between them; Add separator adds the line below the row you were
  on: the arrows go from row to row, Alt (or Shift+Alt) with Up or Down moves the row (Up from the
  first place puts it into the icon row, Down from the row's end takes it out), and Space hides it or
  shows it again; a
  screen reader reads each row's key as in the menus themselves. Add group makes a submenu of your
  own, named as you like and opening beside its row as it does in the menu: drag items onto it or
  between its rows, pinned commands of other programs too, and rename it or take it apart below it.
  A click on its row closes it, and the next opens it again.
  From the keyboard Right goes into it, Left back and then closes it, Alt+Right puts a row into it,
  Alt+Left takes it out and F2 renames it. A menu leaves out a group that has nothing for it. "More options" opens
  the same way with the items other programs last had in that kind of menu: a click on an item's
  pin, Enter on it or dragging it out pins it to the menu, and the same way back unpins it. The menus of
  tabs, the title bar, the sidebar's headings, the Recycle Bin page and the path bar keep their own
  order.
- Custom commands (Settings › Context menu): your own programs and scripts, run on what is selected.
  Each has a name and a command line, and shows for files (all, or the types you list), folders, the
  empty space of a folder, or any of these. It is in the context menus, where you can move or hide it
  as any entry, in the command palette, and takes a shortcut in Settings › Keyboard shortcuts.
  In the command line `{sources}` is every selected item, `{file}` the item (the command then only
  shows with one selected), `{dir}` the folder they are in and `{list}` a text file with one path a
  line; each path is quoted for you. On empty space the item is the folder itself. `.exe`, `.bat`,
  `.cmd` and `.ps1` files work, programs on the PATH by name, and variables such as
  `%LOCALAPPDATA%`. Arke starts the program in that folder and is done with it. Nothing runs a
  command by itself, and importing settings lists the commands in the file and adds them only when
  you say so.
- Optionally (experimental) open folders in Arke instead of File Explorer (folders opened from other
  apps included), also "Show in folder" from browsers and "Open file location" from other apps.
  Turning it on also turns on "Keep running after closing windows", which it needs. File
  Explorer you start yourself (Win+E, the taskbar, Start) stays File Explorer unless you also turn on
  "Win+E opens Arke too". On a PC where Windows opens File Explorer
  directly from its taskbar icon, Settings says so under the option: pin Arke to the taskbar
  instead (#1281). A copy you didn't install hands folders back to File Explorer whenever it quits,
  so moving or deleting it never leaves folders that don't open, and renaming or moving Arke's exe
  on its drive while it runs is followed. See [what it changes](system-changes.md#open-folders-in-arke).
- Launchers and scripts (Listary, ALTRun, AutoHotkey, PowerShell) can read Arke's windows, tabs and
  selection, search the whole computer or one folder, open folders and fill in the name being
  typed while renaming, through one JSON interface ([integration](integration.md)).
- Updates download quietly in the background and install the next time Arke restarts, never while
  files are being copied and never over a metered connection. One that can't be installed leaves the
  version you have in place, also when a security program takes the new version away. When Arke's
  folder can only be changed with administrator approval, the update waits until you press "Update",
  and Settings > About says how to have it install by itself.
- The first start opens a welcome page in a tab: pick what you are used to (File Explorer, Total
  Commander, Directory Opus, Finder) and how Arke looks, with a preview that follows, choose what
  opens your folders, and see the most used features as short clips. It can be left at any step and
  opened again from Settings > About.
- After an update with new features, their highlights open once in a tab, step by step with short
  clips, and a button to try each right away. They stay on What's new under Settings > About, with
  everything else that changed.
- Quiet when idle: nothing on screen changing means nothing redrawn, minimized included. Folder sizes,
  indexing and the search service run at low priority in Windows' efficiency mode, and with only the
  tray icon left Arke frees its caches and, once no copy runs and you are away (locked, screen off
  or asleep), lets go of the graphics card, taking it back as you return. When Windows runs short
  of memory, Arke drops the caches of what is not on screen (what a visible window shows stays)
  and minimized windows give back their graphics memory until you restore them. A folder's size
  is worked out again only after something
  inside it changed, and on a hard disk folder sizes and thumbnails read one at a time.
- File operations show their progress on Arke's taskbar button, yellow while one waits for your
  answer. One that took more than 10 seconds ends with a Windows notification while you are in
  another program.
- Taskbar jump list, safe USB eject, system tray, settings backup. x64 and ARM64 builds, both tested
  on real hardware.

## Languages

English, 繁體中文, 简体中文, Deutsch, Español, Português (Brasil), 日本語, Русский, Français, 한국어,
ไทย, Tiếng Việt, Italiano, Polski, Українська, Slovenčina and Čeština. Arke follows the Windows display language until you
pick one in Settings › General. Dates and numbers follow Windows' regional format.

## Linux (preview)

Arke also runs on Linux, as a preview that comes with the release candidates for now: X11 and
Wayland, x86_64 and ARM64. `install.sh` installs it in your home folder without root and keeps it up
to date; `.deb`, `.rpm` and Arch packages install it for the whole system and leave updates to the
package manager ([packages and distributions](../packaging/linux/README.md)). Not everything on this
page is there yet: what works so far is tracked in
[#65](https://github.com/Koimsurai/Arke/issues/65).

## Accessibility

Arke works with Windows screen readers through UI Automation, the interface Narrator and NVDA use;
JAWS should work too. It has been checked with NVDA and with UI Automation tools. Feedback from people
who use a screen reader every day is very welcome, other screen readers included.

What works, from the keyboard and with a screen reader: the file list, the sidebar, tabs, the path
bar, the toolbar, search, tags, Settings, menus and the Properties window. F6 and Shift+F6 move between the
areas. Text on the Welcome page and the lines under Settings' row titles are read as text too.
"Read status line" in the command palette (no key by default, assignable in Settings › Keyboard
shortcuts) reads the status line out, also where NVDA+End can't find the window's status bar.
Some dialogs haven't been checked yet. If something can't be reached or isn't announced, please
[open an issue](https://github.com/Koimsurai/Arke/issues) and mention your screen reader and its
version.
