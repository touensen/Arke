// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Which Linux this is, for a bug report: the distribution's name and version from `os-release`,
//! the kernel's release, and the desktop and display protocol of the session.

use std::path::Path;

/// The distribution, kernel and session in one line, as a bug report's "system" field takes it:
/// `Ubuntu 24.04.1 LTS, kernel 6.8.0-45-generic, GNOME on Wayland`. Reads files: not on the UI
/// thread.
pub fn describe() -> String {
    let distribution = ["/etc/os-release", "/usr/lib/os-release"]
        .iter()
        .find_map(|path| std::fs::read_to_string(Path::new(path)).ok())
        .and_then(|text| pretty_name(&text));
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let session = std::env::var("XDG_SESSION_TYPE").ok().or_else(|| {
        // A session that doesn't say: by the display it gives programs.
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Some("wayland".to_owned())
        } else {
            std::env::var_os("DISPLAY").map(|_| "x11".to_owned())
        }
    });
    line(
        distribution.as_deref(),
        kernel.as_deref(),
        desktop.as_deref(),
        session.as_deref(),
    )
}

/// `PRETTY_NAME` of an `os-release` file, else `NAME` and `VERSION`; quotes and escapes taken off.
fn pretty_name(text: &str) -> Option<String> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let rest = line.trim().strip_prefix(key)?.strip_prefix('=')?;
            let unquoted = rest
                .strip_prefix('"')
                .and_then(|r| r.strip_suffix('"'))
                .or_else(|| rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')))
                .unwrap_or(rest);
            let mut out = String::with_capacity(unquoted.len());
            let mut chars = unquoted.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    out.extend(chars.next());
                } else {
                    out.push(c);
                }
            }
            let out = out.trim().to_owned();
            (!out.is_empty()).then_some(out)
        })
    };
    value("PRETTY_NAME").or_else(|| {
        let name = value("NAME")?;
        Some(match value("VERSION") {
            Some(version) => format!("{name} {version}"),
            None => name,
        })
    })
}

/// The parts that are known, joined: `Linux` alone when none is.
fn line(
    distribution: Option<&str>,
    kernel: Option<&str>,
    desktop: Option<&str>,
    session: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(distribution.unwrap_or("Linux").to_owned());
    if let Some(kernel) = kernel {
        parts.push(format!("kernel {kernel}"));
    }
    let desktop = desktop
        .map(|d| {
            d.split(':')
                .filter(|d| !d.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        })
        .filter(|d| !d.is_empty());
    let session = session.and_then(|s| match s.to_ascii_lowercase().as_str() {
        "wayland" => Some("Wayland"),
        "x11" => Some("X11"),
        _ => None,
    });
    match (desktop, session) {
        (Some(desktop), Some(session)) => parts.push(format!("{desktop} on {session}")),
        (Some(desktop), None) => parts.push(desktop),
        (None, Some(session)) => parts.push(session.to_owned()),
        (None, None) => {}
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_names_the_distribution() {
        let ubuntu = "NAME=\"Ubuntu\"\nVERSION=\"24.04.1 LTS (Noble Numbat)\"\n\
                      PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\n";
        assert_eq!(pretty_name(ubuntu).as_deref(), Some("Ubuntu 24.04.1 LTS"));
        // No PRETTY_NAME: the name and version.
        assert_eq!(
            pretty_name("NAME=Fedora\nVERSION='43 (Workstation)'\n").as_deref(),
            Some("Fedora 43 (Workstation)")
        );
        assert_eq!(
            pretty_name("PRETTY_NAME=\"Say \\\"hi\\\"\"\n").as_deref(),
            Some("Say \"hi\"")
        );
        assert_eq!(pretty_name("ID=arch\n"), None);
        assert_eq!(
            pretty_name("PRETTY_NAME=\"\"\nNAME=Arch\n").as_deref(),
            Some("Arch")
        );
    }

    #[test]
    fn the_line_has_what_is_known() {
        assert_eq!(
            line(
                Some("Ubuntu 24.04.1 LTS"),
                Some("6.8.0-45-generic"),
                Some("ubuntu:GNOME"),
                Some("wayland")
            ),
            "Ubuntu 24.04.1 LTS, kernel 6.8.0-45-generic, ubuntu/GNOME on Wayland"
        );
        assert_eq!(
            line(None, Some("6.8.0"), None, Some("x11")),
            "Linux, kernel 6.8.0, X11"
        );
        assert_eq!(line(None, None, Some("KDE"), Some("tty")), "Linux, KDE");
        assert_eq!(line(None, None, None, None), "Linux");
    }
}
