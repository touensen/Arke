# Keyboard guide

Everything in Arke can be reached from the keyboard. This page lists the default keys, grouped by
the part of the window you are in. It is written to be read with a screen reader.

- Every shortcut below can be changed in **Settings › Keyboard shortcuts**. The page also lets you
  search for a command or a key. The commands are a list that is one Tab stop: Up, Down, Home, End,
  Page Up and Page Down move in it, Enter or Space records a new key, Delete takes the keys away,
  and Tab goes to the command's own buttons (reset, remove) and then out of the list.
- **Ctrl+Shift+P** opens the command palette: type part of a command's name and press Enter to run
  it. Each row shows its current key. This also works for commands that have no key by default.
- Where this guide says "Enter", a screen reader's default action (the key that clicks the item
  under the screen reader cursor) does the same. That is how a screen reader opens menus and
  dropdowns, and expands or collapses sections in Settings.

## Screen readers

Arke exposes its window through Windows UI Automation, which is what Narrator and NVDA use (JAWS
reads the same interface). So far it has been checked with UI Automation tools only; nobody has
used it with a screen reader day to day yet. If you try it, please tell us what works and what
does not (see the end of this page).

Arke's default shortcuts do not use Insert or Caps Lock, the modifier keys of NVDA and JAWS.

## Moving between areas

| Keys | Action |
| --- | --- |
| F6 | Go to the next area: file list, sidebar, path bar, toolbar, search box, the list of tags while tags are turned on, an error message's buttons while one is shown, then back to the list |
| Shift+F6 | Go to the previous area |
| Tab · Shift+Tab | Go to the next · previous stop: each pane's file list (the other pane of a split view is the next stop), the sidebar, the path bar, each button of the toolbar, the search box and its panel, then back to the list. On the Home page each section (favorites, drives, network, recent files) is a stop; Left from its first card goes to its heading, where Left folds the section and Right opens it. Menus, dialogs, rename and the Settings pages keep their own Tab |
| Ctrl+B | Show or hide the sidebar (F6 skips the sidebar while it is hidden) |
| Ctrl+L or Alt+D | Go straight to the path bar |
| Ctrl+F | Go straight to the search box |
| Esc | In the sidebar, the toolbar or the search panel: go back toward the file list |

## File list

Moving and selecting:

| Keys | Action |
| --- | --- |
| Up, Down | Previous or next item |
| Left, Right | In icon views: one item sideways. In details view with "Expand folders in the list" on: collapse or expand a folder |
| Page Up, Page Down | Move a page up or down |
| Home, End | First or last item |
| Shift+Up, Down, Page Up, Page Down, Home, End | Extend the selection |
| Ctrl+Up, Ctrl+Down, Ctrl+Home, Ctrl+End | Move the cursor only, without changing what is selected. Then Ctrl+Space adds or removes the item under it, so items that aren't next to each other can be picked from the keyboard. In icon views Ctrl+Left and Ctrl+Right move sideways too. A screen reader announces the item under the cursor and whether it is selected |
| Ctrl+A | Select all. In Quick Look on text or a document: all of its text, which Ctrl+C then copies |
| Ctrl+numpad plus | Size every column of the Details view to fit its content, in the Recycle Bin too |
| Ctrl+Space or Ctrl+Alt+Space | Add or remove the item under the cursor from the selection. Use Ctrl+Alt+Space where Ctrl+Space turns a Chinese input method on and off |
| Type letters | Jump to the next item whose name starts with what you typed (type-to-jump). When no name does, Windows' default sound plays. Space is part of the name while you are typing. With a Chinese, Japanese or Korean input method, the jump comes when you commit what you composed; the composition shows in a small box under the selected item |
| Esc | Close Quick look if it is open, otherwise clear the filter, otherwise clear the selection |

Opening and navigating:

| Keys | Action |
| --- | --- |
| Enter | Open the item (a folder opens in the same tab) |
| Ctrl+Enter | Open the folder, or the archive Arke opens as one, in a new tab (several selected: each in its own, up to 8) |
| Shift+Enter | Open file location (from search results, go to the folder that holds the item) |
| Alt+Enter | Properties |
| Backspace or Alt+Up | Go up to the parent folder |
| Alt+Left, Alt+Right · Browser Back, Browser Forward | Back, forward (the keys of a keyboard or gesture software) |
| F5 or Ctrl+R | Refresh |
| Space or Shift+Space | Quick look (preview) of the selected item; press it again or Esc to close. Give Quick look another key and Space selects the item the keyboard is on, or the first one, as in File Explorer |
| K | In Quick Look on a video: play or pause |
| Left, Right | In Quick Look on a video: back or forward 5 seconds. On a PDF or slides: turn pages in Details and Columns; in Icons, Photos and List, the previous or next file |
| Page Up, Page Down | In Quick Look on a PDF or slides: turn pages |
| F | In Quick Look on a video: full screen and back (so does a double-click on the picture); Esc leaves full screen first, a second Esc closes Quick Look |
| Ctrl+Shift+Enter | In Quick Look on a file: choose the app to open it with (the Open with button) |
| Shift+F10 or the Menu key | Open the context menu for the selection |
| Shift+Menu key | The same; like Shift+F10 and Shift+right-click, it also lists the extra commands Windows shows only with Shift |

Changing files:

| Keys | Action |
| --- | --- |
| F2 | Rename (with several items selected, rename them all; Tab and Shift+Tab move between names) |
| Delete, Ctrl+D | Move to the Recycle Bin |
| Shift+Delete | Delete permanently |
| Ctrl+C, Ctrl+X, Ctrl+V | Copy, cut, paste |
| Ctrl+Insert, Shift+Insert | Copy, paste, as in File Explorer |
| Ctrl+Shift+C | Copy the path |
| Ctrl+Shift+N | New folder |
| Ctrl+Z | Undo the last file operation |
| Ctrl+Y or Ctrl+Shift+Z | Redo |
| Ctrl+Shift+A | Add to shelf |
| Ctrl+H | Show or hide hidden items |

In confirmation dialogs (before deleting, on an extension change, and the Recycle Bin's), the
keyboard starts on the confirm button:

| Keys | Action |
| --- | --- |
| Left · Right · Tab · Shift+Tab | Move between the buttons |
| Enter · Space | Press the button the keyboard is on |
| Y | Confirm |
| N · Esc | Cancel |

The question about items that don't fit the Recycle Bin starts on Cancel instead, and Y does nothing
there.

When a copy or move meets names that are already taken, Arke lists them in one dialog. The
keyboard starts on Continue:

| Keys | Action |
| --- | --- |
| Up · Down · Home · End | Move between the items |
| Left · Right | The item's previous · next choice (Keep both, Replace, Skip) |
| 1 · 2 · 3 | Keep both · Replace · Skip for the item |
| Ctrl+1 · Ctrl+2 · Ctrl+3 | Keep both · Replace · Skip for every item (Replace only where it is offered) |
| Tab · Shift+Tab | Move between the buttons, each item's choices included |
| Enter · Space | Press the button the keyboard is on (Enter elsewhere: go on with the choices shown) |
| Esc | Cancel: nothing is copied or moved |

## Views

| Keys | Action |
| --- | --- |
| Ctrl+Shift+6 | Details view |
| Ctrl+Shift+1, Ctrl+Shift+2, Ctrl+Shift+3, Ctrl+Shift+4 | Icons: extra large, large, medium, small |
| Ctrl+Shift+5 | List view |
| Ctrl+Shift+9 | Photos: the photo wall |
| Ctrl+= , Ctrl+- , Ctrl+0 | Zoom the list in, out, reset |

On the photo wall, Up and Down move within a column of pictures, Left and Right to the previous
and next item in the folder's order, Page Up and Page Down a screen within the column, and
Ctrl+mouse wheel changes the pictures' size.

In the List view, Up and Down move to the previous and next item (on into the next column), Left
and Right to the item beside in the column before or after, and Page Up and Page Down a screen of
columns. The mouse wheel scrolls the columns sideways.

In the columns view, Left goes up and Right into the selected folder, and any key that moves the
selection brings the current column back into view. Shift+mouse wheel scrolls to the levels above.

Columns view, "Expand folders in the list", "Collapse all groups" and "Expand all groups" have no
key by default; use the command palette or assign a key in Settings.

## Sidebar

Press F6 to move into the sidebar. A cursor starts on the row for the folder you are in, and a
screen reader announces the row under it.

| Keys | Action |
| --- | --- |
| Up, Down | Previous or next row (favorites and their groups' titles, Recycle Bin, section headings, folder tree) |
| Home, End | First or last row |
| Right | Expand a folder or a group of favorites, or step into it when it is already expanded |
| Left | Collapse a folder or a group, or go up to its parent |
| Enter or Space | Open the row; the keyboard then goes to the file list. On a group's title: fold or open the group |
| F2 | Rename the favorite, the group of favorites, the drive or the network place |
| Shift+F10 or the Menu key | The row's menu, the one its right click opens |
| Shift+Alt+Up, Down, Left, Right | Move the favorite under the cursor one place, among the tiles or in the list, as dragging it does; past the end of its group it goes on into the next open one, or back out. On a group's title: move the group among the groups |
| Shift+Alt+Home, End | Move the favorite under the cursor to the first or last place of its group, or of the tiles or the list; a group among the groups |
| Esc | Go back to the file list without opening anything |

In the row of buttons at the bottom (Settings, the workspaces, the Shelf, the Recycle Bin), Left and
Right go from button to button, and Up leaves the row: to the last item of the Shelf's card while it
is open, else to the last row above.

On an item of the Shelf's card:

| Keys | Action |
| --- | --- |
| Space | Select it, or take it out of the selection |
| Shift+Up, Shift+Down | Extend the selection by one item |
| Ctrl+A | Select every item |
| Enter | Open it |
| Delete | Take the selected items, or this one, off the Shelf. The files stay where they are |
| Esc | Clear the selection; press it again to go back to the file list |

## Toolbar

The toolbar is the row of buttons beside the path bar (Up, New folder, Sort, the views, Preview
pane, Split and the selection's actions). Press F6 until it is reached; it is one stop, and the
keyboard starts on its first button, which a screen reader announces.

| Keys | Action |
| --- | --- |
| Left, Right | Previous or next button |
| Home, End | First or last button |
| Space or Enter | Press the button |
| Tab, Shift+Tab | In an open Sort or View options panel: the next or previous choice, round the ends |
| Up, Down | In the Sort panel: the row above or below |
| Left, Right | In the Sort panel: the choice beside it; Right (or Enter) on "Other" opens the columns to group by, Left goes back |
| Esc | Close the Sort panel's columns to group by, then the Sort or View options panel, otherwise go back to the file list |

## Layout editor

"Edit layout" in the command palette (a key can be given to it in Settings › Keyboard shortcuts),
the pen beside Back and Forward, or "Edit layout…" in a toolbar button's menu opens it. It is one
stop; a screen reader announces these keys as it opens, the item the keyboard is on, and what
moved. Once it closes the keyboard goes back to where it was.

| Keys | Action |
| --- | --- |
| Tab, Shift+Tab, or Right, Down, Left, Up | Next or previous item, hidden ones and the drives under This PC and Network too, then the preview's choices, the tabs' places, Reset all, Cancel and Done |
| Home, End | First item, or Done |
| Shift+Alt+Left, Right, Up, Down · Shift+Alt+Home, End | Move the item one place · to the first or last place; the navigation buttons go between the sidebar and the toolbar |
| Delete | Hide the item (it stays where it is, faded) |
| Enter or Space | Show the hidden item again; pick the choice; press the button |
| Esc | Close the editor and put everything back as it was |

## Tags

F6 opens the list of tags in the lower right corner, with the keyboard in its box. To put
tags on the selected items, open the menu (Shift+F10), go to "Tags" and press Right: typing finds a
tag or makes one, Enter puts it on or takes it off, and the menu stays open for the next.

In the list:

| Keys | Action |
| --- | --- |
| Type a name | Find a tag; what no tag is called is offered as a new one |
| Up, Down | Previous or next tag |
| Enter | Keep the tag's items highlighted, or stop; on a new name, make the tag |
| F2 | The tag's name, color, "Tag one item after another" and Delete |
| Shift+Alt+Up, Down, Home, End | Move the tag one place, or to the first or last place |
| Tab, Shift+Tab | The other controls of the list |
| Esc | Clear the box, then go back to the file list |

After "Tag one item after another" the arrows go from item to item as always, Space puts the tag on what is
selected or takes it off, and Esc ends it; all of it is one step for Ctrl+Z.

## Error messages

When a file operation fails while the keyboard is in the file list (deleting a file that is in
use, for example), the keyboard moves to the error message at the bottom right, on Retry (or Sign
in) when it offers one and on Close otherwise, and a screen reader reads the message. Anywhere
else, such as a text box or a menu, the keyboard stays where it is. F6 reaches any error message
that is shown.

| Keys | Action |
| --- | --- |
| Tab, Shift+Tab, Left, Right | Next or previous button of the message |
| Space or Enter | Press the button |
| Esc | Go back to the file list; the message stays |

On the Recycle Bin page, a restore or permanent delete that fails while the keyboard is on the
items puts it on the message's Close the same way: Space or Enter closes the message, Esc goes
back to the items and leaves it.

When a folder can't be opened and there is no folder to stay on (a new tab opened on a share you
are not signed in to, for example), a page that says why takes the place of the file list, with
the keyboard on its first button: Retry, or Sign in.

| Keys | Action |
| --- | --- |
| Tab, Shift+Tab, Left, Right | Next or previous button: Retry or Sign in, Up, Edit path |
| Space or Enter | Press the button |

## Tabs and windows

| Keys | Action |
| --- | --- |
| Ctrl+T | Go to folder: a box with recent places, known locations and open tabs; Enter opens the choice in a new tab (or switches to the tab that already has it) |
| Ctrl+N | New window |
| Ctrl+W or Ctrl+F4 | Close the tab (in split view, the active side) |
| Ctrl+Shift+T | Reopen the closed tab |
| Ctrl+Tab or Ctrl+Page Down | Next tab |
| Ctrl+Shift+Tab or Ctrl+Page Up | Previous tab |
| Ctrl+1 … Ctrl+8 | Tab 1 to 8 |
| Ctrl+9 | Last tab |

"New tab here", "Workspaces", "Welcome page", "Quit Arke" and "Turn “Open folders in Arke” on or off" have
no key by default; use the command palette.

## Path bar

| Keys | Action |
| --- | --- |
| Ctrl+L or Alt+D | Edit the path |
| Type a path | Suggestions appear below |
| Up, Down | Move through the suggestions |
| Tab | Accept the highlighted suggestion |
| Enter | Go to the path (or to the highlighted suggestion) |
| Alt+Down or F4 | In the box: the recent locations, the last 20 folders visited or typed, newest first. Up, Down and Enter choose; the last row clears them. The ⌄ button at the bar's end opens the same list |
| Esc | Close the suggestions or leave the path bar |

The Home page has the path bar too: Ctrl+L there (or a click on the bar) gives an empty box, Enter
opens the path in the same tab, and Esc goes back to Home.

## Search and filter

| Keys | Action |
| --- | --- |
| Ctrl+F | Filter or search this folder |
| Ctrl+Shift+F | Search this folder and its subfolders |
| Ctrl+K | Search this PC |
| (none by default) | Bring Arke forward from any program, with the cursor in Search this PC: set it in Settings › Keyboard shortcuts (needs Ctrl, Alt or Win in the key) |
| Alt+S | Switch search mode |
| Down | From the box, move into the results |
| Backspace | At the start of the box, remove the last filter token (type, size, date) |
| Space | After a filter typed in the box (`ext:pdf`, `size:>1mb`...), make it a token |
| Esc | In the box, clear the text and its filter tokens |
| Tab | From the box on to the file list, past the search panel |
| Alt+Down, or Enter in the empty box | Into the search panel (scope and filters) |
| Tab, Shift+Tab | In the search panel: on to the file list, back to the box |
| Up, Down, Left, Right, Home, End | Move inside the panel; the scopes are a radio group, Left and Right choose one |
| Enter or Space | Use the row under the cursor |
| Delete or Backspace | Remove the filter under the cursor |
| Esc | Close an open menu, then the panel |

The search box shows the filters as tokens before the text and the scope on its right; a box too narrow for every token shows one counting them. The [search syntax](search.md) has its own page.

## Go to folder and the command palette

Both open the same box.

| Keys | Action |
| --- | --- |
| Ctrl+T | Go to folder |
| Ctrl+Shift+P | Commands: the box starts with ">" and lists commands |
| Up, Down | Move through the rows |
| Enter | Open the folder, or run the command |
| Shift+Enter | Open the folder in a split beside the current tab |
| Esc | Close |

## Context menus and other menus

| Keys | Action |
| --- | --- |
| Up, Down | Move through the items. The row of buttons (Cut, Copy, Rename, Delete) is at the top of a menu that opens downward: Up from the first item goes to it, and Up again to the last item. When the menu opens upward it is at the bottom: Down from the last item goes to it, and Down again back to the first item |
| Right | Open a submenu; on the row of buttons, the next button |
| Left | Close the submenu; on the row of buttons, the button before |
| A letter or digit | Run the item with that underlined letter (access key); a letter two items share goes to the next of them first. The underlines show once a key is pressed, or from the start when the menu was opened with the keyboard |
| Enter | Run the item |
| Esc | Close the menu (or the submenu) |

Text boxes have a context menu too; open it with Shift+F10 or the Menu key and use the same keys.

The menus of a tab, a sidebar row, the Back and Forward history and the cards on Home take the same keys, access keys included (Home and End go to the first and last item). The keyboard is in the menu while it is open, and goes back to where it was when the menu closes. Ctrl, Shift or Alt pressed on its own leaves a menu open. F2 on a favorite on Home renames it, as Rename in its menu does.

## Split view

| Keys | Action |
| --- | --- |
| Tab · Shift+Tab | The other pane's file list is the next stop after this one's: Tab goes to it from the left pane, Shift+Tab from the right |
| Alt+C | Copy the selection to the other pane |
| Alt+M | Move the selection to the other pane |
| Ctrl+Shift+S | Synchronized browsing |
| Ctrl+Shift+D | Compare folders |

Open a folder in a split from Go to folder with Shift+Enter.

## Settings

| Keys | Action |
| --- | --- |
| Ctrl+, | Open Settings |
| Ctrl+F | Find a setting (the search box at the top) |
| Up, Down, Enter | In an open dropdown or the settings found: move and choose |
| Delete | Context menu: remove the "Open with" program the keyboard is on |
| Shift+Alt+Up, Down · Shift+Alt+Home, End | Customize menu order: move the row the keyboard is on one place · to the first or last place |
| Delete | Customize menu order: put the row the keyboard is on into Hidden items (in Hidden items: back into the menu) |
| Ctrl+Z | Customize menu order: take the last change back |
| Esc | Clear the search box, back from Customize menu order to Context menu, or close Settings |

Sections that expand and dropdowns open with Enter, or with the screen reader's default action.

## Recycle Bin, Properties and other pages

| Keys | Action |
| --- | --- |
| Ctrl+F | Filter the Recycle Bin by name or original location; on Home, search this PC |
| Down, Enter | From the page's search box, into the list (Recycle Bin) |
| Up, Down, Page Up, Page Down, Home, End | Move through the items (Recycle Bin); Left and Right too in its Icons view |
| Shift+Up and the like · Ctrl+Up and the like · Ctrl+Space | Select as far as there · move without selecting · select the item the keyboard is on or take it out (Recycle Bin, as in a folder) |
| Type letters · Space | Jump to the next item whose name starts so, with an input method too · select the item the keyboard is on (Recycle Bin, as in a folder) |
| Ctrl+Shift+6 · Ctrl+Shift+1 to 4 · Ctrl+wheel | Details · the icon sizes · a size smaller or larger (Recycle Bin, as in a folder) |
| Shift+Alt+Left, Right · Shift+Alt+Up, Down · Shift+Alt+Home, End | Move the favorite card the keyboard is on one place · a row up or down, where Up or Down goes · to the first or last place (Home) |
| Ctrl+A | Select all the items shown (Recycle Bin) |
| Enter | Confirm the highlighted choice |
| Tab · Shift+Tab | Move between the controls of the Properties window: the name, the actions, the links, the check boxes and the buttons |
| Space | Press the button or toggle the check box the keyboard is on (Properties) |
| Delete, Ctrl+D, Shift+Delete | Delete the selected items permanently, after the confirmation (Recycle Bin; a folder's keys, also as changed in Settings) |
| Enter, Shift+F10 or the Menu key | The menu of the item the keyboard is on (Recycle Bin): Restore, Open original location, Cut, Delete permanently, with access keys as in a folder's menu |
| F5 | Reload (Recycle Bin) |
| Esc | Close the dialog, clear the selection, then the Recycle Bin's filter, then close the page (also the Properties window and the network connection dialog) |

## Text boxes

The path bar, search box, rename box and other text boxes use the usual Windows keys: Left and
Right, Ctrl+Left and Ctrl+Right by word, Home and End, Shift to select, Ctrl+A, Ctrl+C, Ctrl+X,
Ctrl+V (or Ctrl+Shift+V, which pastes plain text the same way), Ctrl+Z, Backspace, Delete, and Ctrl+Backspace or Ctrl+Delete by word. Enter confirms and
Esc cancels.

## Reporting a problem

If something cannot be reached or is not announced, open an
[issue](https://github.com/Koimsurai/Arke/issues) and say which screen reader and which version you
use, what you pressed and what you expected.
