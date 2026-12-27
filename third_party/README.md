# Patched upstream crates

Copies of crates.io packages with Arke's fixes on top. `[patch.crates-io]` in the workspace
`Cargo.toml` uses them instead of the published version. They keep their own license
(`LICENSE-APACHE`) and are listed in `THIRD_PARTY_LICENSES.md` like any other dependency.

The lists below describe each change. The changes themselves are also kept as patches against
the pristine package, so an upgrade re-applies them and a check catches an edit nobody recorded.

## Patch files

`third_party/patches/<crate>/` holds, for each crate:

- `NNNN-name.patch`: one change each, applied in name order with `git apply`. The text above a
  patch's first `diff --git` line is its description; name the change as in the lists below.
- `removed.txt`: what the copy leaves out of the package (the `examples`, `tests` and `benches`
  folders), applied before the patches so they don't carry deleted files.
- `version.txt`: the package version the patches apply to.

The first patches are committed with the upgrade to 0.3.14; until then the folder doesn't exist
and `check` says so.

`cargo xtask gpui-patches` (`tools/xtask/src/gpui_patches.rs`) keeps them and the copies in step.
It downloads the pristine package once from crates.io, checks its SHA-256 against the crates.io
index and caches it in `target/gpui-upstream/`. Line endings are compared as LF, and the files
`cargo package` adds (`Cargo.toml.orig`, `Cargo.lock`, `.cargo_vcs_info.json`) are left out.

| Command | Does |
| --- | --- |
| `check` | Fails unless each copy is exactly its package plus the patches, naming the files that differ. |
| `export [--per-file]` | Writes the patches from the copies. Existing patches keep their order and description and are rewritten as what they change in the copy's version; changes no patch has go into a new last patch, `NNNN-unsorted.patch`. With no patches yet, or `--per-file`, one patch per changed file. |
| `apply <version> [--force]` | Builds the pristine `<version>` plus the patches in `target/gpui-upstream/work/`, reports each patch as applied, merged (3-way), already upstream or conflicting, and only then swaps the copy in (the old one goes to `target/gpui-upstream/backup/`). With a conflict it replaces nothing, unless `--force` puts the result with its conflict markers in place. |

Each takes `--crate gpui-pre`, `--crate gpui-pre-windows`, `--crate gpui-pre-linux` or
`--crate gpui-pre-wgpu` for one crate, and `--root <dir>` to work on the `third_party` folder in `<dir>` instead of the
workspace's.

To change GPUI:
1. Edit the copy and test the change.
2. `cargo xtask gpui-patches export`. The change lands in `NNNN-unsorted.patch`: rename it for a
   new change, or move its hunks into the patch of the change it extends (see below).
3. Add or update the change's entry in the lists below.
4. `cargo xtask gpui-patches check`.

To split or regroup patches (the first export writes one patch per file, not per change): a
patch is a plain `git diff`, so a hunk can be moved to another patch with its file's
`diff --git`, `index`, `---` and `+++` lines, keeping each file's hunks in order. For larger
moves, apply the patches as commits in a scratch repository (`git init`, then the pristine
package from `target/gpui-upstream/<crate>-<version>/` and one commit per patch), split or
squash them there (`git rebase -i`, `git add -p`), and write each commit back with
`git show --format=%B --full-index --binary <commit> > NNNN-name.patch`. Then run `export`, which
re-applies the patches in order and rewrites their line numbers, and `check`.

When gpui-pre is upgraded:
1. `cargo xtask gpui-patches apply <new version>`. On a conflict, update the patch by hand and
   run it again, or run it with `--force` and fix the conflict markers in the copy.
2. Set the `=` versions of `gpui`, `gpui_platform` and `gpui_windows` in the workspace
   `Cargo.toml`, then build and test (on Windows and on Linux).
3. `cargo xtask gpui-patches export` rebases the patches on the new version. It drops the ones
   upstream now has and reports the ones that no longer apply (their changes go to
   `NNNN-unsorted.patch`; sort them back in).
4. `cargo xtask gpui-patches check`, then update the versions in the headings below and drop
   the entries of changes upstream has.

## gpui-pre-linux 0.3.14

Zed's Linux platform crate (Apache-2.0), X11 and Wayland, used through `gpui_platform`'s `x11`
and `wayland` features, unchanged except for:

- `WindowKind::AnchoredPopup` on X11 (`src/linux/x11/window.rs` `popup_bounds`,
  `X11WindowState::new`, `origin`, `map_window`, `activate`; `src/linux/x11/client.rs`
  `open_window`). Upstream rejects popups on X11 (Wayland has them, through `xdg_popup`), so
  Arke's menus, each a popup window (`crates/ui/src/popup.rs`), didn't open. A popup is now an
  override-redirect window with `_NET_WM_WINDOW_TYPE_POPUP_MENU`, which the window manager
  neither places, decorates nor focuses. It is made at the `anchor` point of `anchor_rect` (from
  the parent's origin as `bounds` reports it) plus `offset`, extending toward `gravity`, without
  the 2 px nudge other windows get. `constraint_adjustment` and `grab` are not applied, as on
  Windows: Arke places its menus against the monitors' work areas itself and moves them with
  `ConfigureWindow`. Made hidden (`show: false`), it isn't mapped on opening: whoever places it
  maps it, so it never shows where it was made. `activate` only maps it, so focus and the
  keyboard stay in the parent. It takes no drops (no `XdndAware`). Where it takes the mouse is
  its input shape, which Arke sets with XShape (`crates/ui/src/linux_popup.rs`).
- Wayland anchored popups placed by their content (`src/linux/wayland/window.rs`
  `PendingPopupState`, `WaylandPopupSurfaceState::new`, `show_pending_popup`,
  `unmap_child_popups`, `handle_popup_event`, `window_geometry`, `place_popup`). Upstream gives
  a popup its role, size and place when it is made, but a menu only knows its size once laid
  out. A popup made hidden (`show: false`) is now a surface without a role until
  `activate_window`; `Window::place_popup` (see gpui-pre) sets its options, size and geometry
  first, and repositions a shown one (`xdg_popup.reposition`). The geometry (the panel, without
  its shadow) is `set_window_geometry`, so the compositor places and keeps on the screen the
  panel only, and anchor rects are relative to the parent's geometry. The popup's `bounds`
  origin is where the compositor put it, in the parent's surface coordinates (upstream it stays
  at 0,0), so Arke can tell which way a menu flipped (`crates/ui/src/popup/wayland.rs`). A
  window going first takes the popup role from the popups over it, topmost first: a menu
  closing with its submenu open drops its windows in no set order, and destroying a popup under
  a mapped one is a protocol error for which mutter ended Arke's connection.
- Wayland displays in logical pixels (`src/linux/wayland/client.rs` `Output::logical`,
  `Output::logical_bounds`, `output_done`, the `zxdg_output_v1` dispatch;
  `src/linux/wayland/window.rs` `display`). Upstream divided each output's mode by its integer
  `wl_output` scale, so at 125% or 150% a display came out smaller than it is, and `displays()`
  and `Window::display()` divided by different scales. The place and size now come from
  xdg-output, which every major compositor has. Mutter, unless it scales its layout (fractional
  scaling off), gives the mode's own size there for an output at 200%; like GTK, a logical size
  that is the mode's at a scale above 1 is taken as device pixels.
- Activation tokens passed on by another process (`src/linux/platform.rs`
  `set_activation_token`, `src/linux/display_connection.rs`, `src/linux/wayland/client.rs`
  `WaylandConnection::set_activation_token`, `WaylandClientStatePtr::take_activation_token`;
  `src/linux/wayland/window.rs` `activate`). Upstream
  uses only the token the process was started with, for its first window. The resident Arke
  opens windows for later launches, which pass on their `XDG_ACTIVATION_TOKEN`: kept as the
  startup token is, the next toplevel window opened takes focus with it, or `activate` uses it
  instead of asking for a token of its own, which the compositor grants no focus without a recent
  press.
- X11 windows get `WM_CLASS` from `WindowParams::app_id` when they are made
  (`src/linux/x11/window.rs` `X11WindowState::new`), not only from `set_app_id` once they exist,
  so the dock and the application menu match even the first window to Arke's desktop entry.
- X11 windows open where they are asked to (`src/linux/x11/window.rs` `X11WindowState::new`).
  Upstream sets no position hint, and Mutter places a window without one by its own rules, so a
  window reopened at the place saved from the last session landed elsewhere. `WM_NORMAL_HINTS`
  now says the position is the program's (PPosition). Upstream also makes every window 2 px to
  the right of where it was asked for, a workaround for content drawn outside a window opened at
  the screen's corner; it now applies to that case only, or a window reopened where it was would
  creep right each time.
- X11 activation (`src/linux/x11/client.rs` `set_activation_token`, `take_activation_token`;
  `src/linux/x11/window.rs` `activate`, `_NET_WM_USER_TIME`). The startup id a later launch
  passes on (`DESKTOP_STARTUP_ID`) is kept, and the next window activated takes the focus with
  its time; `activate` asks the window manager through `_NET_ACTIVE_WINDOW` (upstream only raised
  the window, which a window manager with focus stealing prevention leaves behind).
- Input methods follow the text field (`src/linux/x11/xim_handler.rs`, `src/linux/x11/client.rs`,
  `src/linux/x11/window.rs` `sync_xim`; `src/linux/wayland/client.rs`,
  `src/linux/wayland/window.rs`). X11: the XIM input context has focus only while a text field
  has the keyboard, composition is dropped when the field loses the keyboard, and the candidate window moves to the
  caret after the frame that laid the field out. Wayland (text-input-v3): preedit, commit and
  `delete_surrounding_text` wait for `done` and are applied in the protocol's order, the preedit
  keeps its cursor, and the cursor rectangle follows the caret after the next frame.
- Dragging files out to other programs (`src/linux/file_drag.rs`; Wayland
  `src/linux/wayland/client.rs`, `src/linux/wayland/window.rs` `start_file_drag_out`: a
  `wl_data_source` with `text/uri-list` and text, copy and/or move, from the press serial; X11
  `src/linux/x11/drag_out.rs`: an XDND source with a pointer and keyboard grab, `XdndProxy`,
  timeouts, `XdndActionList` and Escape to cancel). Upstream could only take drops. The X11 drop
  target also reads all of `XDND_DATA` (upstream cut it at 4 KiB).
- X11 windows are opaque where a 32-bit one would stay black (`src/linux/x11/window.rs`
  `argb_window_stays_black`, `X11WindowState::new`). Mesa before 24.0.2 presents lavapipe's
  software frames with a PutImage of depth 24 when the X server has no DRI3 (Xvfb, a virtual
  machine without 3D acceleration; Debian 12 and Ubuntu 22.04 ship such Mesa), which the 32-bit
  (ARGB) window upstream always picks rejects, so nothing is ever drawn. In that case only (the
  adapter, made early through a 1×1 probe window if no window has made it yet, is Vulkan on the
  CPU with such a Mesa), the window takes the screen's own visual and offers no client-side
  decorations, so the window manager draws the frame.
- No X input method server is not an error (`src/linux/x11/client.rs` `take_xim`). Upstream logged
  "bug: XIM connection not set" on every focus change and click when none runs (a desktop without
  IBus or Fcitx, or one whose server went away); now the input method is just skipped.
- Idle X11 windows don't wake on every vblank (`src/linux/x11/window.rs` `FrameDemand`,
  `X11WindowStatePtr::frame_demand`, `schedule_frame`, `frame_waker`, `draw`;
  `src/linux/x11/client.rs` `RefreshState::Parked`, `WindowRef::wake_token`, `open_window`,
  `drop_window`, `update_refresh_loop`, `wake_refresh_loop`, `start_refresh_loop`, the
  `X11Connection` drop; test `frame_demand_wakes_only_a_parked_refresh_loop`). After
  zed-industries/zed#67766, still open upstream. A visible window's refresh timer fired at the
  display's rate for as long as the window was visible, whether or not anything changed, so an
  idle Arke kept the UI thread waking 60 to 144 times a second. Now a tick in which GPUI neither
  asked for a frame nor drew one stops the timer (`Parked`); `schedule_frame`, the frame waker
  (any `notify`, animation or resize) and a draw ring a calloop ping owned by the client, whose
  handler starts it again. The upstream PR waits four idle ticks before it parks; Arke parks after
  one, as the Windows frame gate does (a draw counts as demand, which gives anything deferred
  meanwhile and a GPU recovery its next tick). Expose events still draw directly; hiding a parked
  window makes it `Hidden` as before. Without a ping the loop never parks. Replace this with
  upstream's once merged.

## gpui-pre-wgpu 0.3.14

Zed's wgpu renderer crate (Apache-2.0), which draws GPUI's windows on Linux, unchanged except
for:

- Atlas pages for images apart from glyphs (`src/wgpu_atlas.rs` `is_dedicated_size`,
  `WgpuAtlasTextures::allocate` and `push_texture`, `WgpuAtlasTexture::dedicated`, `is_image`,
  `byte_size`, `remove_where`, `texture_bytes`; the test `remove_deallocates_tile_space_for_reuse`
  now uses tiles under 512 px): the page layout of zed-industries/zed#67659, merged upstream, as
  under gpui-pre-windows. Its background polling to reclaim freed textures (a thread that sleeps
  16 to 250 ms) and per-tile upload cancellation are not taken. Drop this once upstream has it.
- `src/wgpu_renderer.rs` `WgpuRendererCore::path_buffers`, `write_path_data`, `write_path_tiles`:
  a frame's paths are uploaded from gpui-pre's `PathBuffers` (see there), kept between frames.
- Pipelines shared between windows (`src/wgpu_renderer.rs` `SharedPipelines`,
  `WgpuRendererCore::new`, `rebuild_pipelines`; `src/wgpu_context.rs` `WgpuContext::pipelines`).
  Upstream builds the bind group layouts and every pipeline again for each window, compiling
  the shaders each time: about 30 ms per window. Arke opens a window for each menu
  (`crates/ui/src/popup.rs`), and an X11 window that turns transparent after it is made built
  them twice, so a menu took 80 to 95 ms to show on an AMD 780M. Now the device's context keeps
  the layouts and one set of pipelines per surface format, alpha mode and shader variant, and
  every renderer takes them from there; a recovered device starts with a new context, so none
  outlive their device. The same menu now shows in about 32 ms.
- Shared video frames (`src/wgpu_renderer.rs` `prepare_surfaces`, `SurfaceTextures`,
  `ycbcr_to_rgb`, the `Surfaces` batch; `src/shaders.wgsl` `SurfaceParams::ycbcr_to_rgb`): draws
  gpui-pre's `SharedFrames` (see there), which upstream drew nothing for on Linux. Each surface's
  NV12 frame goes into an R8 luma and an RG8 chroma texture kept while the surface is drawn and
  written again only for a frame with a new serial, then through the surfaces pipeline. The
  YCbCr to RGB matrix comes with the frame (BT.601, BT.709 or BT.2020, limited or full range);
  upstream's shader hard-coded BT.601 limited range.
- Variable fonts at the weight asked for (`src/cosmic_text_system.rs` `at_weight`,
  `weight_axis`, `LoadedFont::weight`, `render_glyph_image`). A variable font is one face whose
  weight is a setting of its `wght` axis; upstream loaded every face at the normal weight, so
  bold text in one came out regular. That is the desktop's own font on Ubuntu (Ubuntu Sans) and
  Fedora (Cantarell). A weight its axis reaches is now loaded once as its own font, shaped at
  that weight by cosmic-text and drawn with swash at it.

## gpui-pre-windows 0.3.14

Zed's Windows platform crate (Apache-2.0), unchanged except for:

- `Cargo.toml` `image` features: only `bmp`, `gif`, `jpeg`, `png`, `rayon`, `tiff` and `webp`,
  as in gpui-pre below.
- Right-to-left text (`src/direct_write.rs` `DrawGlyphRun`, `StringIndexConverter`,
  `glyph_utf16_start_indices`): zed-industries/zed#67281 (which supersedes #57237), still open
  upstream. DirectWrite has already reordered and shaped the run; upstream dropped its
  `bidiLevel` and `baselineOriginX`, so Arabic, Hebrew and Persian came out reversed. A
  right-to-left run is now laid out leftwards from its baseline origin, glyphs are sorted left
  to right, the run width ignores glyph offsets, and UTF-16 positions map to UTF-8 through a
  table (none for ASCII) because such runs report their clusters in descending order. Since
  0.3.14 the PR's tab hunk is in too: a tab's invisible glyph sits where the layout's hit test
  puts it (`metrics.left`) instead of at the end of the line so far, and the width is the
  furthest right edge. Its tests come along: the pure ones (`test_cluster_map`,
  `test_cluster_map_handles_rtl_clusters` and
  `test_string_index_converter_handles_descending_utf16_indices`) and
  `rtl_runs_are_laid_out_in_visual_order` (DirectWrite with Segoe UI); as in the PR, the Hebrew
  strings leave `tabs_preserve_native_advances_and_cursor`. Drop this once upstream has it; see
  `LineLayout::split_at` under gpui-pre for the other half, and the wrapped right-to-left text
  there for `wrapped_rtl_names_fill_their_lines_and_end_with_the_ellipsis`. (#277)
- `src/platform.rs` `Platform::drag_threshold`: reports `SM_CXDRAG` and `SM_CYDRAG` (at 96 DPI, so
  logical pixels) for the drag threshold of gpui-pre (see there). Usually 4 px; GPUI's own was 2 px,
  twice as sensitive as File Explorer.
- `src/directx_renderer.rs` `DirectXResources::depth_stencil_texture`, `ensure_depth_buffer`,
  `is_opaque_rectangle`, `render`, `pre_draw`: a window's depth buffer is made on the first frame
  that has an opaque rectangle, and dropped when the window is resized or on the next frame
  without one, instead of being kept for every window at all times. The depth buffer
  (`D32_FLOAT`, 4 bytes per window pixel) came with 0.3.14: opaque rectangles (solid, fully
  opaque, square corners, no border) are drawn first, front to back, writing depth, and every
  later pass skips the pixels they cover. That pass is the only one that writes depth, so a frame
  without such a quad skips it and binds no depth buffer, which turns the depth test off and
  changes nothing; `is_opaque_rectangle` is the shader's test of the same name (a quad it missed
  would not be drawn, `opaque_rectangles_match_the_shader`). `RUST_LOG=gpui_windows=debug` logs
  each time the buffer is made or dropped. Per window pixel: the swap chain's 3 buffers take 12
  bytes. 0.3.11 added 20 for the path intermediate textures (one of them 4x MSAA), which Arke
  made only while paths were drawn; 0.3.14 draws paths in tiles without them (that half of this
  patch is gone), and adds the 4 of the depth buffer. So a window now takes 12 bytes per pixel
  on frames without opaque rectangles and 16 with them (upstream: 16 always). A window that
  draws an opaque rectangle costs 4 bytes per pixel more than with 0.3.11 and Arke's patch, about
  21 MB for a maximized window on a 2880x1800 screen. On GPUs that share system memory
  (integrated graphics), that memory counts as the process's private bytes. (#95)
- Idle vsync (`src/frame_gate.rs`, new; `src/platform.rs` `begin_vsync_thread`; `src/window.rs`
  `frame_waker`, `schedule_frame` and `draw`, which also has the resize failure path; `src/events.rs`
  `draw_window` and `report_visibility`). Upstream, the `VSyncProvider` thread invalidates every window on
  every vblank, so an idle Arke woke its UI thread about twice per refresh (about 1,300 context
  switches a second at 164 Hz), minimized, or with no window at all in the tray. GPUI's core
  already calls a window's `frame_waker` and `schedule_frame` whenever it needs a frame, and
  macOS uses that to pause its display link; Windows returned no waker. With this change:
  - A window goes idle after a vsync tick in which GPUI neither presented nor asked for a frame.
    A present keeps it ticking one more time, which serves anything deferred meanwhile.
  - The vsync thread skips idle, hidden and minimized windows, and when none is left it waits on
    an event instead of `DwmFlush`. The frame waker, `schedule_frame`, showing or restoring a
    window, a re-entrant draw that had to be deferred, and a failed resize all wake it.
  - While it sleeps, `ID3D11Device4::RegisterDeviceRemovedEvent` wakes it on a lost device, so
    recovery doesn't wait for the next frame.

  Worth offering upstream (Zed has the same loop).
- Quieter log (`src/window.rs` `calculate_window_bounds` and `mouse_position`): a failed
  `GetWindowPlacement` is logged only while the window still exists (it fails for every window
  being closed), and a failed `GetCursorPos` (the screen is locked) is a debug line, not an
  error.
- Quieter log on older Windows 10 (`src/util.rs` `configure_dwm_dark_mode`, `dark_mode_attribute`,
  `windows_build_number`; `src/window.rs` `mouse_position`): the dark frame attribute is 20 only
  from build 18985; 1809 to 1909 know it as 19 (`DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1`, not
  in the windows crate) and earlier builds have none, so asking for 20 there failed with an
  invalid parameter error for every window opened. It is now asked with the attribute the build
  has, and not at all before 1809. A failed `ScreenToClient` in `mouse_position` is logged only
  while the window still exists. Test: `dark_mode_attribute_follows_the_build`. (#909)
- Touchpad gestures over an idle window (`src/events.rs` `handle_dm_pointer_hit_test` and
  `draw_window`, `src/direct_manipulation.rs` `interacting`): Direct Manipulation's updates are
  only read in `draw_window`, and an idle window doesn't draw (see Idle vsync above). A touchpad
  contact now wakes the window, and the window keeps drawing while the gesture runs or glides
  on (`RUNNING`, `INERTIA`). Before, a two-finger scroll over a window that hadn't been clicked
  read one update and stopped until a click woke the window. (#258)
- `src/events.rs` `handle_mouse_wheel_msg`: the wheel event's Ctrl is also set when the message's
  key state has `MK_CONTROL`. Upstream reads only the thread's key state, and a touchpad pinch
  that arrives as a wheel message (Ctrl in the message, no Ctrl key down) scrolled instead of
  zooming. Pinches Direct Manipulation takes come as `PinchEvent`s, which Arke's icon zoom
  handles. (#825)
- No `WS_SYSMENU` for a window that draws its own title bar (`src/system_menu.rs`, new:
  `normal_window_style`, `keeps_system_menu`, `enabled_commands`, `track`; `src/window.rs`
  `WindowsWindow::new`, `WindowsWindowInner::own_system_menu`, `client_corner`,
  `show_system_menu`; `src/events.rs` `handle_msg`, `handle_syscommand_msg`,
  `handle_popup_system_menu_msg`, `handle_nc_mouse_up_msg`). Tools that extend the window frame
  into the client area make DWM draw the standard caption buttons over the app's own for a
  window with `WS_SYSMENU`; without the style they aren't drawn. A window with the system's title
  bar and a dialog keep it. Windows then has no system menu for it (`GetSystemMenu` returns
  nothing), so Alt+Space (`SC_KEYMENU` with the space), a right click on the title bar that the
  app left alone (`HTCAPTION`) and the taskbar's Shift+right click (`WM_POPUPSYSTEMMENU`, 0x313)
  show a menu built with `CreatePopupMenu`: Restore, Move, Size, Minimize, Maximize and Close,
  enabled as the window's state says, Close in bold, with the texts of the system's own menu
  (read once per menu from a hidden window that has the style and is never shown) and its access
  keys. What is chosen is posted back as `WM_SYSCOMMAND`, so `DefWindowProc` does the rest,
  including Move and Size by keyboard. The style is never added to the window, not even while the
  menu is up: that is a modal loop, long enough for DWM to draw the buttons. Tests:
  `a_window_that_draws_its_own_title_bar_has_no_system_menu_style` and the others in
  `system_menu.rs`.
- `src/window.rs` `PlatformWindow::start_window_move` (upstream's Windows window leaves the
  default, which does nothing): posts `WM_SYSCOMMAND` with `SC_MOVE | HTCAPTION` at the cursor
  after `ReleaseCapture`, so the system's move loop takes over as if the title bar had been
  pressed. Arke uses it when the search box is dragged. (A posted `WM_NCLBUTTONDOWN` reached the
  app as a press first, which the search box took, so the window didn't move.)
- `src/window.rs` `WindowsWindow::new` with gpui-pre's `WindowParams::maximized`: a focused window
  that opens as `WindowBounds::Maximized` gets `SW_SHOWMAXIMIZED` in its first placement (the
  bounds stay its restore bounds). Upstream showed it at those bounds and maximized it with
  `ShowWindowAsync` a moment later, a visible flash at the restored size. (#244)
- `src/window.rs` `impl Drop for WindowsWindow`: a window closed from its title bar has already
  been destroyed by Windows when GPUI drops it, so hiding it, revoking its drop target and
  destroying it again each failed and logged an "invalid window handle" error (four per closed
  Properties window). They are skipped when `IsWindow` says the window is gone.
- `src/events.rs` `handle_destroy_msg`: the drop target is revoked in `WM_DESTROY`. It holds the
  window's state, renderer included, and OLE only lets go of it while the window exists; revoked
  when GPUI dropped the window, as upstream does, it stayed for good after a close from the title
  bar or Alt+F4: about 30 MB and 90 MB of GPU memory per window, for as long as Arke ran in the
  tray. Measured on the ARM64 test PC after 15 windows: 569 MB and 1.45 GB of GPU memory before,
  118 MB and none after. Worth offering upstream. (#986, #658)
- `src/window.rs` `WindowsDragDropHandler::Drop`: the dropped files are asked for again when the
  drop happens, not only when the drag enters. 7-Zip and NanaZip list placeholder paths during the
  drag and only extract to a temp folder when asked after the button is released (and delete it
  once the drop returns), so dropping from them moved files that didn't exist (#168). When the
  list changed, the drag is entered again with the new list before the drop.
- `src/virtual_drop.rs` (new) and `src/window.rs` `dropped_paths`, `DragEnter` and `Drop`: drops of
  virtual files, which a source describes with `FileGroupDescriptorW` (or the ANSI
  `FileGroupDescriptor`) and hands over through `FileContents` instead of listing files on disk
  (Outlook attachments, browser images, zip folders, phones). Upstream accepts only `CF_HDROP`, so
  these were refused (#206). Such a drop lists one marker path (`VIRTUAL_DROP_ROOT`), and while it
  is dispatched the app takes the data object with `take_dropped_data_object` to read the files
  (Arke's `platform/windows/virtual_drop.rs`). `CF_HDROP` still wins when a source offers both. A drag offering
  neither logs its formats, so a report says what the source offered.
- `src/virtual_drop.rs` and `src/window.rs` `dropped_paths` and `Drop`: a source whose `CF_HDROP`
  names no files (Bandizip's "fast drag and drop", which extracts straight into the folder its
  shell drag-and-drop handler is told about) lists the marker `SHELL_DROP_ROOT`, and its data
  object is taken the same way, for Arke to hand to the folder's drop target in the shell (#553;
  Arke's `platform/windows/shell_drop.rs`). Upstream entered such a drag with no paths, so the
  drop did nothing.
- `src/virtual_drop.rs` `makes_files_later` and `src/window.rs` `dropped_paths`: a source that
  says it has `CF_HDROP` but hands the files over only once the drop has returned, to a drop that
  told it it finishes later (`IDataObjectAsyncCapability`), lists the marker `VIRTUAL_DROP_ROOT`
  too. A browser does this for a file a web page drags out, which it downloads then; Arke's
  `platform/windows/virtual_drop.rs` asks for the files in the background. Upstream refused the
  drag.
- `src/drop_effect.rs` (new) and `src/window.rs` `WindowsDragDropHandler` (`report_keys`,
  `DragEnter`, `DragOver`, `DragLeave`, `Drop`): drags from other programs follow the keys held
  and say what a drop would do. Upstream ignored the key state OLE passes and always answered
  copy; the window's modifiers stayed as they were before the drag, since the source has the
  keyboard while it drags, so Shift held while dragging from the desktop still copied (#609).
  When the drag's keys change, a `ModifiersChanged` event goes to GPUI before the
  `FileDropEvent`, so `Window::modifiers` is right while the drag and the drop are handled. The
  app answers what the drop would do with `set_drop_effect` while it handles the drag move, and
  that effect, if the source allows it (else the first it allows of copy, move and link), goes
  back to OLE and the cursor; nothing said is a copy, as before. `drop_allows` tells the app what
  the source allows while its drag is dispatched. The drop itself still reports a copy to the
  source, since Arke moves the files itself and a source told "moved" may delete them.
- `src/drop_effect.rs` (`note_button`, `dragged_with_right_button`) and `src/window.rs`
  `DragEnter`, `DragOver`: a drag from another program made with the right button is noted from
  `MK_RBUTTON` in its key state, and `dragged_with_right_button` tells the app so while the drag
  and the drop are dispatched, until the drag ends. Upstream dropped the button, so a right drag
  from File Explorer was a plain left drop; Arke now opens its copy/move menu on the drop, as
  File Explorer does (#667). The drop's own key state no longer has the button (it was released),
  so the drop goes by what the drag reported while it moved.
- `src/drop_effect.rs` (`set_drop_may_wait`), `src/virtual_drop.rs` (`before_drop_returns`),
  `src/window.rs` `Drop` and `src/platform.rs` (`handle_message`): a source that only makes the
  files it listed as the drop asks for them (an archive manager extracts them then) no longer
  stops every window until it is done (#2596). Where the app said on the last move that a drop can
  wait, and the files aren't there yet, `Drop` doesn't ask for them itself: the app takes the data
  object with `take_dropped_data_object`, asks on another thread, and waits in what it gave
  `before_drop_returns`, which `Drop` runs after the app handled it and before it returns to the
  source. `handle_message` does with a message what the platform's own loop does, for that wait:
  `DispatchMessageW` alone loses key presses.
- `src/window.rs` `listed_paths`: a source that answers `QueryGetData` for `CF_HDROP` but refuses
  `GetData` with `DV_E_FORMATETC` while the drag passes over (WeChat hands it over only on the drop)
  is logged at debug level, not as an error (#482).
- `src/window.rs` `listed_paths` and `src/virtual_drop.rs` `lists_files`: a source whose
  `QueryGetData` says it has no `CF_HDROP`, though it lists that format and hands it over (WinSCP),
  is asked for it anyway. Upstream refused the drag, so a remote file dragged out of it did nothing
  (#699, #1373).
- `src/events.rs` `WM_MOUSEACTIVATE` (`mouse_activate_answer`, `handle_mouse_activate_msg`,
  `handle_mouse_down_msg`, `handle_mouse_up_msg`) and `src/window.rs` `activate_on_release`: a left
  press in the client area of an inactive window answers `MA_NOACTIVATE`, and the window is
  activated when that button is released over it. Upstream activates on every press, so dragging a
  file from a maximized Arke behind a chat window brought Arke to the front, covering the window
  the file was meant for. File Explorer stays behind in the same case. Title bar, caption buttons,
  borders and the other buttons still activate at once. That press is reported with `first_mouse`
  set.
- `WindowKind::AnchoredPopup` (`src/window.rs` `WindowsWindow::new`, `popup_rect`, `activate`,
  `set_popup_mouse_passthrough`, `set_popup_hit_area`; `src/platform.rs` `open_window`;
  `src/events.rs` `handle_mouse_activate_msg`, `handle_hit_test_msg`). Upstream rejects popups
  on Windows, so menus could only be drawn inside the window they belong to: near its edge they
  were squeezed, and none could reach past it. A popup is now a `WS_POPUP` window owned by
  `PopupOptions::parent` (it stays above it without being topmost over other programs), with
  `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` (no taskbar button, no Alt+Tab entry). It is made at the
  `anchor` point of `anchor_rect` plus `offset`, extending toward `gravity`, sized from
  `window_bounds` at that monitor's scale, so it gets that monitor's DPI from the start.
  `constraint_adjustment` and `grab` are not applied: Arke places its menus itself against the
  monitor's work area and moves them with `SetWindowPos` (`crates/ui/src/popup.rs`). A popup is
  never activated: `WM_MOUSEACTIVATE` answers `MA_NOACTIVATE`, and `activate` only shows it, so
  focus and the keyboard stay in the parent. It is all client area to hit testing, or
  `HTTRANSPARENT` after `set_popup_mouse_passthrough` (a closed menu fading out lets presses
  through to the window below), and outside the area given with `set_popup_hit_area` (a menu's
  panel: a press on the room around it for its shadow reaches what is below, #600). It takes no
  drops.
- `src/events.rs` `handle_capture_changed_msg`, `button_bit`, `handle_mouse_down_msg`,
  `handle_mouse_up_msg`, `handle_mouse_move_msg` and `src/window.rs` `pressed_buttons`: when
  another program takes the mouse capture in the middle of a press, each button still down gets a
  `MouseUp` at a point far outside the window with `click_count` 0. GPUI keeps a press armed (a
  click, or a drag once the mouse moves) until it hears a mouse up, and upstream never sent one
  when the release went to another window: after a double-click opened a file in a program that
  came up under the cursor, the next move with no button down dragged the file and the next
  click dropped it. Capture moving to a window of the same thread (menus, OLE drag and drop, the
  move loop) is left alone. Arke's `crates/app/src/press_guard.rs` sends the same release when a
  move or press shows a button is up, and treats `click_count` 0 as "cancelled".
- `src/events.rs` `handle_nc_mouse_down_msg`, `release_taken_press`, `taken_release`,
  `lost_release` (now also used by `handle_capture_changed_msg`) and `button_vk`: a left press on
  the frame that the app didn't take goes to `DefWindowProc` from the handler itself, and if the
  button is up when it returns, the app gets the same `click_count` 0 release far outside the
  window. On the title bar `DefWindowProc` runs the system's move loop, which may keep the
  release, and the app would go on holding the press until the pointer next moved (Arke's press
  guard takes a second press of a held button for one whose release went elsewhere). This alone
  didn't make a sent double click maximize the window (measured on the ARM test PC); see the next
  entry. A press whose button is still down when `DefWindowProc` returns gets its own release as
  before. Tests: `a_release_the_system_kept_is_told_as_a_lost_one`,
  `each_button_is_read_from_its_own_key`, and in `window.rs`
  `a_sent_double_click_with_no_time_between_counts`. (#1754)
- `src/window.rs` `CaptionClicks`, `CaptionPress`, `DoubleClickRule`, `ClickState::system_rule`
  and `WindowsWindowState::caption_clicks`; `src/events.rs` `handle_nc_mouse_down_msg`,
  `handle_mouse_down_msg`, `caption_double_in_client`, `window_control_at` (now also used by
  `handle_hit_test_msg`) and `log_caption_press`: a double click on the title bar that a program
  sends (`SendInput` with down, up, down, up in one batch, no time and no move between them:
  AutoHotkey's `Click 2`) didn't maximize the window; the same presses 90 ms apart did. Each left
  press on the title bar is now counted by the system's own double-click rule (its time and
  rectangle, by message time and screen point). A second press that the system reported as a
  single `WM_NCLBUTTONDOWN` goes to `DefWindowProc` as the `WM_NCLBUTTONDBLCLK` it is, instead of
  starting the move loop; one that arrived as a client press where the app has the title bar
  (the system's hit test couldn't ask the app) does the same. A double click the system reported
  as one is left to it, as before, and the press after a double click starts over, as the
  system's does. Each title bar press logs one line (the message, what it was taken for, GPUI's
  click count, what became of it), so a report shows which step a double click stops at. Tests:
  `a_sent_double_click_on_the_title_bar_is_one`,
  `the_systems_double_click_on_the_title_bar_stays_its_own`,
  `presses_too_late_or_too_far_apart_are_single`, `a_pair_ends_anywhere_else`. (#1754)
- Window classes and the integration API (`src/window.rs` `WINDOW_CLASS_NAME`, `POPUP_CLASS_NAME`,
  `window_class_for`, `register_window_class`, `set_copydata_handler`, `answer_copydata`,
  `window_procedure`; `src/gpui_windows.rs` exports). Upstream registers every window as
  `Zed::Window`. Normal windows are now `ArkeWindow`, the class other programs find Arke by
  (`ahk_class ArkeWindow`), and every other kind (menus, tooltips, dialogs) is
  `ArkeWindow.Popup`, so such a search never lands on a menu. The window procedure answers
  `WM_COPYDATA` tagged `COPYDATA_ID` ("ARKE") through the handler the app sets: it gets the
  request bytes, and its reply goes straight back to the sender's window (`wParam`) as a
  `WM_COPYDATA` with the same tag (`SendMessageTimeoutW`, so a hung sender can't hang Arke)
  before the message returns `TRUE`. This runs before the window state is looked at, and the
  handler must not touch GPUI (Arke answers from a snapshot, see `crates/app/src/api.rs` and
  `docs/integration.md`). Other `WM_COPYDATA` messages get the default handling. (#193)
- `src/window.rs` `set_destroy_handler`, `window_procedure`; `src/gpui_windows.rs` export: the
  app can set a handler that runs with each window's HWND on `WM_DESTROY`, before GPUI handles the
  message, without looking at the window state (the same rules as the `WM_COPYDATA` handler).
  Arke takes the taskbar's AppUserModel properties off its windows there, as Windows requires
  before a window is gone (`crates/platform/src/windows/app_id.rs`). (#589)
- `src/direct_write.rs` `get_name`: a font with no name in the UI locale or in en-us (a Chinese
  font named only in zh-TW, on a zh-CN system) takes its first name instead of failing, so it is
  no longer left out of the font list with a "No localised string" error per font. (#343)
- `src/window.rs` `begin_modal_drag`, `DispatchingInput` and `on_input`, and `src/events.rs`
  `handle_hit_test_msg`: while an input callback runs (the app is borrowed then) or while Arke runs
  Windows' modal drag loop, `WM_NCHITTEST` doesn't ask the app where the window controls are.
  Asking could only fail: during a drag out of Arke it logged a "RefCell already borrowed" error on
  every mouse move. Arke's `crates/app/src/platform/windows/fileops.rs` `drag_out` holds the drag guard; the
  input count is kept by the wrapper `on_input` puts around the callback. (#338, #343)
- `src/events.rs` `handle_hit_test_msg`, `in_client_area`: a point outside the client area (the
  resize borders left, right and below a window without the system title bar, or the system's
  own title bar) is left to `DefWindowProc` without asking the app where the window controls
  are. The app answers for where it last saw the pointer, so upstream could answer a title bar
  the pointer had just left over a resize border. The top resize band inside the client area is
  answered as before. (#658)
- `src/events.rs` `handle_hit_test_msg` with `gpui-pre`'s `PlatformWindow::on_hit_test_window_control_at`
  (a method beside upstream's, whose callback takes the point; `window.rs` hit-tests the frame on
  screen there; upstream's method is kept as it was, so the Linux and macOS platform crates from
  crates.io still build against the patched `gpui-pre`): a window
  control (the maximize button, the title bar) is answered for the point the system asks about,
  as File Explorer answers. Upstream answered for where the app last saw the pointer, a move
  behind: a pointer that jumped onto the maximize button and stayed got `HTCLIENT`, so Windows 11
  showed no snap layouts. (#658)
- `src/events.rs` `handle_nc_mouse_down_msg`, `is_resize_border` (also used by
  `handle_set_cursor`): a left press on a resize border goes straight to `DefWindowProc` and is
  not dispatched to GPUI, as in zed-industries/zed#67410. Upstream dispatched it first: a
  listener that stopped it kept the window from resizing, and since the system's resize loop
  takes the release, the others were left with a press that never ended. (#658)
- `src/events.rs` `handle_hit_test_msg`, `resize_border_at`, `resize_band_width`,
  `ResizeMetrics`, `frame_resizes_side`, `frame_answer` (replacing upstream's inline top-band
  test and `get_frame_thicknessy`): all eight resize
  borders of a window without the system title bar are worked out in one place from the window
  rectangle, the frame the system keeps on each side and a band of the sizing frame plus padded
  border, never thinner than 8 px at 96 DPI. A side whose frame is at least half the band is
  resized by that frame and keeps the system's answer there; a thinner one (the top, or any side
  where the client area reaches the window's edge) gets the band inside the client area, as the
  top had; where the frame gets no resize border from the system, the window's own answer is
  used. Each corner takes up to twice the band of its two edges. On Windows 10 1809 (LTSC 2019)
  only the top resized, and the top corners only by their outermost pixels; the system answered
  `HTBORDER` on the frame. A report from that build still showed only the top resizing with
  this, so each window logs once what its borders are decided from (`note_resize_inputs`: build,
  window and system DPI, sizing frame and padded border, band, window size and frame, which sides
  are resized from inside, window style and extended style, zoomed, the
  `DwmExtendFrameIntoClientArea` result kept by `update_frame_margins`, and the system's answer
  in the middle of each side's frame), and whether its first press on a resize border started
  the system's resize loop (`handle_resize_press`, which hands the press to `DefWindowProc` as
  before and watches for `WM_ENTERSIZEMOVE`). Tests: `the_resize_band_has_a_sane_width`,
  `the_resize_borders_follow_the_systems_frame`,
  `a_window_without_a_frame_is_resized_from_inside_its_edges`,
  `the_corners_take_the_ends_of_their_edges`,
  `windows_10_1809_at_150_percent_resizes_by_every_edge`,
  `a_side_is_resized_by_a_frame_half_the_band_or_wider`,
  `the_frame_keeps_the_systems_resize_borders_and_replaces_the_rest`,
  `a_screen_point_makes_a_hit_test_lparam`. The rest of the cause on 1809 is the next entry.
  (#1868)
- `src/util.rs` `frame_needs_redirection_bitmap`, `src/window.rs`: on builds before 18362 a
  resizable window that isn't a popup is made without `WS_EX_NOREDIRECTIONBITMAP`. On Windows 10
  1809 (17763) the frame around a window with that style gets no mouse input, though
  `WindowFromPoint` and `WM_NCHITTEST` answer for the window: the pointer stays an arrow over the
  left, right and bottom edges and the corners, and a press goes to the window behind. The window
  still draws through DirectComposition, on top of a redirection bitmap nothing is drawn into.
  Popups (menus, tooltips) keep the style: they have no frame to resize by and are transparent
  around their corners. Test: `only_1809_needs_a_redirection_bitmap_for_its_frame`. (#1868)
- `src/events.rs` `WM_PASTE`, `handle_paste_msg`, `paste_keystroke`: the message is delivered
  to the app as a Ctrl+V key press (carrying its own Ctrl, not the thread's key state), so the
  focused element pastes through its Ctrl+V binding: text in a text box, files in the file list.
  Upstream left it to `DefWindowProc`, which drops it for a window without an edit control, so a
  clipboard manager that pastes with `WM_PASTE` did nothing. Worth offering upstream.
- `src/events.rs` `WM_APPCOMMAND`, `handle_appcommand_msg`: `APPCOMMAND_BROWSER_BACKWARD` /
  `FORWARD` that came from a mouse or other software (gesture tools send these instead of a key)
  reach the app as the `back` / `forward` key, what `VK_BROWSER_BACK` / `FORWARD` already are;
  one that came from the keyboard is left alone, since its key press was delivered already.
  Upstream left the message to `DefWindowProc`, so those tools' Back did nothing. (#472)
- `src/events.rs` `WM_XBUTTONDBLCLK`: a quick second press of a side button is a press like the
  first. Upstream left it to `DefWindowProc`, which turned it into a `WM_APPCOMMAND` as well, so
  two quick presses of Back stepped back three times. (#1872)
- `src/util.rs` `configure_dwm_dark_mode`, `dark_mode_attribute`, and `src/window.rs` pointer
  conversion: the dark frame is asked for with the attribute the Windows build has (19 from
  1809, 20 from 20H1) and not at all before 1809, and converting the pointer of a window that is
  already destroyed is not logged. Upstream logged an error for every window opened on those
  builds and for every window closed. (#909)
- `src/events.rs` `handle_mouse_leave_msg`: `WM_MOUSELEAVE` also reaches the app as
  `PlatformInput::MouseExited` at the last pointer position. Upstream only updated the window's
  hovered status, and since Windows sends no move once the pointer is out, whatever was resting
  under the pointer (a hover, a popup opened for it) stayed as it was. (#841) Not sent while the
  pointer is still on the window (`is_under_pointer`): Windows sends the same messages when it
  goes between the title bar and the rest of the window.
- `src/events.rs` `handle_system_theme_changed`: the appearance callback runs on every
  `ImmersiveColorSet`, not only when light or dark changed: Windows sends the same message when
  the accent color changes, which Arke follows. (#958)
- `src/dispatcher.rs` `dispatch_on_main_thread`: a task that comes in while the app quits, after
  its platform window is gone, is no longer logged as an "Invalid window handle" error. (#934)
- `src/shaders.hlsl` `polychrome_sprite_vertex`, `polychrome_sprite_fragment`: an image is only
  sampled inside its own atlas tile. Drawn bigger than it is, its outer edge blended in the
  image beside it in the atlas, as a faint line along its right or bottom. Worth offering
  upstream.
- `src/window.rs` `a11y_init`: the accessibility adapter starts out knowing the window is focused
  when it is the active window (`GetActiveWindow`, what `WM_ACTIVATE` reports), not only when it
  is the foreground window. The first `WM_ACTIVATE` comes before the adapter exists, and the
  window isn't always the foreground one yet at that point; when it becomes so, no second
  `WM_ACTIVATE` follows. The adapter then thought the window never had focus, so screen readers
  were given no focused element: NVDA read nothing in the main window or Settings. (#322)
- `src/window.rs` `a11y_init` (second change) and `src/destination_list.rs`: some stripped
  Windows installs lack DLLs that Arke delay-loads, and a failed delayed load ends the process.
  `a11y_init` returns without making the adapter when `uiautomationcore.dll` can't be mapped from
  the system folder, so there is no screen reader support but also no crash (every other a11y
  path does nothing without an adapter). `create_destination_list` counts the description's
  UTF-16 units itself instead of calling ICU's `u_strlen`, so `icuuc.dll` isn't needed. (#462)
- `src/window.rs` `WindowsWindow::new`, `show_pending`, `a11y_init`, `show_deferred`: a window
  opened to be shown keeps its placement in `pending_show` and is shown (`SetWindowPlacement`) as
  soon as its accessibility adapter exists, at the end of `a11y_init`, or by `show_deferred` when
  there is none. Upstream showed it before the adapter existed: a screen reader that looked at it
  as it appeared got the bare window, decided it wasn't a UI Automation window and ignored its
  focus from then on, so NVDA running before Arke read nothing as the keyboard moved (about one
  start in two on the ARM test machine; every start after the change). Popups show as before.
  `src/window.rs` `a11y_tree_update` and `src/events.rs` `handle_activate_msg`: `told_focused`
  remembers what the adapter was told; a `WM_ACTIVATE` that found the adapter borrowed is told on
  the next tree update instead of being lost.
- Windows 10 top border, ported from Zed PR #63821 (not merged upstream yet; every hunk is marked
  `zed#63821`): `src/util.rs` `is_windows_10`, `top_border_color` and `configure_dwm_dark_mode`;
  `src/events.rs` `top_border_height`, `needs_win10_top_border`, `update_top_border`,
  `update_frame_margins`, `handle_size_msg`, `handle_activate_msg`, `handle_create_msg` and
  `handle_system_theme_changed`; `src/directx_renderer.rs` `DirectComposition`, `TopBorderVisual`,
  `draw`, `draw_top_border`, `set_top_border_visible` and `resize`; `src/window.rs`
  `WindowsWindowState::active`, `WindowsWindow::new` and `draw`. A window that hides its title bar
  gives the whole top edge to its client area, and Windows 10 (build < 22000) then draws no top
  border at all. The DWM frame is extended 1 px into the client area and the renderer clears that
  row, so DWM draws the active border there; while the window is inactive, a DirectComposition
  visual (one premultiplied pixel, `[43, 43, 43, 128]`, stretched to the window's width) draws it
  instead. These windows ask DWM for a dark frame in either theme, or the border is drawn white.
  None of it runs on Windows 11 except the root visual the scene now hangs off. Arke's own
  change to it: anchored popups (menus) are left out, since they have no frame and are never
  active. The composition target keeps upstream's `CreateTargetForHwnd(hwnd, false)` (0.3.14,
  zed#66368, so child windows such as a WebView2 show above the scene; the PR was written
  against `true`): it only orders the tree against child windows, which Arke's windows don't
  have, and the border visual is in the same tree as the scene. Re-apply on every GPUI upgrade
  until upstream has it, then take upstream's version. (#420)
- DirectX devices made ahead on another thread (`src/directx_devices.rs` `PendingDevices`;
  `src/platform.rs` `new`, `pending_devices`, `attach_pending` (both in `WindowsPlatformState`
  since the GPU is let go with no window, see below), `connect_initially`,
  `finish_attach`, `attach_gpu`, `detach_gpu`, `is_windowed`, `run` and `open_window`). Upstream
  makes the devices in `run` on the UI thread before the app's launch callback, and loading the
  driver and making the shaders took about 220 ms of a 370 ms cold start. `WindowsPlatform::new`
  now starts a `DirectXDevices` thread when the default windowed start can show windows (the
  check `connect_initially` makes). It makes the devices with the same `DirectXDevices::new` (same
  adapter loop from 0, same flags), hands them over, then makes the renderer's shaders while
  holding the device's shader cache. `run` no longer waits for them: the platform counts as
  windowed, and the first `open_window` (or the end of the launch callback, if it opened none)
  takes them and does the rest of `attach_gpu` (vsync) as before. Since 0.3.14 DirectWrite keeps
  no GPU state (color glyph layers are combined on the CPU), so it is no longer told about the
  devices, here or after a device lost. So the work overlaps DirectWrite, the platform window
  and the app's launch callback, and the first window waits only for what isn't ready yet. If
  the app starts headless after all, the devices are dropped unused; if the thread can't start or
  panics, they are made on the UI thread. A
  failure still panics with "failed to initialize DirectX", now at the first window instead of
  before the launch callback. Device lost is handled as before. The log says how long the devices
  took and how long the UI thread waited for them.
- Shaders shared per device (`src/directx_renderer.rs` `PipelineShader`, `PipelineShaders`,
  `ShaderCache`, `PipelineState::new`, `OpaqueQuadPipeline::new`, `DirectXRenderPipelines::new`,
  `DirectXRenderer::new`, `handle_device_lost_impl`; `src/directx_devices.rs`
  `DirectXDevices::shaders`). Upstream every window's renderer made the eight pipelines' sixteen
  shaders (0.3.14: shadow, quad, opaque quad, path tile, underline and the three sprite kinds)
  and their blend and depth-stencil states again, so each menu level (an `AnchoredPopup` window)
  did too, and debug builds compiled them from source each time. They are made once per device
  and shared; each window only makes its instance buffers (and the path curve and paint
  buffers). New devices after a device lost start with an empty cache, which the first window
  recovering onto them fills. `RUST_LOG=gpui_windows=debug` logs each window renderer's creation
  time.

  Both worth offering upstream.
- Text locale (`src/direct_write.rs` `DirectWriteState::layout_locale`, `set_locale`,
  `layout_line_without_separators`, and the user locale read in `DirectWriteTextSystem::new`):
  text formats take the locale given to `PlatformTextSystem::set_locale` (see gpui-pre below)
  instead of always the user's (`GetUserDefaultLocaleName`, which `None` restores). DirectWrite's
  system font fallback picks fonts for characters missing from the UI font by that locale, so Han
  characters shared by Chinese, Japanese and Korean get the shapes of the app's UI language
  rather than the system's. This replaced Arke's hard-coded fallback list (YaHei, JhengHei, Yu
  Gothic in an order per UI language), which covered no other language. Font names are still read in the user's locale, and no font cache depends on the layout
  locale. The user locale is kept without the buffer's trailing NULs, so it compares equal to the
  same name passed in. Worth offering upstream with the gpui-pre half.

- Touch screens (`src/touch.rs`, new; `src/events.rs` `handle_pointer_msg`,
  `handle_pointer_capture_changed_msg`, `touch_event` and the `WM_POINTER*` arms of `handle_msg`;
  `src/window.rs` `WindowsWindowState::touches`): contacts of `PT_TOUCH` pointers are reported as
  `PlatformInput::Touch` and not passed to `DefWindowProc`, so Windows makes no mouse messages for
  them. Upstream left them to `DefWindowProc`, which turns a finger into the mouse: a drag on the
  file list drew a marquee or dragged files instead of scrolling (#378). GPUI's own recognizer
  then turns taps into clicks and drags into scroll events (`ScrollSource::Touch`) that glide on
  after a flick, and offers long presses, which Arke claims (`crates/app/src/touch_hold.rs`). Pen
  and touchpad pointers, the mouse, and touches on the title bar or other non-client parts
  (`WM_NCPOINTER*`) are unchanged. Windows reuses pointer ids, so each contact gets a new
  `TouchId`, and updates of a finger held still are left out. A contact that starts while GPUI
  can't take input (an event handler runs a message loop) is left to `DefWindowProc` as before;
  one already reported that ends meanwhile is reported as cancelled before the next touch event,
  since the recognizer follows one touch at a time and would ignore the others while it waits.
  Touching an anchored popup doesn't activate it (`WM_POINTERACTIVATE`, as `WM_MOUSEACTIVATE`).
  Drag out to other programs (#1621): `touch_contact` says where the followed finger is
  (`GetPointerInfo`, so an end never heard of isn't believed), for the app's drop source, since
  Windows' drag loop reads the mouse buttons. While `begin_modal_drag`'s loop runs, touch messages
  are kept from GPUI (as `missed`) and set the mouse pointer to the finger, which is what makes the
  loop look again (`wake_drag_loop`; a finger lifted in place moves no pointer, so a mouse message
  is posted instead); `begin_modal_drag` puts it there first, and has the thread see the left mouse
  button as held until the finger lifts (`hold_button`), or File Explorer takes the drop for one of
  the right button and asks what to do.
- Shared textures (`src/directx_renderer.rs` `draw_surfaces`, `SharedTextures`, `SharedRing`,
  `SharedFrame`, `open_shared_ring`, `SHARED_TEXTURE_WAIT_MS`, the `surface_sprites` pipeline and
  `render`'s `begin_frame`/`end_frame`; `src/directx_devices.rs` `ADAPTER_LUID`, `adapter_luid`;
  `src/gpui_windows.rs` export): draws gpui-pre's `SurfaceSource::SharedTexture` (see there), the
  Windows side of the `surface` element, which upstream leaves empty on Windows
  (`draw_surfaces` did nothing). A ring is opened on this window's device with
  `ID3D11Device1::OpenSharedResource1` the first frame that draws it (a shader resource view and
  the keyed mutex per texture) and dropped after the first frame that doesn't, so a window
  without one does nothing extra; a device lost drops them all. Each frame is drawn with the
  polychrome sprite shaders as a sprite covering the whole texture (the shader divides the tile
  by the texture's size), from an instance buffer of its own, with a sampler that clamps at the
  edges; the texture's keyed mutex is held (key 0) around the draw, and a texture the producer
  holds past 8 ms is left out of that frame. `AcquireSync` reports a timeout as a success code,
  so it is called through the vtable and its code compared. Which texture of the ring to draw is
  read when the scene is presented (`SharedTexture::current_index`), so a new frame needs only
  gpui-pre's `Window::request_present`. `adapter_luid` says which adapter the devices were made
  on, so the producer (Arke's video host) makes its textures there. Arke plays Quick Look's
  videos with it (#37).
- `src/window.rs` `toggle_fullscreen` and `WindowsWindowState::fullscreen_placement`: going
  fullscreen saves the window's whole placement (`GetWindowPlacement`: maximized or not, and the
  restored bounds) and leaving puts it back (`SetWindowPlacement`) after upstream's own restore
  of the style and rectangle. Upstream only put the rectangle back, so a maximized window came
  back maximized in size but with its restored bounds as the maximized ones. Quick Look's video
  fullscreen (#37).
- `src/window.rs` `set_background_appearance`: `WindowBackgroundAppearance::AcrylicBackdrop` (see
  gpui-pre below) sets `DWMWA_SYSTEMBACKDROP_TYPE` to `DWMSBT_TRANSIENTWINDOW` (3), through the
  same `dwm_set_window_composition_attribute` as Mica and Mica Alt, so it needs the same Windows 11
  build (22621) and does nothing before it. Arke's "Acrylic" background material.
- GPU after the last window (`src/platform.rs` `release_gpu_if_idle`, `GpuWanted`, `LetGo`,
  `Returning`, `Presence`, `release_gpu_when_idle`, `prepare_gpu`, `last_renderer_gone`,
  `FirstFrameAfterRelease`, `frame_presented`, `VSyncStop`, `power_setting` (which
  `power_saving_status` now reads through), the `WindowsPlatformState` fields
  `pending_devices`, `attach_pending`, `vsync_stop`, `gpu_memory_released`, `presence`,
  `presence_watched` and `display_notification` with its `is_windowed` and `detach_gpu` (moved
  there from `WindowsPlatform`), `WindowsPlatform::vsync_wake`, `new`, `run`, `attach_gpu`,
  `detach_gpu`, `begin_vsync_thread`, `open_window`, `drop`, `WindowsPlatformInner::watch_presence`,
  `presence_changed` and `handle_session_change`, the `WM_GPUI_RELEASE_GPU` and
  `WM_WTSSESSION_CHANGE` arms of `handle_msg`, the `WM_GPUI_RELEASE_GPU` and
  `WM_GPUI_CLOSE_ONE_WINDOW` arms of `handle_gpui_events`, and `handle_power_broadcast`;
  `src/directx_renderer.rs` `LIVE_RENDERERS`, `live_renderers`, `DirectXRenderer::new`, `present`
  and `drop`; `src/events.rs` `WM_GPUI_RELEASE_GPU`; `src/ui_activity.rs` `message_name`;
  `src/gpui_windows.rs` exports; `src/directx_devices.rs` `DirectXDevices::release_idle_memory`;
  `Cargo.toml` the `Win32_System_RemoteDesktop` feature). Direct3D 11 destroys released objects only when the
  immediate context is flushed, and with no window left nothing draws, so upstream kept the
  closed windows' swap chain buffers, atlas textures and instance buffers, plus the driver's
  internal buffers, until the next window drew (Arke stays running in the tray), and kept the
  device itself, with the graphics driver's threads, timers and memory pools, for as long as the
  app ran (#966: on one NVIDIA driver its timer and semaphore handles kept growing).
  - When no window is left: the last window's close message and its renderer dropped, whichever
    comes last (a closed window's renderer goes with the last reference to the window, held by a
    task that runs after the message; `LIVE_RENDERERS` counts them, and the last one's `Drop`
    posts `WM_GPUI_RELEASE_GPU`). No timer: an earlier version waited two seconds instead.
  - If the app said it needs no GPU until it asks for a window (`release_gpu_when_idle`, any
    thread; Arke calls it once the last window closed and no file operation runs) and the user is
    away (`Presence`: the session locked, the display off, or the system going to sleep; a dimmed
    display counts as on), the platform calls `ClearState` and `Flush` and lets go of the devices
    and vsync (`detach_gpu`) but stays windowed (`attach_pending`), so `open_window` and
    `graphical_environment` work as before. Whichever of these comes last lets them go: the
    app's request, the last window and renderer gone, or the user going away. Making the devices
    again is what a window opened from the background waits for (on an x64 build under ARM
    emulation about 95 ms, so 88 ms to 190–220 ms), so while the user is present they stay.
  - The lock comes from `WTSRegisterSessionNotification` and the display from
    `RegisterPowerSettingNotification(GUID_CONSOLE_DISPLAY_STATE)` on the platform window, both
    registered the first time the app makes the request (`watch_presence`), so an app that never
    does registers nothing; Windows sends the display's state at once, and the session counts as
    unlocked until it says otherwise. Sleep and resume come from the suspend-resume notification
    GPUI already registers (`on_system_wake`), handled in the same `handle_power_broadcast`, and
    the display's value is read with the battery saver's (`power_setting`).
  - When the user is back (no lock, display on, resumed), devices that were let go start being
    made again at once on a thread of their own (`GpuWanted::user_back`, `PendingDevices`), so the
    next window finds them ready; if the user leaves again first, those go too. A window asked
    for while away starts them then (`prepare_gpu`, any thread), else they are made on the UI
    thread. The next window takes them in `finish_attach`. A failure to make them again is tried
    again as after a device lost rather than ending the app. Any window opening undoes the
    request (`GpuWanted::not_idle`), as does `prepare_gpu`.
  - Otherwise the devices stay, and only `ClearState`, `Flush` and `IDXGIDevice3::Trim` give back
    the memory, once per time no window is open (`gpu_memory_released`). `ClearState` is safe
    with no window: a new window's renderer sets its rasterizer state when it is made and binds
    everything else every frame.
  - Each vsync thread gets a wake event of its own (`WindowsPlatform::vsync_wake`): a thread
    stopped as the devices go resets and waits on its event until it sees the stop, and could
    otherwise take or clear the wake-up of the thread started for the next window.
  - The same detector tells the app: `on_user_presence(callback)` (any thread; one callback) runs
    on the platform's thread as the user goes away (`Some(why)`) and comes back (`None`), from
    `presence_changed`, so the app can let other things go while the user is away without a
    detector of its own (Arke closes the menu host processes, #2157).
  - The log says why and how long letting go took (`user away (…), … GPU devices let go`, or
    `GPU memory released`), when they were made ahead (`user back: making the GPU devices again`,
    `a window is asked for: …`), how long the UI thread waited for them and what they were made
    from (`GPU devices back for a window`), and when the first frame after them was presented
    (`first frame after the GPU devices came back`; one relaxed atomic load per present
    otherwise).

  Tests: `releasing_idle_memory_keeps_the_device`, `letting_the_gpu_go_follows_the_app`,
  `away_while_locked_dark_or_asleep`; Arke's side in `crates/app/src/tests/idle.rs`.
  Worth offering upstream. (#658, #966)
- Live resizing (`src/directx_renderer.rs` `resize`, `apply_pending_resize`, `resize_buffers`,
  `render_to_image`; `src/events.rs` `handle_size_change`, `handle_timer_msg`; `src/window.rs`
  `draw`). While a window edge is dragged, Windows sends a `WM_SIZE` for every pointer move,
  often several per frame with a fast mouse, and upstream resized the swap chain
  (`ResizeBuffers`, which reallocates the back buffers) in each one. `WM_SIZE` now only notes the
  size, and `draw` resizes the swap chain to the last one noted before it draws, so a frame costs
  one resize however many sizes came before it; a failed resize invalidates the devices from
  there, as it did from `WM_SIZE`. A cheaper `WM_SIZE` also lets the size loop's queue empty
  sooner, which is when it dispatches `WM_PAINT`. And the size and move loop's timer (about
  64 Hz) no longer draws a window the vsync thread ticks: that window's `WM_PAINT` comes once per
  vblank anyway, so the timer added a second render out of step with the display while the edge
  moved. It still runs the queued tasks, and draws an idle window as before. Worth offering
  upstream. (#1340)
- A minimized window's swap chain given back (`src/window.rs` `release_minimized_surface`,
  `SurfaceRelease`, `WindowsWindowState::surface_release`; `src/directx_renderer.rs`
  `release_surface`; `src/events.rs` `handle_size_msg`; `src/gpui_windows.rs` export). A
  minimized window draws nothing, but upstream keeps its swap chain at the window's size: 12
  bytes per window pixel for the 3 buffers, plus 4 for the depth buffer if its last frame had an
  opaque rectangle, about 50 to 65 MB for a 2560x1600 window, counted as the process's private
  bytes on GPUs that share system memory. `release_minimized_surface(hwnd)` (UI thread) does
  nothing unless the window is minimized; then it shrinks the swap chain to one pixel through
  the same `resize_buffers` every resize uses (the depth buffer goes with it) and flushes the
  immediate context, since Direct3D destroys the old buffers only on a flush and a minimized
  window presents nothing (the app calls it after taking its images out of the atlases, so the
  same flush destroys the atlas textures they emptied). A failure invalidates the devices, as a failed resize before a frame
  does, and they are made again at one pixel. The `WM_SIZE` that restores the window then notes
  its size for the next frame even though the size didn't change, and marks that frame forced
  (`force_render_pending`), so it is drawn in full rather than presenting a scene whose images
  the app may have let go meanwhile. Once per release (`SurfaceRelease`); minimizing alone changes
  nothing, so a plain restore costs what it did. Arke calls it for each window when the system
  is short of memory (`crates/app/src/low_memory.rs`). Test:
  `a_minimized_window_gives_its_swap_chain_back_once_until_restored`.
- What the UI thread is busy with (`src/ui_activity.rs`, new; `src/window.rs` and
  `src/platform.rs` `window_procedure`, `src/platform.rs` `translate_accelerator`,
  `run_foreground_task` and `run_marked`, `src/window.rs` `begin_modal_drag` and the
  `IDropTarget` methods of `WindowsDragDropHandler`; `src/gpui_windows.rs` exports): the UI
  thread marks each window message, key press the message loop translates, foreground task (by
  where it was spawned) and OLE call to a drop target as it starts it, and marks itself idle as
  it returns; `ui_activity` reads the mark from any thread, and `message_name` names a message.
  Starting work is three atomic stores, a release fence and a `GetTickCount64` (a single-writer
  seqlock; no lock, read-modify-write or system call), ending it one store and the tick count. Marks don't nest: work inside a modal loop replaces the outer mark and its end
  marks the thread idle, since a thread pumping messages is answering; Windows' modal drag loop
  marks it idle as it starts. Arke logs work that kept the thread over half a second
  (`crates/app/src/ui_stall.rs`).
- Tasks in a message loop of a task (`src/dispatcher.rs` `run_tasks_in_nested_loop` and
  `set_main_dispatcher`; `src/platform.rs` `window_procedure`; `src/gpui_windows.rs` export).
  While a foreground task runs, the wake-up message for the next ones counts as posted, so a task
  that handles messages itself (Windows' drag loop, and what it calls) kept every other task
  waiting until it was done. A task that waits that way calls `run_tasks_in_nested_loop` first,
  which posts the message again. Arke's progress card for files downloaded at a drop needs it.
  (#1433)
- `src/window.rs` `comes_back_maximized` (and a test): `window_bounds` of a minimized window that
  was maximized is `Maximized`. Upstream said `Windowed`, so Arke, which saves it as it changes,
  opened that window at its restored size after a shutdown, a crash or Task Manager ended it.
- `src/direct_write.rs` `DirectWriteState::picked_faces`, `font_drawing` and `same_font_file` (and a
  test): a glyph is drawn with the font its id is from. Upstream remembers the font of a face
  DirectWrite picked itself by the face's address, without holding the face: once it was let go, a
  face of another font could be made at that address and its text was drawn as unrelated
  characters. It also finds that font by name, which can lead to another file of the same name.
  The faces are now held, and a face from another file is drawn with itself.
- `src/directx_renderer.rs`, `src/util.rs`: the tests import the standard `test` attribute, which
  `gpui::test` hid, so the crate's tests build (`cargo test -p gpui-pre-windows --lib`).
- `src/events.rs` `handle_keydown_msg`, `src/window.rs` `WindowsWindowState::last_key_down_repeated`
  and `PlatformWindow::last_key_down_repeated`: every `WM_KEYDOWN` and `WM_SYSKEYDOWN` notes
  whether it repeats a held key (bit 30 of `lparam`; never `VK_PACKET`) before any key is dropped.
  A key an input method takes (`VK_PROCESSKEY`) gives no key event, only text after it, so
  nothing told that text a held Space from a press (#1801).
- `src/events.rs` `note_key_up`, `src/window.rs` `WindowsWindowState::text_is_alt_code` and
  `PlatformWindow::text_is_alt_code`: whether Alt was the last key let go, with no key pressed
  since. The character that comes then is the one Alt and the number pad's keys make. Programs that
  send Alt+Left as the pad's 4 make one too, and Arke beeped at a name nobody typed (#2719).
- Input method placement (`src/events.rs` `handle_ime_request`, `ime_caret_bounds`,
  `ime_caret_point`, `ime_physical_rect`, `client_rect_to_screen`, `ime_composition_form`,
  `ime_candidate_form`, `update_ime_position`, `update_ime_enabled`; `src/window.rs`
  `update_ime_position`, `WindowsWindowState::ime_field`). Upstream tells an input method where
  the text is only when a composition starts (`WM_IME_STARTCOMPOSITION`), and tells it nothing
  when the field can't answer then. The bridge Windows runs between IMM32 windows and the
  input methods built on Text Services (Microsoft Pinyin, WeChat's) asks first with
  `WM_IME_REQUEST`, which upstream left to `DefWindowProc`: `IMR_QUERYCHARPOSITION` is now
  answered with the character's place on the screen, its line height and the field's rectangle
  (screen coordinates), and `IMR_COMPOSITIONWINDOW` and `IMR_CANDIDATEWINDOW` with the forms set
  at the start of a composition. A field that can't place its caret gives its own bounds instead
  of nothing. Without an answer the candidate window went to a corner of the screen, or with
  WeChat's input method didn't show (#2140). A text field taking the keyboard also gets the
  window's input context back when the window has none (`ImmGetContext`, asked only when the
  field changes), whatever the state kept here says (D#2075). The caret's point math is one
  function for both places that set it. Test: `ime_positions_are_physical_pixels`. Worth
  offering upstream.
- A composition stays with its field (`src/events.rs` `cancel_composition`, `changes_field`,
  `update_ime_enabled`, `handle_ime_composition_inner`; patch `0063-composition-keeps-its-field`).
  When another field of the window takes the keyboard, what the input method was composing is
  given up; upstream left it going, so the input method took the new field's first keys. Empty
  text from an input method also changes nothing in a field with no composition; it replaced the
  selection, so Escape in Arke's rename box emptied the name. Test:
  `empty_text_changes_only_a_composition`. Worth offering upstream.
- A reader that waits for the UI thread (`src/ui_activity.rs` `wait_for_busy`, `READER_PARKED`
  and the wake in `begin`; `src/gpui_windows.rs` export; patch `0041-ui-activity-wait`). Arke's
  stall log used to read the mark four times a second for as long as the process ran, window
  or not. `wait_for_busy` blocks the reader (`WaitOnAddress` on the mark) until the UI thread is
  busy or a timeout passes. The UI thread pays a load of one flag per piece of work, and a
  `WakeByAddressSingle` only for the first piece of work after the reader began to wait. The
  ordering is on the reader's side: it publishes the flag and calls `FlushProcessWriteBuffers`
  before it compares the mark, so the mark's writes need no fence of their own. `WaitOnAddress`
  takes `Option<u32>` here, where `None` is no wait at all: forever is `Some(INFINITE)`.
- `when_devices_ready` (`src/directx_devices.rs` `AHEAD`, `when_devices_ready`,
  `devices_ahead_started`, `devices_ahead_ready`, `ReadyOnDrop`, in `PendingDevices::start`;
  `src/gpui_windows.rs` export; patch `0042-devices-ready`). Runs a closure once the devices made
  ahead exist, or when they couldn't be made, or at once when none are being made ahead (the
  headless start, a test platform); returns whether it waits. Arke's startup reads of its
  settings and folder views wait for the devices and no longer (`crates/app/src/startup_wait.rs`),
  where they waited a fixed 60 ms.
- Rendering on WARP for measuring (`src/directx_devices.rs` `get_adapter`, `warp_adapter`; patch
  `0043-render-on-warp`). **Development aid, not a setting**: with the environment variable
  `ARKE_RENDER_WARP` set (to anything), the device is made on Windows' software renderer
  (`IDXGIFactory4::EnumWarpAdapter`, then the same `get_device`) instead of the first adapter that
  works; if WARP can't be used the normal adapter loop follows. Nothing else changes: shader
  cache, DirectComposition and device loss run as before. Notes for a run:
  - `adapter_luid` becomes WARP's, so the video host shares its textures on WARP too (expect it
    slower; note it separately).
  - If DirectComposition can't be made on the WARP device, set `GPUI_DISABLE_DIRECT_COMPOSITION`
    as well.
  - What to look at: private bytes and working set (idle, scrolling a large folder, a photo
    wall), the driver DLLs and threads and handles loaded (the problem report's Resources line
    and `listdlls`), the frame interval (`ARKE_FRAME_LOG`, `--bench scroll`, whose CI table now
    has the 90th percentile interval) and the first frame (`--bench startup`).
  - The log says `Using WARP (ARKE_RENDER_WARP is set)` when it applies.
- Atlas pages for images apart from glyphs (`src/directx_atlas.rs` `is_dedicated_size`,
  `DirectXAtlasTextures::allocate` and `push_texture`, `DirectXAtlasTexture::dedicated`,
  `is_image`, `byte_size`, `remove_where`, `texture_bytes`; `src/directx_renderer.rs`
  `DirectXGlobalElements::new` (sampler) and `draw_range_with_texture`): zed-industries/zed#67659,
  merged upstream; drop this once upstream has it. Upstream packed every tile of a kind into the
  same pages, at least 1024 px each: images shared theirs with color glyphs (emoji), so an emoji
  kept a page of dropped thumbnails, and a big picture's page took small tiles after it that kept
  the page when the picture was dropped. Now image tiles go on pages of their own (still shared
  between images, file icons included), a tile over 512 px on a side gets a texture of exactly its
  size that goes with it, a packed page takes at most 16,384 tiles (the
  allocator's ids would repeat after that), and zero or oversized tiles are refused. The sampler
  clamps instead of wrapping, and slot 0 is unbound after each sprite batch, since a view left
  bound holds a texture the atlas let go. `texture_bytes` says what a texture takes. Tests:
  `test_oversized_tiles_use_dedicated_exact_size_textures`,
  `test_tiny_tile_churn_does_not_overlap_live_tile`, and Arke's
  `dropping_every_image_frees_its_page_but_not_the_glyph_page`.
- Waitable swap chains with two buffers (`src/directx_renderer.rs` `SwapChainMode`,
  `DirectXRenderer::frame_latency`, `present`, `resize_buffers`, `drop`, `DirectXResources::new`,
  `create_swap_chain_for_composition`, `create_swap_chain`, `TopBorderVisual::new`;
  `src/frame_gate.rs` `LatencyObject`, `FrameLatency`, `FullSwapChain`, `VSyncWake::wait`,
  `WakeReason::SwapChainRoom`; `src/platform.rs` `TrackedWindow::frame_latency`, `open_window`,
  `begin_vsync_thread`). Upstream made every window's swap chain with three buffers and the
  default maximum frame latency (three frames), and presented whenever the window drew: when the
  GPU fell behind (software rendering, integrated graphics at 4K) frames queued up and what the
  user did showed up to three frames late. Now a window's swap chain has a frame latency waitable
  object (`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`) and a maximum latency of one
  frame, and the vsync thread, which already decides which windows to tick, ticks a window only
  when its swap chain has room for a frame; it never blocks the UI thread. A window whose swap
  chain is full is left for a later tick, or, when no other window ticks, the thread sleeps on
  that swap chain's object along with its wake and draws the window as soon as there is room,
  without waiting for another vblank. Room taken is held until a frame is presented (a tick in
  which GPUI draws nothing keeps it), since each wait takes room that only a shown frame gives
  back. With at most one frame queued, the swap chain has two buffers instead of three: 4 bytes
  less per window pixel (about 16 MB for a 2560x1600 window, 33 MB at 4K; the depth buffer entry
  above counts three). `ResizeBuffers` takes the same count and flags from `SwapChainMode` (it
  fails with other flags). The 1-pixel top border swap chain stays as upstream makes it.
  **`ARKE_SWAP_CHAIN_LEGACY`** (set to anything) makes the swap chains as before, three buffers
  and no waitable object, for measuring the two against each other; a development aid, not a
  setting (the log says `Legacy swap chains (ARKE_SWAP_CHAIN_LEGACY is set)`). Measure both with
  `--bench scroll` (`ARKE_FRAME_LOG`, the 90th percentile frame interval) and PresentMon
  (`MsBetweenPresents`, `DisplayLatency`, `PresentMode`), on a GPU and on WARP
  (`ARKE_RENDER_WARP`), 1080p and 4K. Tests: `swap_chain_mode_buffer_count_and_flags`,
  `waitable_swap_chain_has_room_and_resizes`, and in `frame_gate.rs`
  `room_is_held_until_a_frame_is_presented`, `a_new_swap_chain_starts_without_held_room`,
  `without_a_latency_object_a_window_always_has_room`,
  `a_full_swap_chain_wakes_the_vsync_thread_once_it_has_room`.
- `src/directx_renderer.rs` `DirectXRenderer::path_buffers`, `upload_scene_buffers`: a frame's
  paths are uploaded from gpui-pre's `PathBuffers` (see there), kept between frames.
- Closing a window (`src/close_steps.rs`, new; `src/events.rs` `handle_destroy_msg`;
  `src/window.rs` `WindowsWindowInner::release_window_resources` and the task in
  `WindowsWindow::drop`; `src/direct_manipulation.rs` `release`, `update`,
  `on_pointer_hit_test` and the drop; `src/directx_renderer.rs` `release_window_resources`,
  `drop_surface` (shared with a lost device's `handle_device_lost_impl`), `released`, `draw`,
  `apply_pending_resize`; `src/ui_activity.rs`
  the `CLOSE_` names). Upstream let go of a window's accessibility adapter, Direct Manipulation
  and renderer (composition target and visuals, swap chains) only as its state was dropped, in
  the task that destroys the window, when a window closed from its title bar was already gone;
  Direct Manipulation's viewport handler, whose callbacks go through that window, was never
  removed. `WM_DESTROY` now lets them go while the window still exists, after the app's close
  handlers: the adapter dropped, the viewport stopped, its handler removed, abandoned and the
  manager deactivated (the order Direct Manipulation expects), the renderer's composition, swap
  chains and shared textures dropped and its back buffer unbound from the shared context. A
  released renderer neither draws, resizes nor recovers from a lost device. Each step of
  `WM_DESTROY`, `DestroyWindow` and the final drop is marked as its own work for the stall log
  (`window close: renderer`), and `WM_DESTROY` logs the steps' times in one line. Closing Arke's
  last window froze it, in that task, with nothing in the log to say where (#1409). Tests:
  `close_steps.rs`, `a_released_renderer_neither_resizes_nor_draws`.
- `src/window.rs` `LastPlacement` (and `calculate_window_bounds`): a window that is gone answers
  with the placement it was last read with. A window closed from its title bar is destroyed
  before the app hears that it is no longer the active one, and asked for its bounds then,
  upstream answered with an empty rectangle, which Arke saved as the window's place (#1754).
  Test: `a_destroyed_window_keeps_its_last_placement`.

## accesskit_windows 0.34.0

AccessKit's Windows adapter (MIT OR Apache-2.0), which gpui-pre-windows uses, unchanged except
for (its `CHANGELOG.md` is left out):

- `src/node.rs` `NodeWrapper::accelerator_key` and `access_key`, in the `properties!` list: a
  node's `keyboard_shortcut` and `access_key` are given to UI Automation as `AcceleratorKey` and
  `AccessKey`. The adapter left both out, so a menu item's key ("Alt+Enter") and access key
  ("R") never reached a screen reader, which reads them (or not) as it does for Windows' own
  menus. Worth offering upstream. (#795)
- `src/adapter.rs` `AdapterChangeHandler::node_added`: a node with the role `Tooltip` that appears
  raises `UIA_ToolTipOpenedEventId`, as Windows' own tooltips do. Screen readers read a tooltip on
  that event, if they are set to; without it none of Arke's were ever read (#2694). Worth offering
  upstream.
- `src/util.rs` `client_top_left` returns an error (UI Automation's "element not available") when
  the window is gone, and its callers in `node.rs` and `text.rs` pass it on; `src/adapter.rs`
  `QueuedEvents::raise` drops an event that can't be raised. All of them panicked, and a panic in a
  COM method ends the process: a screen reader or another program asking about a window just closed
  ended Arke (#1810). Worth offering upstream. Test: `src/tests/simple.rs`
  `a_closed_window_is_an_error`, run with `cargo test` in that folder.

Not kept by `cargo xtask gpui-patches`: compare the copy with the crates.io package of the same
version by hand.

## xim-ctext 0.3.0

The COMPOUND_TEXT decoder (MIT) of zed-xim, gpui-pre-linux's X11 input method client, unchanged
except for:

- `src/lib.rs` `compound_text_to_utf8`: a whole decoder (ASCII and ISO 8859-1 by default, the
  96-character sets of ISO 8859, GB 2312, JIS X 0208 and KS C 5601 in either half, UTF-8
  segments, extended segments in a named encoding such as `big5-0`, direction sequences) that
  turns what it can't read into U+FFFD and never fails; plain UTF-8 without escapes is still read
  as UTF-8. It read a single UTF-8 or JIS X 0208 segment and failed on the rest, and zed-xim
  panics when it fails: ibus-x11 writes text through Xlib, which under zh_TW writes Chinese as a
  `big5-0` extended segment and under other locales as GB 2312, and Latin-1 letters as bare
  bytes, so typing Chinese (or é) with ibus on X11 ended Arke. Tests in the same file, from what
  Xlib writes. Upstream: xim-ctext 0.5 decodes the ISO 2022 sets but not extended segments
  (Riey/xim-rs#64 adds them), and zed-xim still asks for 0.3 and panics on an error
  (zed-industries/xim-rs#4 returns it instead). Drop this copy once zed-xim takes a version with
  both. Not kept by `cargo xtask gpui-patches`: compare the copy with the crates.io package of
  the same version by hand.

## nucleo-matcher 0.3.1

The matcher of nucleo (MPL-2.0), unchanged except for:

- `src/exact.rs` `Matcher::substring_match_non_ascii`: the search for a substring in a haystack
  with a non-ASCII char stopped one place short, so a substring that ends the haystack was never
  found: `.png` didn't match `4_🌷_x.png`, and `72_娜维娅！_x.png` was listed under "similar results"
  (only the names with pinyin or ASCII readings were saved by their spellings). The last place the
  substring can start is now searched too. (#1648)
- `src/exact.rs` `Matcher::substring_match_ascii`: a needle with two or more chars before its first
  letter (`1080p`) was looked for byte by byte, case and all, and not at the very end of the
  haystack, so it missed `1080P.mkv`. Every needle that doesn't start with a letter now goes by its
  first char, as one with a single such char did. (#1364)

Offer both upstream; drop this copy once a release has them. Only `src`, `Cargo.toml`, `LICENSE` and
`README.md` are kept. Not kept by `cargo xtask gpui-patches`: compare the copy with the crates.io
package by hand.

## gpui-pre 0.3.14

Zed's GPUI (Apache-2.0), unchanged except for:

- One copy of the picture decoders (`src/platform.rs` `decode_image`), called by gpui-pre-windows
  `src/clipboard.rs` `convert_to_png`. That called `image::load_from_memory_with_format`, which is
  `#[inline(always)]` and generic underneath, so gpui-pre-windows held a second WebP, JPEG, TIFF,
  PNG and GIF decoder. It also writes its PNG with `PngEncoder` instead of `write_to`, which
  brought in the encoder of every format. Worth offering upstream.
- Atlas pages for images apart from glyphs (`src/platform.rs` `PlatformAtlas::remove_where` and
  `texture_bytes`, `AtlasBackend::insert`'s `is_image` and `texture_bytes`, `AtlasState`
  `remove_where` and `texture_bytes`, `HeadlessAtlasBackend`; test
  `remove_where_evicts_matching_entries`): the trait half of zed-industries/zed#67659, merged
  upstream; the atlases that use it are under gpui-pre-windows and gpui-pre-wgpu. The rest of
  that PR (per-window image eviction with fixed byte budgets, `App::drop_image` queued for windows
  being updated, the image viewer) is not taken. Drop this once upstream has it.
- The accessibility tree's debug copy only when asked for (`src/window/a11y/debug.rs`
  `A11yDebug::enabled`, `set_enabled`, `capture`, `capture_node_info`; `src/window/a11y.rs`
  `A11y::set_debug_tree`; `src/window.rs` `Window::set_a11y_debug_tree`; test
  `a11y_debug_tree_is_kept_only_when_asked`). Upstream cloned the whole `TreeUpdate` into
  `A11yDebug` at the end of every frame an assistive technology was connected, in release builds
  too, and formatted the time with chrono, only so `Window::debug_a11y_tree_json` could print
  it. Any UI Automation client counts as connected, not only screen readers: some input
  methods, clipboard tools and password managers are. The copy is now kept only while
  `set_a11y_debug_tree(true)`; the test platform turns it on when a test connects a screen reader
  (`TestAppContext::simulate_window_a11y_activation`, see the test platform below), so Arke's
  tests read the tree as before.
- `src/scene.rs` `PathBuffers` (test `path_buffers_refill_like_new_vectors` in
  `src/path_winding.rs`): a frame's path paints, curves and tiles in vectors a renderer keeps
  between frames, filled with `PaintedPath::append_to`. Both renderers made three new vectors
  for every frame that had a path (gpui-pre-windows `upload_scene_buffers`, gpui-pre-wgpu
  `write_path_tiles`, which now use it).
- `src/platform.rs` `WindowParams::maximized`, set in `src/window.rs` `Window::new` when the options say
  `WindowBounds::Maximized`: tells the platform to show the window maximized from the start (see
  `WindowsWindow::new` under gpui-pre-windows). Other platforms ignore it. (#244)
- `src/svg_renderer.rs` `FontDatabase`, `face_in_database`: the system fonts SVG text is laid
  out with stay references to their files, which fontdb maps only while a face is read. Upstream
  read each one used whole into the heap (up to 64 MB, never given back) so a font replaced on
  disk could not change under a document; a map is file-backed memory Windows takes back without
  writing it out. Test: `system_font_files_are_not_read_into_the_heap`.
- `src/svg_renderer.rs` `SvgRenderer::render_parsed_part`, `MAX_SVG_SIDE`: draws one rectangle of a
  parsed SVG at an exact size in device pixels (the transform is shifted instead of the whole
  picture drawn), so a zoomed-in drawing is sharp by its visible part and not bound by the picture's
  size; `MAX_SVG_SIDE` is the 8192 the renderer already capped a picture at, now exported.
  `render_parsed` and the part share `image_of`.
- `src/text_system/line_layout.rs` `LineLayout::split_at` (and a test in `line.rs`): from
  zed-industries/zed#67281, with the right-to-left glyph runs in gpui-pre-windows. It assumed
  glyph byte indices ascend, but a right-to-left run is in visual order, so splitting such a
  line could overflow; it now tests each glyph's index. (#277)
- Wrapped right-to-left text (`src/text_system/line_layout.rs`
  `LineLayout::is_visually_reordered`, `wrap_reordered`, and
  `LineLayoutCache::layout_wrapped_line`): zed-industries/zed#67197, still
  open upstream. With the glyph runs above in visual order, `compute_wrap_boundaries` cut a
  right-to-left paragraph where its glyphs crossed the wrap width from the left, so a two-line
  name in the icons view had its end on the first line, fragments on the second and text out
  of its tile. A line whose glyphs shaping reordered is now broken in reading order (the same
  break opportunities, measured from the glyph advances), each line keeps the visual order its
  glyphs have in the whole line, and the lines are laid end to end so `paint_line` draws them
  unchanged; it doesn't shape again. Left-to-right text keeps the old path. Chosen over
  zed-industries/zed#67098, which does the same for every wrapped line (left-to-right too, with
  a sort and a new layout each time) and conflicts with upstream; #67197 applies on top of
  #67281 as is. Arke's additions: a line that fits is left alone before its glyphs are looked
  at, so text that doesn't wrap costs nothing more, and the whitespace a wrapped line ends with
  takes no room, since the fitting doesn't count it (otherwise a centered first line could
  overflow its tile by a space); the PR's tests, which come along, expect that. Hit testing of
  wrapped right-to-left rows (`index_for_position`, `position_for_index`) is unchanged, as in
  the PR; #67098 also covers it. Drop this once upstream has a fix. (#277)
- `src/text_system/line_wrapper.rs` `directional_affix` (used by `truncate_line` and
  `truncate_wrapped_line`): the truncation affix gets a right-to-left mark (U+200F, no width)
  on its far side when it cuts right-to-left text, so the `…` of a long Arabic, Hebrew or
  Persian name sits at the name's reading end (its left) instead of next to its first word
  (a neutral character at the end of a left-to-right line goes right). Only when the letter
  it follows (precedes, truncating from the start) is right to left and the removed text has
  no left-to-right letter next to it; left-to-right text gets the affix unchanged, and the
  check only runs on text that is being truncated. Right-to-left letters are found by their
  Unicode blocks (`letter_is_right_to_left`), close to the bidi classes R and AL. Tests:
  `the_affix_takes_the_direction_of_the_text_it_cuts`, and gpui-pre-windows
  `wrapped_rtl_names_fill_their_lines_and_end_with_the_ellipsis` (DirectWrite with Segoe UI: a
  long Arabic and a long Hebrew name in a medium icon's tile fill both lines, stay inside it,
  start on the first line and end with the ellipsis at the left). Worth offering upstream.
  (#277)
- `src/text_system/line_wrapper.rs` `trim_before_affix` (used by `truncate_line` and
  `truncate_wrapped_line`): a text cut at its end drops the spaces and punctuation before the
  affix (`foo-bar` is not `foo-…`), but not when that is all that is left: `-Attack` cut right
  after its dash is `-…`, not a lone `…`. Test: `a_name_cut_after_its_dash_keeps_the_dash`
  (arke-app). Worth offering upstream. (#1345)
- `src/text_system/line_wrapper.rs` `truncate_wrapped_line`: when a wrap moves text onto the last
  allowed line, that carried text is never visited by the last-line branch, so the cut point was
  reset to the wrap point and the line came out empty (`[가…` with an empty second line). The
  furthest cut that fits with the affix is now found in the carried text at the wrap (once per
  wrap, widths from the cache). Test:
  `test_multiline_truncation_keeps_fitting_text_carried_onto_last_line`. Worth offering
  upstream. (#2296)
- `Cargo.toml` `image` features: only `bmp`, `gif`, `jpeg`, `png`, `rayon`, `tiff` and `webp`.
  Upstream also enables `dds`, `exr`, `ff`, `hdr`, `ico`, `pnm`, `qoi` and `tga`, which compiled
  decoders (`exr` and `qoi` with their own crates) that Arke never reaches: its thumbnails,
  previews and backdrop are offered for the extensions of the formats in the workspace `image`
  entry, and GPUI's Windows clipboard yields PNG, JPEG, GIF, SVG or BMP. `ico` is enabled by that workspace entry instead;
  the variants GPUI names (`image::ImageFormat::Pnm`, `Ico`) exist without their feature, a
  decode of a format left out just returns an error. The lock file still lists `exr` and `qoi`:
  the macOS crates ask for them, and the lock covers every target.
- `src/platform.rs` `Platform::drag_threshold` (default method, 2 px per axis), `src/app.rs`
  `App::drag_threshold`, `src/elements/div.rs` (the check that turns a press into a drag) and
  `src/platform/test/platform.rs`, `src/app/test_context.rs` (`TestAppContext::set_drag_threshold`):
  how far the pointer must move before `on_drag` starts is asked of the platform, per axis (a
  rectangle centered on the press, like Windows' `SM_CXDRAG`/`SM_CYDRAG`), instead of the fixed 2 px
  radius. Other platforms keep 2 px. Arke's own thresholds (marquee, right-button drag) use the same
  value. Worth offering upstream.
- `src/elements/div.rs` `InteractiveElement::on_focused_bounds` (`Interactivity::focused_bounds_listener`,
  called in `Interactivity::prepaint`): a listener given the element's bounds each time it is
  prepainted while it has the focus. Arke's Settings scroll the control Tab moved to into view with
  it (`crates/ui/src/keynav.rs`); upstream has no way to learn where an implicitly focusable element
  is. (#322)
- `src/elements/div.rs` `a11y_click_listeners` and the accessibility block of `Interactivity::paint`:
  an assistive technology's Click on an element with click listeners runs them, as Enter on the
  focused element does (`ClickEvent::Keyboard`). Upstream, Click falls back to a synthetic mouse
  click at the element's position: a button scrolled out of view (the sidebar's "Add network
  location…" in a short window, a Settings button below the fold) couldn't be pressed with a
  screen reader, and the click could land on whatever was drawn there instead. Elements that
  handle Click themselves (`on_a11y_action`) are left alone. (#322)
- `src/elements/div.rs` `StatefulInteractiveElement::a11y_key` and `a11y_parent` (applied in the
  accessibility block of `Interactivity::prepaint`) and `src/window/a11y.rs` `A11yNodeBuilder`
  `name_current`, `move_current_under` and `apply_moves` (run in `finalize`): an element's node
  can be put under a node named earlier in the frame instead of its nearest ancestor's, like
  `aria-owns`. Arke's sidebar draws its folder tree as a flat list of rows, so every row was a
  sibling of the others under the tree, and NVDA, which counts a tree item's level from the tree
  items above it rather than reading its level, read every folder as "level 1". Each row now goes
  under its parent folder's row (`crates/ui/src/a11y.rs` `a11y_tree_row`), with no change to
  layout. (#322)
- `src/elements/div.rs` `StatefulInteractiveElement::a11y_focus_override` (applied in the
  accessibility block of `Interactivity::prepaint`) and `src/window/a11y.rs`
  `A11y::set_focus_override` (used in `A11yNodeBuilder::finalize`): an element can be reported
  as the focused node wherever the keyboard focus is, while something in the window has it. It
  wins over `aria_active_descendant` and shows in the debug tree as the active descendant. Quick
  Look keeps the keys in the file list (the arrows move its cursor and the card follows), so a
  screen reader kept reading the list item under it and never the preview. (#795)
- `src/elements/div.rs` `StatefulInteractiveElement::aria_access_key` (`AriaProperties::access_key`,
  written in `write_a11y_info`): an element's access key, as `aria_keyshortcuts` gives its
  keyboard shortcut. A menu item's underlined letter reaches UI Automation's `AccessKey` (with the
  copy of accesskit_windows below). (#795)
- `src/window.rs` `draw_roots` and `src/window/a11y.rs` `A11y::set_root_bounds`: the root node
  (the window) has the window's client area as its bounds; it had none, so UI Automation was
  given an empty rectangle for it. NVDA's "read status bar" looks at the bottom-left corner of
  the window's rectangle. (#795)
- `src/platform.rs` `PlatformTextSystem::set_locale` (default: unsupported, returns `false`) and
  `src/text_system.rs` `TextSystem::set_locale`: the app sets the locale text is laid out in, which
  picks locale-specific glyphs and fallback fonts (Han characters in Traditional or Simplified
  Chinese, Japanese or Korean shapes). Upstream always uses the user's locale, so an app whose UI
  language differs from it can't get its language's glyphs without naming fallback fonts. On a
  change, cached line layouts are dropped (the font generation `add_fonts` also bumps) and the
  line wrappers' char width caches are emptied (the pool's entries stay, since handles out of it
  put their cache back under the same key). Arke calls it with `win::text_locale` when the UI
  language is applied (`crates/app/src/lib.rs` `apply_language`).
- `src/direct_write.rs` `DirectWriteState::symbol_fallback` (`generate_symbol_fallback`,
  `needs_symbol_fallback`, used by `set_locale` and `layout_line_without_separators`): when the
  layout locale is not Chinese, Japanese or Korean, text is laid out with a font fallback that
  takes CJK punctuation and full-width forms (U+3000-303F, U+FE30-FE4F, U+FF00-FFEF) from the
  CJK UI fonts first and everything else from the system's fallback. With the system's alone,
  an English UI on an English system drew `（）：` as boxes. Built once per locale change; text the
  font covers never reaches the fallback. Test: `symbol_fallback_is_for_non_cjk_locales_only`.
  Worth offering upstream. (#2249)
- `src/elements/surface.rs` `SurfaceSource::SharedTexture`, `SharedTexture` and `surface` (now
  also on Windows), `src/scene.rs` `PaintSurface::texture` and `src/window.rs`
  `Window::paint_shared_texture` (all Windows only): the `surface` element draws a frame of a
  ring of Direct3D 11 textures another process shares through NT handles (BGRA, keyed mutex),
  fitted like an image (`ObjectFit::Contain` letterboxes it). Upstream's surface takes only a
  CoreVideo buffer (macOS). The ring has an id of its own, so textures opened for one ring are
  never used for a later one that reuses a handle value. Which texture holds the frame is an
  atomic (`SharedTexture::current`) read when the scene is presented, not when it is painted, and
  `Window::request_present` (new) presents the last drawn scene again on the next frame without
  rendering any view (`needs_present`, as after a draw, and the platform's frame source woken as
  for a next-frame callback): a video's new frame costs a present, not a render of the window's
  views. gpui-pre-windows draws it (see there). Arke plays Quick Look's videos with it (#37).
- `src/app.rs` `App::hide_cursor_until_mouse_moves`: the platform's own call (GPUI uses it while
  typing), for the app. Quick Look's video in fullscreen hides the pointer with its controls
  (#37).
- `src/platform.rs` `WindowBackgroundAppearance::AcrylicBackdrop`: a third Windows 11 backdrop
  beside `MicaBackdrop` and `MicaAltBackdrop`, applied by gpui-pre-windows (see there). Other
  platforms compare against `Blurred` only, so they treat it like any other non-blurred
  appearance.
- `src/platform.rs` `PlatformWindow::show_deferred` (no-op by default) and `src/window.rs`
  `Window::new`: right after `a11y_init` the platform window is asked to show a window it kept
  hidden until then (gpui-pre-windows does, see there), and only after that are its activation,
  visibility and maximized or fullscreen state read and applied, so they are the shown window's.
- `src/window.rs` `Window::new`: the window's size and scale are read once it is shown too. Showing
  it can change its size, and the resize callback is only set later: a window that opened behind
  another kept the smaller layout until it was clicked. (#1756)
- `src/window.rs` `Window::new` (`on_input`): input Windows still delivers to a window that was
  just closed (the release of the middle click that closed its last tab) is dropped with a debug
  line instead of logged as an error. (#1283)
- `src/window.rs` `Window::dispatch_event` (`last_input_modality`): a drag from another program
  entering, moving over or dropping on the window counts as mouse input, as a mouse move does.
  Without it a drop right after typing hovered nothing and landed nowhere.
- `src/platform.rs` `PlatformWindow::place_popup` (no-op by default) and `src/window.rs`
  `Window::place_popup`: places an anchored popup again, at a new size, with a `geometry`, the
  part of the window the options place (gpui-pre-linux does on Wayland, see there). Arke's
  menus draw a shadow around their panel and only learn their size once laid out; on Wayland a
  client can't place its own windows, so the compositor places them from these options.
- `src/window.rs` the frame callback in `Window::new`: a window that closes itself while drawing
  (a menu once it has faded out) ends that frame there. Upstream went on to schedule the next
  frame for a window that was gone and logged an error each time a menu closed on Wayland.

The test platform, which only builds with the `test-support` feature:

- `src/platform/test/window.rs`: `TestWindow` keeps the accessibility callbacks `a11y_init` is
  given (upstream it ignores them, so a test window never builds an accessibility tree), and adds
  `simulate_a11y_activation`, `simulate_a11y_deactivation` and `simulate_a11y_action`.
- `src/app/test_context.rs`: `TestAppContext::simulate_window_a11y_activation` and
  `simulate_window_a11y_action`, and `VisualTestContext::simulate_a11y_activation` and
  `simulate_a11y_action`, which run until parked. `simulate_window_a11y_activation` also asks the
  window to keep its tree for `debug_a11y_tree_json` (`Window::set_a11y_debug_tree`).

- `src/platform/test/window.rs` and `src/app/test_context.rs`: `start_window_move` counts instead
  of panicking, and `TestWindow::window_moves`, `TestAppContext::window_moves` and
  `VisualTestContext::window_moves` read the count.

With them, tests read what a screen reader is given through `Window::debug_a11y_tree_json`
(`crates/app/src/tests/a11y_tree.rs`, #322).

- `src/gestures.rs` `advance_gesture_clock` (test support only) and `now`: the touch recognizer
  reads its own clock, which a test can hold still and move by hand, so a flick's release velocity
  and glide don't depend on how busy the machine is. Without a test moving it, it is the real time.
- `src/app.rs` `App::set_activation_token` and `src/platform.rs` `Platform::set_activation_token`
  (a no-op by default): hands the platform an activation token another process passed on, for
  the next window opened or activated to take focus with (see gpui-pre-linux).
- Dragging files out to other programs (`src/interactive.rs` `FileDragActions`,
  `FileDragOutcome`; `src/platform.rs` `PlatformWindow::start_file_drag_out`, no drag by default;
  `src/window.rs` `Window::start_file_drag_out`): starts the system's drag and keeps the app's
  own drag aside, so it comes back when the system's drag returns over the window.
- Shared video frames on Linux and FreeBSD (`src/elements/surface.rs` `SurfaceSource::SharedFrames`,
  `SharedFrames`, `FrameSource`, `Nv12Frame`, `YCbCrMatrix`, and `surface` there too;
  `src/scene.rs` `PaintSurface::frames`; `src/window.rs` `Window::paint_shared_frames`): the
  `surface` element draws the current frame of a ring of NV12 pictures another process shares,
  fitted like an image. The renderer reads it through `FrameSource::read` when it draws, not when
  the scene is painted, so as with `SharedTexture` a new frame costs `Window::request_present`,
  not a render of the views; a frame's serial says whether it is new. gpui-pre-wgpu draws it (see
  there). Arke plays Quick Look's videos on Linux with it (#37); Windows and macOS are unchanged.
- `src/window.rs` `Window::dispatch_event`: a file drag from another program entering, moving
  over or dropping on the window sets the last input to the mouse. Such a drag sends no mouse
  moves of the window's own, so after a key press the keyboard stayed the last input, under which
  no hitbox counts as hovered, and a drop right after typing landed nowhere.
- `src/window.rs` `Window::dispatch_event`: releasing a mouse button sets the last input to the
  mouse, as pressing it does. A key that went down in between (a remapping tool that keeps sending
  one) made the keyboard the last input, under which no hitbox counts as hovered, and the click
  was lost. Worth offering upstream.
- `src/window.rs` `Window::dispatch_event` (`MouseExited`): the pointer's last position is put
  outside the window when it leaves with no button held. Upstream kept it, so what it had jumped
  off from (a button near the window's edge) stayed hovered, with its tooltip, until something
  else drew the window after a move or a resize, and a tooltip due a moment later still came up.
  Worth offering upstream.
- `src/window.rs` `Window::key_event_is_held` (`dispatch_key_event` sets it from
  `KeyDownEvent::is_held` for the length of the press's dispatch): the handler of an action can't
  see the key event, so it couldn't tell a repeat of a held key from a press (#1801).
- `src/window.rs` `Window::last_key_down_repeated` and `src/platform.rs`
  `PlatformWindow::last_key_down_repeated` (default `false`; gpui-pre-windows answers it): the
  same for the text an input method hands over in place of a key event. The test window answers
  what `TestWindow::set_key_down_repeated` set, and `VisualTestContext::simulate_input_method_text`
  hands text to the input handler.
- `src/window.rs` `Window::text_is_alt_code` and `src/platform.rs`
  `PlatformWindow::text_is_alt_code` (default `false`; gpui-pre-windows answers it): text made by
  letting go of Alt after keys of the number pad (#2719). In tests,
  `VisualTestContext::simulate_alt_code_text` hands such text over.
- `src/window.rs` `Window::draw` and `take_unpainted_focused_input_handler`: a text field that
  still has the focus but registered no input handler on a frame (it wasn't painted on it)
  keeps the handler it had. Upstream left the platform with none for that frame, and Windows
  turned the input method off, committing what it was composing as plain letters, then on again
  with the next frame (D#2075). Focus anywhere else drops the handler as before. Test:
  `src/input.rs` `a_focused_field_not_painted_keeps_its_input_handler`. Worth offering upstream.

- `src/gestures.rs` `TouchGestureRecognizer::offer_moving_touch` (`src/window.rs`
  `dispatch_touch_event`): a touch is offered as a `TouchDragEvent` a second time, when it first
  moves past the slop and before it becomes a pan. Upstream offers it only when the finger goes
  down, before it is known which way it moves; a list takes the way it doesn't scroll (#2409).
- `src/interactive.rs` `ScrollDelta::pixel_delta_by_page` (used by `src/elements/div.rs` and
  `src/elements/list.rs`): a mouse wheel set in Windows to scroll one screen at a time sends
  `u32::MAX` lines a notch, which upstream takes as that many lines, so a notch jumped to the end.
  It is a page of what is scrolled, less a line (#2660). Worth offering upstream.
- `src/window.rs` `Window::is_touch_scroll`: whether the scroll being dispatched is a finger's on a
  touch screen. Its events look like a precision touchpad's, whose sideways swipe goes back or
  forward in Arke (#2409).

- `src/window.rs` `Window::set_min_size` and `src/platform.rs` `PlatformWindow::set_min_size`
  (nothing by default; gpui-pre-windows keeps the size in a `Cell` and answers
  `WM_GETMINMAXINFO` with it): the smallest size follows the interface's scale, which is read
  after the first window opened and can change later (#480). Worth offering upstream.

The `examples`, `tests` and `benches` folders and their
`Cargo.toml` entries are left out. Offered upstream; drop this copy once a gpui-pre has it.
