// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The command line: the flags `arke.exe` reads, and the folder argument as the shell
//! passes it. `lib.rs` has the usage.

use std::path::PathBuf;

use crate::bench::BenchMode;
use crate::instance::{NEW_WINDOW_ARG, PLACE_ARG, Page};
use crate::{platform, text_input, update};

/// What `--bench` asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BenchArg {
    /// Opens a window and measures it (`bench.rs`)
    Window(BenchMode),
    /// `--bench index`: headless index benchmark, no window (`bench_index.rs`)
    Index,
    /// `--bench list`: headless list-and-sort of 100,000 items (`bench_list.rs`)
    List,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "One bool per command line flag"
)]
pub(crate) struct Args {
    pub(crate) path: Option<PathBuf>,
    pub(crate) bench: Option<BenchArg>,
    pub(crate) bench_out: Option<PathBuf>,
    pub(crate) resident: bool,
    pub(crate) quit: bool,
    /// Stay in the background without opening a window (used for autostart at Windows sign-in)
    pub(crate) background: bool,
    /// Open a page instead of a folder (`--home`, or the folder handler got Home / the Recycle Bin)
    pub(crate) page: Option<Page>,
    /// Undo the folder handler registration, then exit
    pub(crate) restore_explorer: bool,
    /// A window of its own, not a tab in the window used last (`--new-window`)
    pub(crate) new_window: bool,
    /// The path is a place Arke wrote itself ([`PLACE_ARG`]): not routed as a folder argument
    pub(crate) own_place: bool,
    /// Search the whole computer for this text in the window that opens (`--search <text>`)
    pub(crate) search: Option<String>,
    /// Started by COM for the folder verbs (`-Embedding`, `platform/windows/folder_com.rs`): like
    /// `--background`, and when another Arke is resident, pass the calls on to it
    pub(crate) embedding: bool,
    /// Started by the installer (`--from-setup`, or an update's `--after-update 0`): starts again
    /// through the desktop shell (#414)
    pub(crate) from_setup: bool,
}

/// `arke --version`: prints the version (and commit) and exits, starting nothing else. What the
/// packaging tests run to see that the program starts on a system.
pub(crate) const VERSION_ARG: &str = "--version";

/// What [`VERSION_ARG`] does: `arke 0.12.2 (1a2b3c4d)`.
pub(crate) fn print_version() -> std::process::ExitCode {
    // A GUI program has no console of its own: write to the one it was started from.
    crate::bench_index::console::attach();
    crate::bench_index::console::stdout(&version_line(
        crate::build_info::VERSION,
        crate::build_info::COMMIT,
    ));
    std::process::ExitCode::SUCCESS
}

fn version_line(version: &str, commit: &str) -> String {
    if commit.is_empty() {
        format!("arke {version}\n")
    } else {
        format!("arke {version} ({commit})\n")
    }
}

pub(crate) fn parse_args() -> Args {
    parse_args_from(std::env::args_os().skip(1))
}

/// The command line as text, for reading flags (`--indexd`, `--uninstall`, `--api`, the update
/// hand-off). `std::env::args` panics on an argument that isn't valid Unicode, such as a folder
/// whose name has a lone surrogate; here such an argument keeps U+FFFD in its place. The folder
/// argument itself is read as an `OsString` ([`parse_args`]).
pub(crate) fn text_args() -> Vec<String> {
    text_args_from(std::env::args_os())
}

fn text_args_from(it: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    it.map(|arg| arg.to_string_lossy().into_owned()).collect()
}

pub(crate) fn parse_args_from(mut it: impl Iterator<Item = std::ffi::OsString>) -> Args {
    let mut args = Args {
        path: None,
        bench: None,
        bench_out: None,
        resident: true,
        quit: false,
        background: false,
        page: None,
        restore_explorer: false,
        new_window: false,
        own_place: false,
        search: None,
        embedding: false,
        from_setup: false,
    };
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--bench") => {
                args.bench = Some(match it.next().as_ref().and_then(|s| s.to_str()) {
                    Some("index") => BenchArg::Index,
                    Some("list") => BenchArg::List,
                    Some("scroll") => BenchArg::Window(BenchMode::Scroll),
                    Some("scroll-grid") => BenchArg::Window(BenchMode::ScrollGrid),
                    _ => BenchArg::Window(BenchMode::Startup),
                });
            }
            Some("--bench-out") => args.bench_out = it.next().map(PathBuf::from),
            Some("--no-resident") => args.resident = false,
            Some("--quit") => args.quit = true,
            Some("--background") => args.background = true,
            // Win+E's registration (platform/windows/folder_handler.rs). It used to open Home; now
            // Win+E starts like Arke itself, last tabs included (#73). The name stays: it is in the
            // registry.
            Some("--home") => {}
            Some("--restore-explorer") => args.restore_explorer = true,
            Some(NEW_WINDOW_ARG) => args.new_window = true,
            Some(PLACE_ARG) => {
                if let Some(place) = it.next() {
                    args.path = Some(arke_core::site::canonical(PathBuf::from(place)));
                    args.own_place = true;
                }
            }
            // Text to search for; a missing or empty one is ignored.
            Some("--search") => {
                args.search = it
                    .next()
                    .and_then(|text| text.into_string().ok())
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty());
            }
            // Started again without RedirectionGuard (`platform/src/windows/redirection_guard.rs`):
            // nothing to do.
            Some(platform::sys::RELAUNCHED_ARG) => {}
            Some(platform::sys::FROM_SETUP_ARG) => args.from_setup = true,
            // Just updated: the old process's pid follows (already waited for at the start of
            // app_main); 0 from the installer, which started this copy.
            Some(update::AFTER_UPDATE_ARG) => {
                if it.next().is_some_and(|pid| pid == "0") {
                    args.from_setup = true;
                }
                update::mark_just_updated();
            }
            Some(flag) if platform::takeover::is_server_start_arg(flag) => args.embedding = true,
            // An empty argument (`arke.exe ""`, a shortcut with an empty %1) names no folder.
            _ if arg.is_empty() => {}
            _ => args.path = Some(path_arg(&arg)),
        }
    }
    // Updated in the background with no window open: the next window opens where the settings
    // say, as after any background start; there were no tabs to bring back.
    if args.background {
        update::start_handled();
    }
    args
}

/// A folder argument as the shell passes it. The registered command is `"arke.exe" "%1"`, and for a
/// drive root `%1` ends in a backslash (`"C:\"`), which the command line rules read as an escaped
/// quote: the argument arrives as `C:"`, with whatever came after it on the line (PowerShell's
/// `Start-Process` leaves a space there). No path has a quote in it, so it goes with the rest, and
/// the backslash comes back.
#[cfg(windows)]
pub(crate) fn path_arg(arg: &std::ffi::OsStr) -> PathBuf {
    let mut units: Vec<u16> = platform::sys::os_str_to_wide(arg);
    if let Some(quote) = units.iter().position(|&u| u == u16::from(b'"')) {
        units.truncate(quote);
        if units.last() != Some(&u16::from(b'\\')) {
            units.push(u16::from(b'\\'));
        }
    }
    PathBuf::from(platform::sys::os_string_from_wide(&units))
}

/// A folder argument: other systems pass arguments whole, with no quoting rules to undo, and its
/// bytes stay as they are. On Linux a launcher may pass a `file://` URI (a desktop entry's `%U`,
/// as when Arke opens folders): its path.
#[cfg(not(windows))]
fn path_arg(arg: &std::ffi::OsStr) -> PathBuf {
    // The desktop entry's `%U` hands over `file://` URIs.
    #[cfg(target_os = "linux")]
    if let Some(path) = arg
        .to_str()
        .and_then(arke_platform::linux::uri::path_of_uri)
    {
        return path;
    }
    PathBuf::from(arg)
}

impl Args {
    /// The window benchmark to run, if any.
    pub(crate) const fn window_bench(&self) -> Option<BenchMode> {
        match self.bench {
            Some(BenchArg::Window(mode)) => Some(mode),
            _ => None,
        }
    }
}

/// The text input's edit menu in the words of Arke's own menus (`menu.*`).
pub(crate) fn edit_label(command: text_input::EditCommand) -> gpui::SharedString {
    use rust_i18n::t;
    use text_input::EditCommand;
    match command {
        EditCommand::Undo => t!("menu.undo"),
        EditCommand::Cut => t!("menu.cut"),
        EditCommand::Copy => t!("menu.copy"),
        EditCommand::Paste => t!("menu.paste"),
        EditCommand::Delete => t!("menu.delete"),
        EditCommand::SelectAll => t!("menu.select_all"),
    }
    .into_owned()
    .into()
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        parse_args_from(args.iter().map(std::ffi::OsString::from))
    }

    /// A folder whose name has a lone surrogate (valid on NTFS, not valid Unicode) no longer
    /// panics at startup: the flags are still read, the folder keeps its exact name.
    #[cfg(windows)]
    #[test]
    fn a_folder_name_that_isnt_unicode_doesnt_stop_startup() {
        let mut wide: Vec<u16> = r"C:\a".encode_utf16().collect();
        wide.push(0xD800);
        let folder = crate::platform::sys::os_string_from_wide(&wide);
        let flags = text_args_from(["arke.exe".into(), "--api".into(), folder.clone()].into_iter());
        assert_eq!(flags[1], "--api");
        assert_eq!(flags[2], "C:\\a\u{FFFD}");
        let args = parse_args_from([folder].into_iter());
        let kept: Vec<u16> = crate::platform::sys::os_str_to_wide(args.path.unwrap().as_os_str());
        assert_eq!(kept, wide, "the folder argument is read as it is");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_shells_drive_root_argument_gets_its_backslash_back() {
        // `"arke.exe" "C:\"` arrives as `C:"`.
        assert_eq!(parse(&["C:\""]).path, Some(PathBuf::from(r"C:\")));
        // From PowerShell's `Start-Process`, which ends the line with a space.
        assert_eq!(parse(&["C:\" "]).path, Some(PathBuf::from(r"C:\")));
        assert_eq!(
            parse(&[r#"D:\my docs""#]).path,
            Some(PathBuf::from(r"D:\my docs\"))
        );
        assert_eq!(
            parse(&[r"D:\my docs"]).path,
            Some(PathBuf::from(r"D:\my docs"))
        );
        assert_eq!(parse(&[r"C:\"]).path, Some(PathBuf::from(r"C:\")));
    }

    /// The copy started again without RedirectionGuard reads its arguments like the first one.
    #[test]
    fn the_relaunch_marker_is_not_a_path() {
        use crate::platform::sys::RELAUNCHED_ARG;
        let args = parse(&[RELAUNCHED_ARG]);
        assert!(args.path.is_none() && args.page.is_none() && !args.new_window);
        let args = parse(&[RELAUNCHED_ARG, r"D:\work", "--new-window"]);
        assert_eq!(args.path, Some(PathBuf::from(r"D:\work")));
        assert!(args.new_window);
    }

    /// #414: an Arke the installer started knows it, from `--from-setup` or an update's pid 0; one
    /// the old Arke started after updating itself (its pid) doesn't.
    #[test]
    fn a_start_by_the_installer_is_told() {
        use crate::platform::sys::FROM_SETUP_ARG;
        for setup in [
            &[FROM_SETUP_ARG][..],
            &["--after-update", "0"],
            &[FROM_SETUP_ARG, "--background"],
        ] {
            let args = parse(setup);
            assert!(args.from_setup && args.path.is_none(), "{setup:?}");
        }
        assert!(!parse(&["--after-update", "4242"]).from_setup);
        assert!(!parse(&["--background"]).from_setup);
        assert!(!parse(&[]).from_setup);
    }

    #[test]
    fn the_version_line_names_the_commit_when_known() {
        assert_eq!(
            version_line("0.12.2", "1a2b3c4d"),
            "arke 0.12.2 (1a2b3c4d)\n"
        );
        assert_eq!(version_line("0.13.0-rc.1", ""), "arke 0.13.0-rc.1\n");
    }

    #[test]
    fn home_and_restore_flags_are_not_paths() {
        let args = parse(&["--home"]);
        assert!(args.page.is_none() && args.path.is_none() && !args.restore_explorer);
        let args = parse(&["--restore-explorer"]);
        assert!(args.restore_explorer && args.path.is_none() && args.page.is_none());
    }

    #[test]
    fn search_takes_the_text_after_it() {
        assert_eq!(
            parse(&["--search", "tax return"]).search.as_deref(),
            Some("tax return")
        );
        let args = parse(&["--search", "  notes ", r"C:\work"]);
        assert_eq!(args.search.as_deref(), Some("notes"));
        assert_eq!(args.path, Some(PathBuf::from(r"C:\work")));
        assert_eq!(parse(&["--search"]).search, None);
        assert_eq!(parse(&["--search", " "]).search, None);
        assert_eq!(parse(&[r"C:\work"]).search, None);
    }

    #[test]
    fn new_window_is_a_flag_not_a_path() {
        let args = parse(&["--new-window", r"C:\work"]);
        assert!(args.new_window);
        assert_eq!(args.path, Some(PathBuf::from(r"C:\work")));
        assert!(!parse(&[r"C:\work"]).new_window);
    }

    #[test]
    fn an_empty_argument_names_no_folder() {
        assert_eq!(parse(&[""]).path, None);
        assert_eq!(
            parse(&["", r"C:\work"]).path,
            Some(PathBuf::from(r"C:\work"))
        );
    }

    #[test]
    fn bench_index_runs_without_a_window_bench() {
        let args = parse(&["--bench", "index", "--bench-out", r"C:\out.txt"]);
        assert_eq!(args.bench, Some(BenchArg::Index));
        assert_eq!(args.window_bench(), None);
        assert_eq!(args.bench_out, Some(PathBuf::from(r"C:\out.txt")));
        assert_eq!(args.path, None);
    }

    #[test]
    fn bench_list_takes_a_folder_and_no_window() {
        let args = parse(&[r"C:\big", "--bench", "list"]);
        assert_eq!(args.bench, Some(BenchArg::List));
        assert_eq!(args.window_bench(), None);
        assert_eq!(args.path, Some(PathBuf::from(r"C:\big")));
    }

    #[test]
    fn window_benches_still_parse() {
        let args = parse(&[r"C:\big", "--bench", "scroll"]);
        assert_eq!(args.window_bench(), Some(BenchMode::Scroll));
        assert_eq!(args.path, Some(PathBuf::from(r"C:\big")));
        assert_eq!(parse(&["--bench"]).window_bench(), Some(BenchMode::Startup));
    }
}
