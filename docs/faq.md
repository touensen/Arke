# Questions and known limitations

[简体中文](faq.zh-CN.md)

Things people ask about again and again. Each answer says what happens, why, and what to do. If yours
isn't here, [Discussions](https://github.com/Koimsurai/Arke/discussions) is the place for questions,
and Settings › About and updates › Report a problem opens a bug report with the details filled in.

## Opening folders and Win+E

### Win+E or the File Explorer icon on the taskbar still opens File Explorer

On some PCs, Windows sends Win+E and the taskbar's File Explorer icon straight to File Explorer,
without asking the setting Arke uses to take over (a change Windows has been rolling out since late
2026). Arke still catches Win+E there, but only while it runs: keep **Settings › General › Keep
running after closing windows** on. After you quit Arke from the notification area, Win+E opens File
Explorer again; that is expected on these PCs.

Arke doesn't work around the taskbar icon: unpin File Explorer from the taskbar and pin Arke
instead. Details:
[What Arke changes on your system](system-changes.md#open-folders-in-arke).

### Double-clicking a folder on the desktop flashes a File Explorer window

The desktop is part of File Explorer, and on some PCs it opens folders by itself instead of asking
which program should. Arke then sees the new File Explorer window, opens the folder and closes that
window, so it shows for a moment. Folders opened from other programs, shortcuts and Win+E go to Arke
directly. Tracked in [#1862](https://github.com/Koimsurai/Arke/issues/1862).

### Some folders still open in File Explorer while it has a window open

A tab add-on for File Explorer, such as QTTabBar, moves each new File Explorer window into a tab of
the window already open. Arke then never sees a new window to take the folder from, so the folder
stays in File Explorer. Without File Explorer windows open, or without the add-on, folders open in
Arke ([#1974](https://github.com/Koimsurai/Arke/issues/1974)).

The two features work against each other, so use one of them: turn off the add-on's option that
opens new windows as tabs (or uninstall the add-on), or turn off **Open folders in Arke** and keep
the add-on.

### This PC or Win+E opens my user folder, not the drives

Both open what **Settings › Tabs and windows › New windows open to** says. Pick Home there to see your
drives and favorites.

### Open and Save dialogs in other programs are still Windows' own

Replacing them needs code inside every other program, which Arke doesn't do by default. Why, and
where it stands: [Discussion #1288](https://github.com/Koimsurai/Arke/discussions/1288).

## Context menus

### Items other programs add to the context menu are slow, or say they timed out

Arke reads other programs' menu items in a separate process, so a slow or broken extension can't
freeze or crash Arke. The menu opens with the items it learned the last time for that kind of item,
and they work as soon as the extension has answered. Extensions that look things up first, such as
version control (TortoiseSVN) or cloud drives, can take seconds. If a menu keeps timing out, report it
with Report a problem.

## Search and views

### Search results are only shown as a list

Results from subfolders and the whole computer use the Details view for now. Icons and Photos views
for search results are tracked in [#1211](https://github.com/Koimsurai/Arke/issues/1211).

### Whole-computer search misses files changed while Arke was closed

Without the search service, Arke keeps the index current by watching folders while it runs, so
changes made while it was closed can be missing. Turn on **Settings › Search › Live updates
(background service)**: the service reads each NTFS drive's change journal, so the index is current
as soon as Arke starts. More: [The NTFS change journal](change-journal.md).

## Devices and networks

### A phone or camera won't take files

Arke copies to phones and e-book readers as File Explorer does, but some devices are read-only
over USB: iPhones, most cameras and locked memory cards. Arke doesn't offer what such a device
can't do. On an Android phone, pick **File transfer** in the USB notification after plugging it in;
the phone shows only some folders, or none, until it is unlocked.

## Installing and updating

### On Linux, Settings › About still shows the old version after an upgrade

Arke keeps running in the background after its windows close, so the old version stays in memory
until it quits. Within the hour Arke notices the new program and offers "Restart" in Settings ›
About; or run `arke --quit` and open Arke again.

### Where is the log if Arke won't start?

`%LOCALAPPDATA%\Arke\arke.log` on Windows, `~/.local/state/arke/arke.log` on Linux. Attach it to a bug
report.

### Is this download the real Arke?

Only the downloads listed in [Security › Official downloads](../SECURITY.md#official-downloads) are
Arke's. Copies elsewhere have been found with malware in them.
