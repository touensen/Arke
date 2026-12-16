//! The parts of a problem report that describe the PC, so a reporter isn't asked again: how Arke
//! is installed and where (the path masked), its memory, the Windows version in full, the
//! libraries in Arke's process that other companies made, the latest crash's module, the context
//! menu extensions that held a menu up, how the monitors and the window are scaled, the security
//! software, and the drives.
//!
//! - Read only while the report is prepared (the card opened, an option changed, Refresh), on the
//!   report's background thread; never in the background or on a timer. The platform layer reads
//!   (`platform::sys::report_security`, `report_drives`, `report_edition`, `report_modules`,
//!   `report_display`); this module only words it. What GPUI says of the window is read on the UI
//!   thread first ([`ShownWindow`]). The crash and the menu trouble come from the log's lines, so
//!   they are left out with the log.
//! - Masking follows the report's: the exe's folder names are always `***` but for well-known
//!   ones (`arke_core::scrub::mask_name`), with its root as a variable (`%ProgramFiles%`,
//!   `%LOCALAPPDATA%`) or only its drive; volume labels are `***` while "Hide file and folder
//!   names" is on. Product and driver names stay: they name software, not the user. The whole
//!   report is scrubbed afterwards as before.
//! - The lines are English like the rest of the report body; only the headings are translated.

use std::fmt::Write as _;

use arke_core::format::format_size_base;
use arke_core::scrub;

use crate::platform::types::{
    DisplayReport, DriveKind, DriveReport, LoadedModule, ProductState, SecurityReport,
    WindowsEdition,
};
use crate::update::PackageManager;

/// The kind of folder the running exe is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExePlace {
    /// Program Files (64-bit, or the 32-bit one).
    ProgramFiles,
    /// `%LOCALAPPDATA%`, where a per-user install, winget and the like put programs.
    LocalAppData,
    /// Anywhere else.
    Other,
}

impl ExePlace {
    /// How the report names it.
    const fn name(self) -> &'static str {
        match self {
            Self::ProgramFiles => "Program Files",
            Self::LocalAppData => "LocalAppData",
            Self::Other => "other",
        }
    }
}

/// The roots that make an [`ExePlace`], the variable each is shown as, and where it is on this PC
/// (`None` when the variable isn't set).
fn exe_roots() -> Vec<(ExePlace, &'static str, Option<String>)> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    vec![
        (
            ExePlace::ProgramFiles,
            "%ProgramFiles%",
            var("ProgramW6432"),
        ),
        (
            ExePlace::ProgramFiles,
            "%ProgramFiles%",
            var("ProgramFiles"),
        ),
        (
            ExePlace::ProgramFiles,
            "%ProgramFiles(x86)%",
            var("ProgramFiles(x86)"),
        ),
        (
            ExePlace::LocalAppData,
            "%LOCALAPPDATA%",
            var("LOCALAPPDATA"),
        ),
    ]
}

/// The names of `rest` (`\Programs\Arke\arke.exe`), each masked by [`scrub::mask_name`].
fn mask_names(rest: &str) -> String {
    rest.split('\\')
        .map(scrub::mask_name)
        .collect::<Vec<_>>()
        .join("\\")
}

/// Where `exe` is, and its path as the report shows it: the root as its variable (or only the
/// drive, or `\\<server>`), every name below masked. Text only, so it works on any system.
pub(super) fn exe_place(
    exe: &str,
    roots: &[(ExePlace, &'static str, Option<String>)],
) -> (ExePlace, String) {
    let path = exe.replace('/', "\\");
    let path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    };
    for (place, token, root) in roots {
        let Some(root) = root.as_deref() else {
            continue;
        };
        let root = root.replace('/', "\\");
        let root = root.trim_end_matches('\\');
        if root.len() < 3 {
            continue;
        }
        if path
            .get(..root.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(root))
            && let Some(rest) = path.get(root.len()..)
            && rest.starts_with('\\')
        {
            return (*place, format!("{token}{}", mask_names(rest)));
        }
    }
    let (root, rest) = if path.as_bytes().get(1) == Some(&b':') {
        (
            path.get(..2).unwrap_or_default().to_ascii_uppercase(),
            path.get(2..).unwrap_or_default(),
        )
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        // The server is hidden; the share and below are masked like any name.
        (
            format!(r"\\{}", scrub::SERVER),
            unc.find('\\')
                .and_then(|at| unc.get(at..))
                .unwrap_or_default(),
        )
    } else {
        (String::new(), path.as_str())
    };
    (ExePlace::Other, format!("{root}{}", mask_names(rest)))
}

/// How this copy was installed, from what owns the exe: a package manager, the installer (for
/// all users when it put Arke in Program Files), or nobody (a plain exe); and whether it keeps
/// its files next to it (portable).
pub(super) fn install_method(
    manager: Option<PackageManager>,
    setup: bool,
    portable: bool,
    place: ExePlace,
) -> String {
    let method = match manager {
        Some(manager) => manager.name(),
        None if setup && place == ExePlace::ProgramFiles => "installer, all users",
        None if setup => "installer, this user",
        None if portable => return "portable".to_owned(),
        None => "plain exe",
    };
    if portable {
        format!("{method}, portable")
    } else {
        method.to_owned()
    }
}

/// The install line of the Environment section.
fn install_line() -> String {
    let exe = std::env::current_exe()
        .map_or_else(|_| String::new(), |exe| exe.to_string_lossy().into_owned());
    let (place, path) = exe_place(&exe, &exe_roots());
    format!(
        "- Install: {} ({}: {path})\n",
        install_method(
            crate::update::package_manager(),
            crate::update::installed_by_setup(),
            crate::platform::paths::portable_dir().is_some(),
            place,
        ),
        place.name()
    )
}

/// The memory line of the Environment section, from (peak working set, working set, peak
/// commit, commit) in bytes.
pub(super) fn memory_line(memory: Option<(u64, u64, u64, u64)>) -> String {
    let size = |bytes| format_size_base(bytes, false);
    memory.map_or_else(
        || "- Memory: unknown\n".to_owned(),
        |(peak_working_set, working_set, peak_commit, commit)| {
            format!(
                "- Memory: working set {} (peak {}), commit {} (peak {})\n",
                size(working_set),
                size(peak_working_set),
                size(commit),
                size(peak_commit)
            )
        },
    )
}

/// A window as GPUI draws it, read on the UI thread when the report is prepared (the report's own
/// thread can't ask GPUI).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShownWindow {
    /// The size GPUI lays the window out in (logical pixels).
    pub(super) viewport: (f32, f32),
    /// The scale it multiplies that by to draw.
    pub(super) scale: f32,
}

/// The Windows version line of the Environment section.
pub(super) fn edition_line(edition: Option<&WindowsEdition>) -> String {
    let Some(edition) = edition else {
        return String::new();
    };
    let release = edition
        .release
        .as_deref()
        .map_or_else(String::new, |release| format!(" {release}"));
    let revision = edition
        .revision
        .map_or_else(String::new, |revision| format!(".{revision}"));
    format!(
        "- Windows version: {}{release}, build {}{revision}\n",
        edition.product, edition.build
    )
}

/// Libraries named in the report, at most; the rest are counted.
const MODULES_SHOWN: usize = 40;

/// The line about the libraries other companies made that Arke has loaded.
pub(super) fn modules_line(modules: &[LoadedModule]) -> String {
    const LABEL: &str = "- Libraries from other companies in Arke:";
    if modules.is_empty() {
        return format!("{LABEL} none\n");
    }
    let mut listed: Vec<String> = modules
        .iter()
        .take(MODULES_SHOWN)
        .map(|module| {
            let publisher = module.publisher.as_deref().unwrap_or("publisher unknown");
            format!("{} ({publisher})", module.name)
        })
        .collect();
    if modules.len() > MODULES_SHOWN {
        listed.push(format!("+{} more", modules.len() - MODULES_SHOWN));
    }
    format!("{LABEL} {}\n", listed.join(", "))
}

/// The line about the latest crash in `log`: the module it was in, by file name alone (the crash
/// record has its folder), and the exception code and thread.
pub(super) fn crash_line(log: &str) -> String {
    const HEAD: &str = "[crash] exception ";
    let Some(line) = log.lines().rev().find(|line| line.starts_with(HEAD)) else {
        return "- Last crash: none in the log\n".to_owned();
    };
    let code = line[HEAD.len()..].split(' ').next().unwrap_or("?");
    let module = line.split_once(" in module ").map_or("?", |(_, rest)| {
        rest.split_once(" (thread ").map_or(rest, |(m, _)| m)
    });
    let module = module.rsplit('\\').next().unwrap_or(module);
    let thread = line
        .split_once(" (thread ")
        .and_then(|(_, rest)| rest.split_once(')'))
        .map_or("?", |(thread, _)| thread);
    format!("- Last crash: {module} (exception {code}, thread {thread})\n")
}

/// `n` of `what`: "1 host", "2 hosts".
fn counted(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The line about the context menu extensions `log` says held a menu up or ended the host: how
/// many reads were stuck (and the libraries on the stack of the host's thread then, most often
/// first), hosts stopped for not answering, hosts that ended during a command. The lines are
/// those `shell_host.rs` logs.
pub(super) fn menu_trouble_line(log: &str) -> String {
    const LABEL: &str = "- Context menu extensions:";
    let (mut stuck, mut stopped, mut ended) = (0, 0, 0);
    let mut on_stack: Vec<(&str, usize)> = Vec::new();
    for line in log.lines() {
        if let Some((_, rest)) = line.split_once("menu host: a menu still not read after ") {
            stuck += 1;
            let modules = rest.split_once("; on its stack: ").map_or("", |(_, m)| m);
            for module in modules.split(", ").map(str::trim).filter(|m| !m.is_empty()) {
                match on_stack.iter_mut().find(|(name, _)| *name == module) {
                    Some((_, times)) => *times += 1,
                    None => on_stack.push((module, 1)),
                }
            }
        } else if line.contains("menu host: no menu ") && line.contains("; stopped") {
            stopped += 1;
        } else if line.contains("menu host: ended during a command") {
            ended += 1;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if stuck > 0 {
        on_stack.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
        let mut part = counted(stuck, "stuck read");
        if !on_stack.is_empty() {
            let modules: Vec<String> = on_stack
                .iter()
                .map(|(name, times)| format!("{name} {times}x"))
                .collect();
            part = format!("{part} (on the stack: {})", modules.join(", "));
        }
        parts.push(part);
    }
    if stopped > 0 {
        parts.push(format!(
            "{} stopped after a timeout",
            counted(stopped, "host")
        ));
    }
    if ended > 0 {
        parts.push(format!("{} ended during a command", counted(ended, "host")));
    }
    if parts.is_empty() {
        return format!("{LABEL} no stuck or crashed reads in the log\n");
    }
    format!("{LABEL} {}\n", parts.join(", "))
}

/// The monitors, scaling and the window's sizes: the size Windows gives the window and the size
/// GPUI draws it at, which differ when the picture is drawn small and stretched (#994).
pub(super) fn display_lines(display: &DisplayReport, shown: Option<ShownWindow>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if !display.monitors.is_empty() {
        let monitors: Vec<String> = display
            .monitors
            .iter()
            .map(|m| {
                let main = if m.primary { " (main)" } else { "" };
                format!("{}x{} at {}%{main}", m.size.0, m.size.1, m.scale)
            })
            .collect();
        let _ = writeln!(out, "- Monitors: {}", monitors.join(", "));
    }
    let process = display.awareness;
    let window_awareness = display.window.as_ref().map(|w| w.awareness);
    match (process, window_awareness) {
        (Some(process), Some(window)) => {
            let _ = writeln!(out, "- Scaling: process {process}, window {window}");
        }
        (Some(process), None) => {
            let _ = writeln!(out, "- Scaling: process {process}");
        }
        _ => {}
    }
    let drawn = shown.map(|s| {
        let size = (
            (s.viewport.0 * s.scale).round() as u32,
            (s.viewport.1 * s.scale).round() as u32,
        );
        let laid_out = format!(
            "{:.0}x{:.0} at scale {}",
            s.viewport.0, s.viewport.1, s.scale
        );
        (size, laid_out)
    });
    match (&display.window, drawn) {
        (Some(window), Some((size, laid_out))) => {
            let _ = write!(
                out,
                "- Window: {}x{} px at {}%, drawn at {}x{} px ({laid_out})",
                window.size.0, window.size.1, window.scale, size.0, size.1
            );
            if window.size != size {
                out.push_str("; the sizes differ, so Windows stretches the picture");
            }
            out.push('\n');
        }
        (Some(window), None) => {
            let _ = writeln!(
                out,
                "- Window: {}x{} px at {}%",
                window.size.0, window.size.1, window.scale
            );
        }
        (None, Some((size, laid_out))) => {
            let _ = writeln!(
                out,
                "- Window: drawn at {}x{} px ({laid_out})",
                size.0, size.1
            );
        }
        (None, None) => {}
    }
    out
}

/// The Environment section's lines about the PC and Arke's run: install, memory, the Windows
/// version, libraries from other companies, the latest crash, context menu trouble, and the
/// display. `shown` and `native` are the window as GPUI draws it and as the system knows it, read
/// on the UI thread; `log` is the log (the previous file's lines, then the current file's), left
/// out with the log itself, and so the lines taken from it. Background thread.
pub(super) fn environment_lines(
    shown: Option<ShownWindow>,
    native: Option<crate::platform::types::WindowRef>,
    log: Option<&str>,
) -> String {
    let edition = crate::platform::sys::report_edition();
    // The libraries are told on Windows only: elsewhere the system doesn't say.
    let modules = if cfg!(windows) {
        modules_line(&crate::platform::sys::report_modules())
    } else {
        String::new()
    };
    format!(
        "{}{}{}{}{}{}{}",
        install_line(),
        memory_line(crate::platform::sys::memory_use()),
        edition_line(edition.as_ref()),
        modules,
        log.map_or_else(String::new, crash_line),
        log.map_or_else(String::new, menu_trouble_line),
        display_lines(&crate::platform::sys::report_display(native), shown)
    )
}

/// How the report words a product's state.
const fn state_name(state: ProductState) -> &'static str {
    match state {
        ProductState::On => "on",
        ProductState::Off => "off",
        ProductState::Snoozed => "snoozed",
        ProductState::Expired => "expired",
        ProductState::Unknown => "state unknown",
    }
}

/// The Security software section's lines.
pub(super) fn security_lines(report: &SecurityReport) -> String {
    let antivirus = match &report.antivirus {
        None => "not reported (no security center)".to_owned(),
        Some(products) if products.is_empty() => "none".to_owned(),
        Some(products) => products
            .iter()
            .map(|p| format!("{} ({})", p.name, state_name(p.state)))
            .collect::<Vec<_>>()
            .join(", "),
    };
    let filters = if report.filters.is_empty() {
        "none".to_owned()
    } else {
        report
            .filters
            .iter()
            .map(|f| {
                if f.disabled {
                    format!("{} (disabled)", f.name)
                } else {
                    f.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!("- Antivirus: {antivirus}\n- Antivirus file system filters: {filters}\n")
}

/// The Security software section. Background thread.
pub(super) fn security_section() -> String {
    security_lines(&crate::platform::sys::report_security())
}

/// How the report names a kind of drive.
const fn kind_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => "fixed",
        DriveKind::Removable => "removable",
        DriveKind::Network => "network",
        DriveKind::Optical => "disc drive",
        DriveKind::VirtualDisk => "virtual disk (VHD)",
        DriveKind::RamDisk => "RAM disk",
        DriveKind::Unknown => "unknown",
    }
}

/// One drive's line. With `mask_names`, a label is `***`.
pub(super) fn drive_line(drive: &DriveReport, mask_names: bool) -> String {
    let mut line = format!("- {}: {}", drive.letter, kind_name(drive.kind));
    if let Some(provider) = &drive.provider {
        let _ = write!(line, " ({provider})");
    }
    if drive.locked {
        line.push_str(", BitLocker locked");
    }
    if let Some(file_system) = &drive.file_system {
        let _ = write!(line, ", {file_system}");
    }
    if drive.dev_drive {
        line.push_str(", Dev Drive");
    }
    if !drive.label.trim().is_empty() {
        if mask_names {
            let _ = write!(line, ", label {}", scrub::HIDDEN);
        } else {
            let _ = write!(line, ", label \"{}\"", drive.label.trim());
        }
    }
    if let Some((total, free)) = drive.space {
        let _ = write!(
            line,
            ", {} ({} free)",
            format_size_base(total, false),
            format_size_base(free, false)
        );
    }
    line.push('\n');
    line
}

/// The Disks section: a line per drive letter. Background thread.
pub(super) fn disks_section(mask_names: bool) -> String {
    let drives = crate::platform::sys::report_drives();
    if drives.is_empty() {
        return "- none\n".to_owned();
    }
    drives.iter().map(|d| drive_line(d, mask_names)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::types::{FilterDriver, MonitorReport, SecurityProduct, WindowDisplay};

    fn roots() -> Vec<(ExePlace, &'static str, Option<String>)> {
        vec![
            (
                ExePlace::ProgramFiles,
                "%ProgramFiles%",
                Some(r"C:\Program Files".into()),
            ),
            (
                ExePlace::ProgramFiles,
                "%ProgramFiles(x86)%",
                Some(r"C:\Program Files (x86)\".into()),
            ),
            (ExePlace::LocalAppData, "%LOCALAPPDATA%", None),
            (
                ExePlace::LocalAppData,
                "%LOCALAPPDATA%",
                Some(r"C:\Users\alice\AppData\Local".into()),
            ),
        ]
    }

    /// The root becomes its variable, and names below it are hidden unless well known.
    #[test]
    fn the_exe_path_shows_its_place_and_hides_names() {
        assert_eq!(
            exe_place(r"C:\Program Files\Arke\arke.exe", &roots()),
            (
                ExePlace::ProgramFiles,
                r"%ProgramFiles%\Arke\arke.exe".to_owned()
            )
        );
        assert_eq!(
            exe_place(r"c:\program files (x86)\My Tools\arke.exe", &roots()),
            (
                ExePlace::ProgramFiles,
                r"%ProgramFiles(x86)%\***\arke.exe".to_owned()
            )
        );
        assert_eq!(
            exe_place(
                r"C:\Users\alice\AppData\Local\Programs\Arke\arke.exe",
                &roots()
            ),
            (
                ExePlace::LocalAppData,
                r"%LOCALAPPDATA%\Programs\Arke\arke.exe".to_owned()
            )
        );
        // A verbatim prefix and forward slashes change nothing.
        assert_eq!(
            exe_place(
                r"\\?\C:/Users/alice/AppData/Local/Programs/Arke/arke.exe",
                &roots()
            )
            .0,
            ExePlace::LocalAppData
        );
    }

    /// Elsewhere only the drive stays; a server is hidden.
    #[test]
    fn an_exe_elsewhere_keeps_only_its_drive() {
        assert_eq!(
            exe_place(r"d:\Tools\alice\arke-0.13.0.exe", &roots()),
            (ExePlace::Other, r"D:\***\***\***.exe".to_owned())
        );
        assert_eq!(
            exe_place(r"C:\Users\alice\scoop\apps\arke\current\arke.exe", &roots()),
            (
                ExePlace::Other,
                r"C:\Users\***\scoop\apps\arke\current\arke.exe".to_owned()
            )
        );
        assert_eq!(
            exe_place(r"\\nas\tools\arke.exe", &roots()),
            (ExePlace::Other, r"\\<server>\***\arke.exe".to_owned())
        );
        assert_eq!(
            exe_place(r"\\?\UNC\nas\tools\arke.exe", &roots()).1,
            r"\\<server>\***\arke.exe"
        );
        // A root that merely starts the same isn't the root.
        assert_eq!(
            exe_place(r"C:\Program Files2\arke.exe", &roots()),
            (ExePlace::Other, r"C:\***\arke.exe".to_owned())
        );
    }

    #[test]
    fn the_install_method_follows_what_owns_the_exe() {
        use ExePlace::{LocalAppData, Other, ProgramFiles};
        assert_eq!(
            install_method(None, true, false, ProgramFiles),
            "installer, all users"
        );
        assert_eq!(
            install_method(None, true, false, LocalAppData),
            "installer, this user"
        );
        assert_eq!(install_method(None, false, true, Other), "portable");
        assert_eq!(install_method(None, false, false, Other), "plain exe");
        assert_eq!(
            install_method(Some(PackageManager::Scoop), false, false, Other),
            "Scoop"
        );
        assert_eq!(
            install_method(Some(PackageManager::Winget), false, true, LocalAppData),
            "winget, portable"
        );
    }

    #[test]
    fn memory_is_in_binary_units() {
        let mb = 1024 * 1024;
        assert_eq!(
            memory_line(Some((240 * mb, 182 * mb, 200 * mb, 150 * mb))),
            "- Memory: working set 182 MB (peak 240 MB), commit 150 MB (peak 200 MB)\n"
        );
        assert_eq!(memory_line(None), "- Memory: unknown\n");
    }

    #[test]
    fn security_lists_products_and_filters() {
        let report = SecurityReport {
            antivirus: Some(vec![
                SecurityProduct {
                    name: "Example Antivirus".into(),
                    state: ProductState::On,
                },
                SecurityProduct {
                    name: "Other Shield".into(),
                    state: ProductState::Snoozed,
                },
            ]),
            filters: vec![
                FilterDriver {
                    name: "ExampleFilter".into(),
                    disabled: false,
                },
                FilterDriver {
                    name: "OldFilter".into(),
                    disabled: true,
                },
            ],
        };
        assert_eq!(
            security_lines(&report),
            "- Antivirus: Example Antivirus (on), Other Shield (snoozed)\n\
             - Antivirus file system filters: ExampleFilter, OldFilter (disabled)\n"
        );
        assert_eq!(
            security_lines(&SecurityReport::default()),
            "- Antivirus: not reported (no security center)\n\
             - Antivirus file system filters: none\n"
        );
        let none = SecurityReport {
            antivirus: Some(Vec::new()),
            filters: Vec::new(),
        };
        assert!(security_lines(&none).starts_with("- Antivirus: none\n"));
    }

    /// Windows is named in full: the product, the release, the build and its revision.
    #[test]
    fn the_windows_version_is_told_in_full() {
        let edition = WindowsEdition {
            product: "Windows 11 Pro".into(),
            release: Some("26H2".into()),
            build: 26300,
            revision: Some(7019),
        };
        assert_eq!(
            edition_line(Some(&edition)),
            "- Windows version: Windows 11 Pro 26H2, build 26300.7019\n"
        );
        let older = WindowsEdition {
            product: "Windows 10 Home".into(),
            release: None,
            build: 19045,
            revision: None,
        };
        assert_eq!(
            edition_line(Some(&older)),
            "- Windows version: Windows 10 Home, build 19045\n"
        );
        assert_eq!(edition_line(None), "");
    }

    /// Libraries from other companies are listed by file name with who made them.
    #[test]
    fn other_companies_libraries_are_listed_with_their_publisher() {
        let modules = [
            LoadedModule {
                name: "graphics.dll".into(),
                publisher: Some("Example Graphics Ltd".into()),
            },
            LoadedModule {
                name: "hook.dll".into(),
                publisher: None,
            },
        ];
        assert_eq!(
            modules_line(&modules),
            "- Libraries from other companies in Arke: graphics.dll (Example Graphics Ltd), \
             hook.dll (publisher unknown)\n"
        );
        assert_eq!(
            modules_line(&[]),
            "- Libraries from other companies in Arke: none\n"
        );
    }

    /// The latest crash's module, by file name alone: no folder of the user's is named.
    #[test]
    fn the_last_crash_names_its_module_without_folders() {
        let log = "[t INFO  arke] a\n\
            [crash] exception 0xC0000005 at 0x1 in module C:\\Users\\bob\\arke.exe+0x10 (thread main)\n\
            [crash] called from arke.exe+0x2\n\
            [t INFO  arke] b\n\
            [crash] exception 0xC0000409 at 0x2 in module C:\\Program Files\\Foo\\hook.dll+0x1A2 \
            (thread ui), read of 0x0\n";
        assert_eq!(
            crash_line(log),
            "- Last crash: hook.dll+0x1A2 (exception 0xC0000409, thread ui)\n"
        );
        assert_eq!(
            crash_line("[t INFO  arke] nothing\n"),
            "- Last crash: none in the log\n"
        );
    }

    /// Menu reads that were held up, hosts stopped for it and hosts that ended during a command.
    #[test]
    fn context_menu_trouble_is_counted_from_the_log() {
        let log = "[t INFO  arke] menu host: a menu still not read after 5 s, at filling \"Open with\"; \
            on its stack: a.dll, b.dll\n\
            [t INFO  arke] menu host: a menu still not read after 6 s, at the extensions adding \
            their items; on its stack: a.dll\n\
            [t WARN  arke] menu host: no menu 5 s after it got to it; stopped\n\
            [t WARN  arke] menu host: ended during a command, exit code: 0xc0000005\n\
            [t INFO  arke] menu host: 120 ms for the menu\n";
        assert_eq!(
            menu_trouble_line(log),
            "- Context menu extensions: 2 stuck reads (on the stack: a.dll 2x, b.dll 1x), \
             1 host stopped after a timeout, 1 host ended during a command\n"
        );
        assert_eq!(
            menu_trouble_line("[t INFO  arke] x\n"),
            "- Context menu extensions: no stuck or crashed reads in the log\n"
        );
    }

    /// #994: the size Windows gives the window and the size it is drawn at are both said, so a
    /// picture drawn small and stretched shows.
    #[test]
    fn the_display_says_what_the_window_is_drawn_at() {
        let display = DisplayReport {
            monitors: vec![
                MonitorReport {
                    size: (3840, 2160),
                    scale: 200,
                    primary: true,
                },
                MonitorReport {
                    size: (1920, 1080),
                    scale: 100,
                    primary: false,
                },
            ],
            awareness: Some("per-monitor v2"),
            window: Some(WindowDisplay {
                size: (3200, 1800),
                scale: 200,
                awareness: "unaware",
            }),
        };
        let drawn = ShownWindow {
            viewport: (1600., 900.),
            scale: 1.,
        };
        assert_eq!(
            display_lines(&display, Some(drawn)),
            "- Monitors: 3840x2160 at 200% (main), 1920x1080 at 100%\n\
             - Scaling: process per-monitor v2, window unaware\n\
             - Window: 3200x1800 px at 200%, drawn at 1600x900 px (1600x900 at scale 1); the \
             sizes differ, so Windows stretches the picture\n"
        );
        let sharp = ShownWindow {
            viewport: (1600., 900.),
            scale: 2.,
        };
        assert!(
            display_lines(&display, Some(sharp))
                .ends_with("drawn at 3200x1800 px (1600x900 at scale 2)\n")
        );
        // Without what Windows says (Linux): the window alone.
        assert_eq!(
            display_lines(&DisplayReport::default(), Some(sharp)),
            "- Window: drawn at 3200x1800 px (1600x900 at scale 2)\n"
        );
        assert_eq!(display_lines(&DisplayReport::default(), None), "");
    }

    fn disk(letter: char, kind: DriveKind) -> DriveReport {
        DriveReport {
            letter,
            kind,
            file_system: None,
            label: String::new(),
            dev_drive: false,
            locked: false,
            space: None,
            provider: None,
        }
    }

    /// Labels are hidden while names are; everything else is spelled out.
    #[test]
    fn drive_lines_hide_labels_with_names() {
        let gb = 1024 * 1024 * 1024;
        let dev = DriveReport {
            file_system: Some("ReFS".into()),
            label: "Alice's projects".into(),
            dev_drive: true,
            space: Some((100 * gb, 80 * gb)),
            ..disk('D', DriveKind::Fixed)
        };
        assert_eq!(
            drive_line(&dev, true),
            "- D: fixed, ReFS, Dev Drive, label ***, 100 GB (80 GB free)\n"
        );
        assert_eq!(
            drive_line(&dev, false),
            "- D: fixed, ReFS, Dev Drive, label \"Alice's projects\", 100 GB (80 GB free)\n"
        );
        let locked = DriveReport {
            locked: true,
            ..disk('E', DriveKind::Removable)
        };
        assert_eq!(
            drive_line(&locked, true),
            "- E: removable, BitLocker locked\n"
        );
        let share = DriveReport {
            provider: Some("Microsoft Windows Network".into()),
            ..disk('Z', DriveKind::Network)
        };
        assert_eq!(
            drive_line(&share, true),
            "- Z: network (Microsoft Windows Network)\n"
        );
        let vhd = DriveReport {
            file_system: Some("NTFS".into()),
            ..disk('V', DriveKind::VirtualDisk)
        };
        assert_eq!(drive_line(&vhd, true), "- V: virtual disk (VHD), NTFS\n");
        assert_eq!(
            drive_line(&disk('G', DriveKind::Optical), true),
            "- G: disc drive\n"
        );
    }
}
