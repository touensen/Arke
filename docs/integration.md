# Integration API

Launchers, dialog helpers and scripts (ALTRun, Listary, AutoHotkey, PowerShell...) can read what
Arke shows and ask it to open a folder or run a command. This page is the whole interface: one
JSON format, reachable two ways.

## Principles

- There is only this one interface. Arke has no code for any single tool.
- Two things are guaranteed: the JSON format (version 1) and the command ids, which are the same
  ids Settings › Keyboard shortcuts stores, so they don't change anyway.
- Additions only: later versions add fields, location kinds, commands and error codes, never
  change or remove them. Ignore fields you don't know. Only a change that can't be made that way
  gets a version 2, and version 1 keeps working alongside it for a while.
- Nothing that changes files is available: no delete, move, paste, new folder, undo or redo.
  `rename_text` only fills in the box the user is renaming in; the user still presses Enter.
- Local only: no network, no settings to turn it on.

## Finding Arke's windows

- Every Arke window has the window class `ArkeWindow`. Menus, tooltips and other popups have a
  different class (`ArkeWindow.Popup`), so a search for `ArkeWindow` never finds one.
- Windows are in Windows' Z-order. The Arke window used last is the frontmost `ArkeWindow`
  (`WinExist("ahk_class ArkeWindow")` in AutoHotkey, `FindWindow(L"ArkeWindow", NULL)` in C).

## Two channels, the same JSON

### 1. `WM_COPYDATA` (fast, for dialog jumps and hotkeys)

- Request: send `WM_COPYDATA` to an Arke window, with `wParam` = your own window and
  `COPYDATASTRUCT`:
  - `dwData` = `0x454B5241` ("ARKE")
  - `lpData` / `cbData` = the request, UTF-8 JSON (a terminating NUL is optional)
- Reply: while it handles the message, Arke sends a `WM_COPYDATA` back to your window (the
  `wParam` you passed), with `dwData` = `0x454B5241` and the UTF-8 JSON reply (no terminating
  NUL), then returns `TRUE`. It is the way Total Commander answers; no process is started.
- Use `SendMessageTimeout` with `SMTO_ABORTIFHUNG`, so a busy Arke never holds you up.
- `WM_COPYDATA` with any other `dwData` is not answered (the message returns `FALSE`).
- `open` and `run` act on the window the message was sent to. A message sent to a window that
  isn't one of Arke's main windows (Properties) acts on the window used last.
- Windows doesn't let a program send `WM_COPYDATA` to a program running as administrator unless
  it runs as administrator too.

### 2. The command line (for scripts)

```
arke.exe --api "{\"v\":1,\"cmd\":\"state\"}"
echo {"v":1,"cmd":"state"} | arke.exe --api -
```

- `--api -` reads the request from standard input (cmd and most shells), which avoids quoting it
  on the command line.
- The reply is printed to standard output as one line of UTF-8 JSON. The exit code is 0, or 1
  for an error reply.
- When Arke is already running, the command asks it through Arke's single instance pipe.
- When no Arke is running, `state` replies `{"v":1,"windows":[]}` and `commands` is answered
  without starting Arke. `open` and `run` start Arke in the background first, and then do what
  was asked. `search` needs a running Arke and replies `unavailable` when there is none; it doesn't
  start Arke. Nor does `rename_text`, which replies `not_renaming`.
- `open` and `run` act on the Arke window used last.
- A relative `path` is taken from the folder the command runs in.
- `arke.exe "D:\Folder"` keeps working as before (in single window mode it opens a tab in the
  window used last). Given an archive, it opens it as a folder.
- `arke.exe --search "text"` opens a new window that searches the whole computer for `text`
  (the same as Ctrl+K and typing it). It starts Arke when none is running.

## Requests

Every request is one JSON object: `{"v":1,"cmd":"...", ...parameters}`. Unknown fields are
ignored.

| `cmd` | Parameters | What it does |
| --- | --- | --- |
| `state` | `selection` (default `true`) | Replies with every window, its tabs and panes, what each shows and what is selected; `"selection": false` leaves the selected items out |
| `open` | `path` (required), `new_tab` (default `false`), `select` (array of names, optional) | Shows `path` in the active pane of the window (or in a new tab with `new_tab`) and brings the window to the front; `select` selects those items once the folder is listed |
| `run` | `id` (a command id) | Runs a command palette command in the window's active pane |
| `commands` | none | Lists the ids and names `run` takes, so tools don't have to hard-code them |
| `search` | `query` (required), `limit` (default `50`, at most `1000`), `path` (a folder, optional), `kind` (`"file"` or `"folder"`, optional), `scope` (optional) | Searches the whole computer's index, as the This PC search does, or everything below the folder `path`, as its Subfolders search does, and replies with the best matches |
| `rename_text` | `text` (required), `caret` (default: the end) | Replaces the text in the rename box open in the window's active pane; renames nothing by itself |

`search` details:

- `query` is Arke's own search syntax, the one the search box takes for This PC search: words for
  names, and filters such as `ext:pdf`, `size:>10mb` or `dm:today`. Only the English keywords
  (`ext:`, `size:`, `dm:today`...) are guaranteed to stay as they are. Date words of other
  languages are a convenience for people typing in their own language, and a tool should not
  rely on them.
- `tag:` is the one filter only the search box takes: a query with it is a `bad_request`.
- `limit` is the most hits returned. A larger value than `1000` is cut to `1000`; `0`, a negative
  or a non-integer value is a `bad_request`.
- `path` is the full path of a folder on this computer or on a network share (`\\server\share`).
  The search takes in the folder and everything below it, from the index where that covers the
  folder and from the disk where it doesn't. What was found after 2 seconds is the reply then,
  with `"more": true`.
- `kind` leaves out folders (`"file"`) or files (`"folder"`), the same as `file:` or `folder:` in
  the query.
- `scope` says the same as `path` being there or not: `"computer"` without one, `"folder"` with
  one. It can be left out; any other value is a `bad_request`.
- The hits come in the order Arke's own search lists them. For the whole computer the index holds
  names only, so a `content:` filter is ignored, and it leaves out what Settings › Search leaves
  out (excluded drives and folders). Hidden and system items are left out of every search.
- Only the command line (`arke.exe --api`, which uses Arke's pipe) searches. A `search` sent as
  `WM_COPYDATA` is answered `unavailable` without running: that message is handled on the
  window's own thread, which a query must not hold up.
- Only exact name matches are returned (the similar, fuzzy names the This PC search adds when
  nothing matches are left out). While the first index is still being built the reply is
  `unavailable`, even though some items are already known.
- The query runs inside the running Arke, off the window's thread, against the index it already
  has loaded: the command line never reads the index file. Without a running Arke, or while
  This PC search is off or its first index is still being built, the reply is `unavailable`.

`open` details:

- `path` is a full path: a folder, a drive (`D:\`), a share (`\\server\share`) or a server
  location Arke can open (`sftp://...`).
- A file's path opens its folder with the file selected, an archive's too. With a separator behind
  it (`C:\docs\pack.zip\`), or as a path through it (`C:\docs\pack.zip\photos`), the archive opens
  as a folder.
- `select` holds names of items in that folder (`"report.docx"`); a full path counts as its name.
- With no window open (only the notification area icon), a window opens on `path`.

`rename_text` details:

- `text` is what the box shows afterwards: the whole name, or the name without its extension while
  the box leaves that out (`rename.extension` in the `state` reply). At most 255 characters with
  the extension, and no control characters.
- `caret` counts UTF-16 units, as Windows edit controls do.
- It is the same as typing: Ctrl+Z takes it back in one step, a character no name can have is
  told under the box, and nothing is renamed until the user presses Enter. Other panes and
  windows aren't changed.
- Only Enter applies such a name, also when the user has changed it since. A name typed by hand is
  applied when the box closes in another way too (Tab, a click elsewhere, a `run`); with a text of
  `rename_text` in it the box then closes and the item keeps its name.
- With no rename box open there the reply is the error `not_renaming`. Clicking into another
  program closes the box, so send it from a hotkey over `WM_COPYDATA`, which keeps the focus in
  Arke, rather than from a console.

## Replies

### `state`

```json
{
  "v": 1,
  "windows": [
    {
      "hwnd": "0x1A2B3C",
      "active": true,
      "tabs": [
        {
          "active": true,
          "panes": [
            {
              "active": true,
              "location": { "kind": "folder", "path": "D:\\Work" },
              "selection": ["D:\\Work\\report.docx", "D:\\Work\\notes.txt"]
            },
            {
              "active": false,
              "location": { "kind": "folder", "path": "E:\\Backup" },
              "selection": []
            }
          ]
        },
        {
          "active": false,
          "panes": [
            { "active": true, "location": { "kind": "home" }, "selection": [] }
          ]
        }
      ]
    }
  ]
}
```

- The structure is Arke's own: windows, their tabs, and each tab's panes.
- Two folders side by side are the two panes of the active tab while the tabs are in the sidebar.
  With the tabs on top each side of the window has tabs of its own: the active tab is on the side
  in use, and the tab shown on the other side has `"beside": true` (left out for every other tab;
  since 0.15).
- Each level has exactly one `active: true`. `windows` are front to back (Z-order), so the first,
  active window is the one used last.
- `hwnd` is the window's handle in hex, for sending it `WM_COPYDATA` or activating it.
- `selection` holds full paths (URLs on a server), in list order. In search results it is the
  result under the cursor, also as a full path.
- With `"selection": false` in the request the panes have no `selection` field. A tool that only
  needs the folders (dialog jumps, a folder list) should ask this way: with thousands of items
  selected the full reply runs to megabytes, built while Arke's window waits.
- A pane whose rename box is open also has `rename`:
  `{ "text": "Report.docx", "selection": [0, 6] }`, the text in the box and what is selected in
  it (from, to; the same twice for the caret), in UTF-16 units. While Arke hides extensions and
  the box leaves it out, `"extension": ".docx"` is there too. The item is the pane's `selection`.
- Keys may come in any order.

`location.kind` (more kinds may be added):

| `kind` | Other fields | Meaning |
| --- | --- | --- |
| `folder` | `path` | A folder, drive or network share (`\\server\share`) |
| `remote` | `url` | An SFTP, WebDAV or FTP location |
| `search` | `query`, and `path` (what is searched; absent when searching the whole PC) | Search results |
| `archive` | `path` (the archive file), `inside` (the folder in it, `photos/2024`; empty at its top) | A folder in an archive. Its items have no path another program could open, so `selection` is empty |
| `home` | none | Home |
| `recycle_bin` | none | The Recycle Bin |
| `other` | none | Settings, What's new and other pages |

A tool that needs "a folder path to use" (a dialog jump, say) takes the active pane's `path` when
its `kind` is `folder` and treats every other kind as no folder.

### `open`, `run`, `rename_text`

```json
{ "v": 1, "ok": true }
```

`ok` means the request was accepted: the path exists (or couldn't be checked in time, a share
that doesn't answer, say) and the command is known and allowed. Opening and running then happen
right after the reply. A `run` of a command that moves keyboard focus into Arke (the command
palette, the path bar, the search boxes, Settings...) also brings the window to the front; other
commands leave the foreground alone.

### `commands`

The user's own commands (Settings › Context menu › Custom commands) aren't listed, and `run`
doesn't take them.

```json
{ "v": 1, "commands": [ { "id": "new_tab", "name": "New tab here" }, { "id": "refresh", "name": "Refresh" } ] }
```

`name` is in Arke's interface language.

### `search`

```json
{
  "v": 1,
  "hits": [
    { "path": "C:\\docs\\report.pdf", "is_dir": false, "size": 12345 },
    { "path": "C:\\docs\\reports", "is_dir": true, "size": null }
  ],
  "more": true,
  "total": 128
}
```

For the request `{"v":1,"cmd":"search","query":"report","limit":2}`, or with
`"path":"C:\\docs","kind":"file"` to look for files below one folder.
There is no `ok` field (as in `state` and `commands`). `path` is a full path, `size` is in bytes
and `null` for a folder, or when the index doesn't know it. No match is an empty `hits` list.

`more` is `true` when more items match than `hits` has. `total` is how many match in all, or `null`
when Arke can't tell: a folder that wasn't searched to its end in time, or a query with a folder's
name in it (`docs\report`).

### Errors

```json
{ "v": 1, "error": { "code": "unknown_command", "message": "no command has the id \"x\"" } }
```

| `code` | When |
| --- | --- |
| `bad_request` | Not valid JSON, not an object, a field missing or of the wrong type, an `open` path that isn't a full path, a `search` with an empty `query` or a `tag:` in it, a `limit` below 1, an unknown `scope` or `kind` or a `path` that isn't a folder, or a `rename_text` no name can hold |
| `unknown_command` | An unknown `cmd`, or a `run` id no command has |
| `unsupported_version` | `v` is not `1` |
| `not_allowed` | `run` of a command that changes files |
| `not_found` | `open`, or `search` below, a path that doesn't exist |
| `not_renaming` | `rename_text` with no rename box open in the window's active pane |
| `unavailable` | Command line: Arke is running but didn't answer in time. `search`: sent as `WM_COPYDATA`, no Arke is running, the This PC index is off or not built yet, or the search didn't finish in time |

`message` is English text for people; tools should look at `code`.

## Commands `run` doesn't take

`paste`, `delete`, `delete_permanently`, `new_folder`, `undo`, `redo`, `copy_to_peer`,
`move_to_peer`. They change files, so `run` replies `not_allowed` and `commands` doesn't list
them. Commands added later that change files are left out the same way.

## Examples

### AutoHotkey v2

The current folder of the Arke window used last (`JSON.Load` is from any JSON library for
AutoHotkey v2):

```ahk
ArkeFolder() {
    hwnd := WinExist("ahk_class ArkeWindow")
    if !hwnd
        return ""
    state := JSON.Load(ArkeAsk(hwnd, '{"v":1,"cmd":"state"}'))
    for w in state["windows"]
        if w["active"]
            for t in w["tabs"]
                if t["active"]
                    for p in t["panes"]
                        if p["active"] && p["location"]["kind"] = "folder"
                            return p["location"]["path"]
    return ""
}

; Sends a request and returns the reply, as with Total Commander.
ArkeAsk(hwnd, request) {
    global ArkeReplyText := ""
    size := StrPut(request, "UTF-8") - 1
    data := Buffer(size + 1)
    StrPut(request, data, "UTF-8")
    cds := Buffer(A_PtrSize * 3, 0)
    NumPut("UPtr", 0x454B5241, cds, 0)
    NumPut("UInt", size, cds, A_PtrSize)
    NumPut("Ptr", data.Ptr, cds, A_PtrSize * 2)
    OnMessage(0x4A, ArkeReply)
    ; SMTO_ABORTIFHUNG, at most 5 seconds
    DllCall("SendMessageTimeoutW", "Ptr", hwnd, "UInt", 0x4A, "Ptr", A_ScriptHwnd
        , "Ptr", cds.Ptr, "UInt", 0x2, "UInt", 5000, "Ptr*", &result := 0)
    OnMessage(0x4A, ArkeReply, 0)
    return ArkeReplyText
}

ArkeReply(wParam, lParam, msg, hwnd) {
    global ArkeReplyText
    if NumGet(lParam, 0, "UPtr") != 0x454B5241
        return
    size := NumGet(lParam, A_PtrSize, "UInt")
    ArkeReplyText := StrGet(NumGet(lParam, A_PtrSize * 2, "Ptr"), size, "UTF-8")
    return true
}
```

Open a folder in Arke with two files selected:

```ahk
ArkeAsk(WinExist("ahk_class ArkeWindow")
    , '{"v":1,"cmd":"open","path":"D:\\Work","select":["report.docx","notes.txt"]}')
```

Add today's date to the name being typed, with Ctrl+D while renaming in Arke:

```ahk
#HotIf WinActive("ahk_class ArkeWindow") && ArkeRename()
^d:: {
    rename := ArkeRename()
    SplitPath(rename["text"], , , &ext, &name)
    name .= " - " FormatTime(, "yyyy-MM-dd")
    text := StrReplace(name (ext = "" ? "" : "." ext), "\", "\\")
    ArkeAsk(WinExist("A"), '{"v":1,"cmd":"rename_text","text":"' text '","caret":' StrLen(name) '}')
}
#HotIf

; The rename box of the active pane, or "" with none open.
ArkeRename() {
    state := JSON.Load(ArkeAsk(WinExist("A"), '{"v":1,"cmd":"state","selection":false}'))
    for t in state["windows"][1]["tabs"]
        if t["active"]
            for p in t["panes"]
                if p["active"] && p.Has("rename")
                    return p["rename"]
    return ""
}
```

### PowerShell

Write the JSON as it is, in Windows PowerShell 5.1 and PowerShell 7 alike. (5.1 drops the
quotes inside an argument it passes to a program; Arke then reads the request from its raw
command line, where it is intact.)

The folders of every tab:

```powershell
[Console]::OutputEncoding = [Text.Encoding]::UTF8   # non-ASCII paths
$state = arke.exe --api '{"v":1,"cmd":"state"}' | ConvertFrom-Json
$state.windows.tabs.panes.location | Where-Object kind -eq 'folder' | Select-Object -ExpandProperty path
```

Build requests with `ConvertTo-Json` to get paths escaped right:

```powershell
$request = @{ v = 1; cmd = 'open'; path = 'D:\Work'; new_tab = $true } | ConvertTo-Json -Compress
arke.exe --api $request
```
