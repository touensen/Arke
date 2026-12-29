# Architecture

How the workspace is split, which way the crates depend on each other, and the rules that keep
it that way. [CONTRIBUTING.md](../CONTRIBUTING.md) has the ground rules for the code itself, and
[design.md](design.md) the design rules: which token, component and motion goes with which role.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `arke-formats` | File formats Arke reads: Office Open XML, Markdown, EXIF, text encodings, highlighting, design files' thumbnails | nothing of Arke |
| `arke-channel` | The channels threads talk over, under the name `flume`: that crate's, compiled once instead of for each type of message | nothing of Arke |
| `arke-lang` | The one list of Arke's languages: each one's own name, the system locales it stands for, how its menus put access keys, its plural forms (app, platform and xtask) | nothing of Arke |
| `arke-notes` | The changeset format and the changelogs (app and xtask) | nothing of Arke |
| `arke-core` | The directory model, sorting, filtering, the index, archives, `wide()` | formats |
| `arke-remote` | SFTP, WebDAV, FTP and phones behind the `Fs` trait | core |
| `arke-ui` | The design system and GPUI widgets: theme, icons, motion, text input, popups | core |
| `arke-platform` | What the app asks of the operating system, behind neutral types | core, remote |
| `arke-indexd` | The optional search service (Windows: the NTFS MFT and USN journal; Linux: fanotify and a journal of its own) | core |
| `arke-video` | What Arke and its video host share: the protocol, the host's loop, and on Linux the frames' shared memory and the socket that hands it over | nothing of Arke |
| `arke-app` | The app: windows, tabs, panes, settings, and the glue to the platform layer | all of the above |
| `arke-video-host` | `arke-video-host`, Linux's video host: plays Quick Look's videos with GStreamer, and reads videos' details and thumbnails where the desktop has no tool for them | video |

`arke-app` is a library (`arke_app`); `arke.exe` is a `main.rs` that calls `arke_app::run`, so
tests and benchmarks use the same code.

Dependencies only point down the table. Nothing depends on `arke-app`, and only `arke-app` and
`arke-ui` depend on GPUI. Cargo enforces both: a crate can't name what it doesn't depend on.
`arke-video-host` is a program of its own, installed beside `arke` on Linux: the only one that
links GStreamer, so `arke` starts where GStreamer isn't installed (`crates/app/src/video_host.rs`).

GPUI and its Windows platform are patched copies of the crates.io packages in `third_party/`;
the changes are kept as patch files there, and `cargo xtask gpui-patches check` compares the
copies with them ([third_party/README.md](../third_party/README.md)).

## The platform layer

Everything that calls the operating system lives in `arke-platform`, one module per system
(`arke_platform::windows`; Linux and macOS get theirs beside it). Its root modules (`types`,
`error`, `paths`, `http`, `takeover`, `tray`, `menu_handler`) hold the neutral types every
system shares.

The app sees the platform through `crates/app/src/platform.rs`:

- `crate::shell::Shell`, the trait for everything tests replace with a fake (file operations,
  menus, places, icons...). `SystemShell` is the real one; its implementation is glue in
  `crates/app/src/platform/windows.rs`, because it combines the platform with app state.
- `platform::sys`, plain functions for system queries tests don't replace, with the same
  signatures on every system.
- Facades (`takeover`, `tray`, `http`, `context_menu`) for the larger pieces.

When the platform needs something of the app (a setting, translated words, the version), the app
passes it in. The text users see for a platform error is the app's: `PlatformError` converts to
`ShellError`, whose messages are in the app's locales.

Code that only exists on Windows by nature (the uninstaller, the legacy tools, the menu and
thumbnail host processes that keep shell extensions and decoders out of Arke) is declared under
`#[cfg(windows)]` and may call `arke_platform::windows` directly. Everything else goes through the
facades, so a port adds modules instead of editing shared code.

On systems Arke isn't ported to, the facades take stand-ins by the same names from
`crates/app/src/platform/unported.rs`: they find nothing, do nothing, or fail as unsupported, so
the app builds there and shared code can't come to depend on Windows unnoticed. A port replaces
them with a module of its own.

A browser is such a port too (`platform/web.rs`), for the Arke on its website. Its code is behind
`#[cfg(target_family = "wasm")]` and in no other build ([web/README.md](../web/README.md)).

The title bar and frame Arke draws go through `arke_ui::chrome`: an element marks itself as a drag
area or a caption button with `caption_area`, which on Windows answers the system's hit test and
elsewhere moves, maximizes and closes the window from the mouse events; `resize_frame` gives a
window with client-side decorations edges to resize it by.

## Where a path is

A `PathBuf` in Arke is a path on this PC's file system, the address of a folder on a server or a
phone (`sftp://me@host/docs`), or a place in an archive (`archive://C:/docs/pack.zip!/photos`,
`arke_core::archive_path`). Only the first kind means anything to the system. Code that reads a
path itself, takes it apart, or hands it to Windows, another program, the search index or the
integration API asks `arke_core::site` first:

- `off_disk(path)`: it isn't on the file system. Cheap enough for every row.
- `site_of(path)`: which kind it is, to handle each; a `match` on it leaves none out.
- `arke_core::remote::is_remote(path)`: it is on a server. Only where that is the question, such as
  signing in: its "no" doesn't mean the disk.

`RoutingFs` (arke-remote) sends what is read to the disk, the server or the archive code, and
`RemoteShell` (the app) lets only paths on the disk through to the system. People see a place in an
archive as a path through the archive file (`arke_core::path::shown`).

## Shared helpers

Use these instead of writing another copy:

- `arke_core::wide(s)`: a NUL-terminated UTF-16 string for the Windows API.
- `arke_platform::spawn_thread(name, f)`: a named background thread whose spawn failure is logged.
- `arke_platform::paths`: Arke's folders under `%APPDATA%` and `%LOCALAPPDATA%` (the XDG config,
  state and cache folders elsewhere).
- `crate::ask::on_thread(name, work)` (the app): asks something that may block on a thread of its
  own, and gives a future with the answer. Work that only computes goes to the background executor.
- `arke_core::pace::Pace`: whether a list is short enough to work over at once on the UI thread,
  by how long that work takes on this PC. Not a number of items.
- `arke_core::recent::Recent`: a cache that lets go of what wasn't used lately, instead of being
  emptied when it is full.
- `t!`, `tn!` (the app): an interface text, and one that depends on a number. In scope everywhere;
  `rust_i18n::t!` writes the whole lookup out at each place.
- `arke_ui::keynav::step_around`: the row before or after in a list that goes round.
- `arke_ui::components::click_away`: the layer under a flyout that closes it.
- `arke_ui::theme::lifted`: the look of what is being dragged.
- `crates/app/src/tests/kit.rs`: what the app's tests share (waiting, making folders and entries).

## Lists of items

A folder, search results, the Recycle Bin and the Shelf's card are lists of items, and a press, a
key or a rectangle does the same in each. What does it is written once, and each list gives it its
own items:

- `arke_core::Selection`: what is selected, the cursor and where a range starts, told by a name
  no other item of the list has. A folder's is the file name, a search hit's the path below the
  folder searched, a bin item's where it is in the bin. Never a row: rows move.
- `explorer/selection.rs`: `press_selection` and `release_selection`, what a press and its release
  select.
- `explorer/step.rs`: `bind_steps` and `on_steps`, the arrows and the like alone, with Shift and
  with Ctrl, and `Lines`, the item each goes to.
- `explorer/marquee.rs`: `MarqueeList`, the rectangle: a list says where it lies, and what the
  rectangle reaches is selected with `select_hits`.
- `explorer/typing.rs`: `TypedList`, typing a name to go to its item, by keys or an input method.
- `explorer/header.rs`: `label_cell`, a column's header, and `ColumnList`, the dividers that size
  the columns and fit them to their content. How the columns lie is each list's own: a folder's run
  on from the left, the bin's lie against the right edge (`recycle_bin/columns.rs`).
- `explorer/view/shells.rs`: `item_list` and `scrolled`, the list itself, and the row and the tile an
  item is drawn in, with their sizes and washes. What is in them is each list's own.
- `explorer/view/decor.rs`: `Decoration`, everything an item is marked with: its icon or picture,
  its name with the words searched for, faded when it is cut.
- `explorer/checks.rs`, `hover_info.rs`, `icons.rs` and `point.rs`: `CheckList`, `HoverList`,
  `ZoomList` and `PointList`, the check boxes, the tip on an item, Ctrl+wheel and pointing to
  select.
- `explorer/menu/side.rs`: `PageMenu`, the menu of a page's items. The page says which rows it has
  and what they run (`recycle_bin/menu.rs`); the list of the page's tab draws it as its own, with
  its window, keys and access keys, and what a screen reader is told.

A list too long to sort within a frame is sorted in the background, and the page goes on with the
one it has (`arke_core::pace::Pace` says which).

A page keeps what is its own: where its items come from, its buttons and dialogs. A new list uses
these; a part that another file must draw for itself is listed with its reason in `LIST_PARTS`
(`tests/source_checks.rs`).

## Tables

Some things the app has many of are listed in one place, and everything that needs them reads it
there. A new one is a new row:

- `commands.rs`: every command with its name and default keys.
- `menu_entries.rs`: every entry of the context menus with its icon, texts and letters.
- `prefs.rs`, `COLUMNS`: the columns of the file list.
- `workspace/settings_panel/registry.rs`: every setting's row, for its page, Settings' search and
  the report.

## Components

`arke_ui::components` holds the controls every page draws the same way: `Button` (outlined,
accent, quiet, subtle, danger; row and dialog sizes), `IconButton` (20, 24, 26 and 32 px),
`Toggle` (a toolbar button that stays pressed), `Switch`, `Checkbox`, `Link`, `Card` (a settings
or Properties card), `MenuRow`, `Dropdown` with its `DropdownOption`s (the list a select opens),
`Dialog` (the veil and the panel, with Tab kept inside and its fade in and out) and its
`DialogButtons`, `Segmented` (a segmented control's track, with `segment` for each choice) and
`Keycap`, plus the frames text boxes sit in (`field_frame`, `search_frame`). What each looks like
and when to use it is in [design.md](design.md). Each is a GPUI `RenderOnce` built from explicit inputs (its text, icon, state and
handlers): it reads no app state or settings, takes its sizes and colors from the theme, and
reports its role, name and state to screen readers. New UI uses them instead of writing a local
copy; when a control needs a look none of them has, add it as a variant there. `into_div()` hands
back the drawn `div` for what only the app adds (a tooltip below a toolbar button, the toolbar's
keys).

Their states come from the theme's state tokens, never from opacity: under Mica and Acrylic a
faded control lets the desktop show through. A filled control takes `accent_hover` and
`accent_pressed` (or the danger color's) and turns `fill_disabled` with `text_on_disabled` when
it can't be used; the others take `wash` under the pointer and `wash_strong` while pressed, and
`text_disabled` when they can't be used. A control with the keyboard focus shows `focus_ring`.

## Rendering

- `render` draws. It doesn't talk to the system, write files, or build a copy of the state only
  to compare it with the last frame's. To find out whether something changed, compare a revision
  counter (`Selection::revision`, the listing's generation and version) or the fields in place.
- State that a view shows is changed through methods that call `cx.notify()`.
- Lists that can be long are shared (`Arc<[T]>`, `Rc<[T]>`) or borrowed, not cloned per frame.

## What checks this

- **Cargo:** the dependency direction above.
- **Lints** (workspace `Cargo.toml`, `clippy.toml`): every `unsafe` block does one operation and
  has a `// SAFETY:` comment; modules are `foo.rs` beside `foo/` (no `mod.rs`); std's locks are
  disallowed in favor of `parking_lot`.
- **Source checks** (`crates/app/src/tests/source_checks.rs`): shared app code names neither the
  `windows` crate nor `platform::windows`; no `#[path]`; no other copy of `wide()`; nothing starts
  PowerShell but "Open in Terminal"; what asks whether a path is on a server is listed with its
  reason, and `RemoteShell` asks where each path is; UI text comes from the locales; colors and
  sizes come from the theme; controls come from the components (a function named like a control draws one, or
  is on the list of those that stay local, with its reason); no source names one particular
  third-party program.
- **CI:** the portable crates (`arke-channel`, `arke-core`, `arke-formats`, `arke-lang`,
  `arke-notes`, `arke-remote`, `arke-platform`, and `arke-ui` with GPUI's Linux platform) and the app are also checked on
  Linux, so Windows-only code can't slip into shared code unnoticed. The app builds there on the
  platform layer's stand-ins (`platform/unported.rs`), which answer "unsupported"; its build
  script stops on other systems unless `ARKE_UNPORTED=1` is set. The app is also checked for
  browsers, which the website builds each release for.
