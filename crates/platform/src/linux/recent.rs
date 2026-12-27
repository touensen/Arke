// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The recent files list GTK programs, Firefox and the desktop share: `recently-used.xbel` in
//! `$XDG_DATA_HOME`, an XBEL file with one `<bookmark href="file:///...">` for each file, with
//! the times it was added, modified and visited.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use super::uri::path_of_uri;
use super::xdg::data_home;

/// The name of the list in the data folder.
const FILE: &str = "recently-used.xbel";

/// One entry of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    /// The file (local entries only).
    pub path: PathBuf,
    /// When it was last used.
    pub used: SystemTime,
}

/// Where the list is, `None` without a data folder.
pub fn list_path() -> Option<PathBuf> {
    data_home().map(|dir| dir.join(FILE))
}

/// Whether the list is kept: GNOME's own switch (`remember-recent-files`) can't be read without
/// its settings tools, so a list that can be written counts. One that is there and can't be (read
/// only, immutable: how some turn the history off) doesn't; none yet does, as it will be made.
pub fn enabled() -> bool {
    let Some(path) = list_path() else {
        return false;
    };
    match std::fs::metadata(&path) {
        Ok(_) => std::fs::OpenOptions::new().append(true).open(&path).is_ok(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The files of the list, most recently used first, at most `limit`: ones that are still there
/// and aren't folders.
pub fn files(limit: usize) -> Vec<Recent> {
    let Some(text) = list_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in parse(&text) {
        if out.len() >= limit {
            break;
        }
        // Named files only: a list also holds what was deleted since.
        if std::fs::metadata(&entry.path).is_ok_and(|m| m.is_file()) {
            out.push(entry);
        }
    }
    out
}

/// The local files of an XBEL list, most recently used first, each once. A file's time is the
/// latest of its `visited` and `modified` (an entry may have only one of them), else `added`.
pub(super) fn parse(xml: &str) -> Vec<Recent> {
    let mut reader = Reader::from_str(xml);
    let mut found: Vec<Recent> = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if is_bookmark(&e) => {
                let times: Vec<SystemTime> = ["visited", "modified", "added"]
                    .iter()
                    .filter_map(|key| attribute(&e, key).and_then(|v| parse_time(&v)))
                    .collect();
                let path = attribute(&e, "href").and_then(|href| path_of_uri(&href));
                if let (Some(path), Some(&used)) = (path, times.iter().max()) {
                    if let Some(known) = found.iter_mut().find(|r| r.path == path) {
                        known.used = known.used.max(used);
                    } else {
                        found.push(Recent { path, used });
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    found.sort_by_key(|r| std::cmp::Reverse(r.used));
    found
}

/// Takes `path` off the list: its `<bookmark>` goes, everything else stays byte for byte, and the
/// list is written whole to a file beside it and moved over it, so a program reading it never
/// sees half of it. Nothing is written when `path` isn't on it.
pub fn remove(path: &Path) -> std::io::Result<()> {
    let Some(list) = list_path() else {
        return Ok(());
    };
    let text = match std::fs::read_to_string(&list) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(rewritten) = without(&text, path) else {
        return Ok(());
    };
    write_list(&list, &rewritten)
}

/// Puts the file `path` on the list as opened just now by Arke with the program `exec` (its
/// desktop entry's command line), as GNOME Files does for the files it opens: GTK's file
/// dialogs, GNOME's and Arke's Recent and the dock's recent files then show it. `mime` is its
/// type. An entry it already had keeps when it was added and the other programs it was opened
/// with; Arke's count goes up. Nothing is written when the list isn't kept ([`enabled`]) or can't
/// be read as one. Reads and writes a file: not on the UI thread.
pub fn add(path: &Path, mime: &str, exec: &str) -> std::io::Result<()> {
    if !enabled() {
        return Ok(());
    }
    let Some(list) = list_path() else {
        return Ok(());
    };
    let text = match std::fs::read_to_string(&list) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EMPTY_LIST.to_owned(),
        Err(e) => return Err(e),
    };
    let Some(rewritten) = with_opened(&text, path, mime, exec, SystemTime::now()) else {
        return Ok(());
    };
    if let Some(dir) = list.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_list(&list, &rewritten)
}

/// The list GTK starts with.
const EMPTY_LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0"
      xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks"
      xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info"
>
</xbel>
"#;

/// The name Arke's opens are recorded under, as GTK records a program's (`g_get_application_name`).
const APP_NAME: &str = "Arke";

/// `xml` with `path` opened at `now` with `exec`: its old `<bookmark>`s cut ([`without`]) and a
/// new one added at the end, which keeps the earliest `added` and the other programs' records.
/// `None` when `xml` isn't a list (no `</xbel>`).
pub(super) fn with_opened(
    xml: &str,
    path: &Path,
    mime: &str,
    exec: &str,
    now: SystemTime,
) -> Option<String> {
    let before = previous(xml, path);
    let base = without(xml, path).unwrap_or_else(|| xml.to_owned());
    let end = base.rfind("</xbel>")?;
    let now_text = format_time(now);
    let added = before
        .as_ref()
        .and_then(|b| b.added.clone())
        .unwrap_or_else(|| now_text.clone());
    let count = before.as_ref().map_or(0, |b| b.count) + 1;
    let mut apps = String::new();
    for other in before.iter().flat_map(|b| &b.others) {
        apps.push_str("          ");
        apps.push_str(other);
        apps.push('\n');
    }
    let _ = writeln!(
        apps,
        "          <bookmark:application name=\"{}\" exec=\"{}\" modified=\"{now_text}\" count=\"{count}\"/>",
        escape(APP_NAME),
        escape(&format!("'{exec}'")),
    );
    let bookmark = format!(
        "  <bookmark href=\"{href}\" added=\"{added}\" modified=\"{now_text}\" visited=\"{now_text}\">\n\
         \x20   <info>\n\
         \x20     <metadata owner=\"http://freedesktop.org\">\n\
         \x20       <mime:mime-type type=\"{mime}\"/>\n\
         \x20       <bookmark:applications>\n\
         {apps}\
         \x20       </bookmark:applications>\n\
         \x20     </metadata>\n\
         \x20   </info>\n\
         \x20 </bookmark>\n",
        href = escape(&super::file_manager::file_uri(path)),
        added = escape(&added),
        mime = escape(mime),
    );
    let mut out = String::with_capacity(base.len() + bookmark.len());
    out.push_str(&base[..end]);
    out.push_str(&bookmark);
    out.push_str(&base[end..]);
    Some(out)
}

/// What a list already says about a file.
#[derive(Default)]
struct Previous {
    /// When it was first added.
    added: Option<String>,
    /// How many times Arke opened it.
    count: u32,
    /// The other programs' `<bookmark:application>` elements, as they are.
    others: Vec<String>,
}

/// What `xml` says about `path`, `None` when it doesn't name it.
fn previous(xml: &str, path: &Path) -> Option<Previous> {
    /// Notes a `<bookmark>` of the file: the earliest `added` (ISO 8601 in UTC sorts as text).
    fn note(found: &mut Option<Previous>, e: &BytesStart) {
        let record = found.get_or_insert_with(Previous::default);
        let added = attribute(e, "added").filter(|a| !a.is_empty());
        record.added = match (record.added.take(), added) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    let mut reader = Reader::from_str(xml);
    let mut found: Option<Previous> = None;
    // Inside a `<bookmark>` of the file, whose records follow up to its end.
    let mut inside = false;
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event() {
            Ok(Event::Start(e)) if is_bookmark(&e) && is_for(&e, path) => {
                inside = true;
                note(&mut found, &e);
            }
            Ok(Event::Empty(e)) if is_bookmark(&e) && is_for(&e, path) => note(&mut found, &e),
            Ok(Event::End(e)) if e.local_name().as_ref() == "bookmark" => inside = false,
            Ok(Event::Empty(e)) if inside && e.local_name().as_ref() == "application" => {
                let after = usize::try_from(reader.buffer_position()).ok()?;
                let Some(record) = found.as_mut() else {
                    continue;
                };
                if attribute(&e, "name").as_deref() == Some(APP_NAME) {
                    let count = attribute(&e, "count").and_then(|c| c.parse().ok());
                    record.count = record.count.max(count.unwrap_or(1));
                } else {
                    let raw = xml[before..after].trim().to_owned();
                    if !record.others.contains(&raw) {
                        record.others.push(raw);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    found
}

/// `text` with XML's special characters escaped, for an attribute.
fn escape(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

/// `time` as XBEL writes it, in UTC with microseconds: `2024-05-01T10:20:30.000000Z`.
pub(super) fn format_time(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let (y, m, d) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let rest = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:06}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        since.subsec_micros()
    )
}

/// Writes `text` as the list at `list`: whole to a file beside it, then moved over it, so a
/// program reading it never sees half of it. A list that was there keeps who may read and write
/// it.
fn write_list(list: &Path, text: &str) -> std::io::Result<()> {
    let temp = list.with_extension(format!("xbel.arke-{}", std::process::id()));
    let result = (|| {
        let mut out = std::fs::File::create(&temp)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        match std::fs::metadata(list) {
            Ok(old) => out.set_permissions(old.permissions())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(&temp, list)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// `xml` without the `<bookmark>`s of `path`, or `None` when it has none.
pub(super) fn without(xml: &str, path: &Path) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    // Byte ranges to cut, in order.
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event() {
            Ok(Event::Start(e)) if is_bookmark(&e) && is_for(&e, path) => {
                let name = e.name().as_ref().to_owned();
                reader.read_to_end(quick_xml::name::QName(&name)).ok()?;
                let after = usize::try_from(reader.buffer_position()).ok()?;
                cuts.push(whole_line(xml, before, after));
            }
            Ok(Event::Empty(e)) if is_bookmark(&e) && is_for(&e, path) => {
                let after = usize::try_from(reader.buffer_position()).ok()?;
                cuts.push(whole_line(xml, before, after));
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            Ok(_) => {}
        }
    }
    if cuts.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(xml.len());
    let mut at = 0;
    for (from, to) in cuts {
        out.push_str(&xml[at..from]);
        at = to;
    }
    out.push_str(&xml[at..]);
    Some(out)
}

/// The range `from..to` of an element widened to the whole line it is alone on (its indentation
/// and its line break), so no blank line is left behind; as it is when something else shares it.
fn whole_line(xml: &str, from: usize, to: usize) -> (usize, usize) {
    let line_start = xml[..from].rfind('\n').map_or(0, |i| i + 1);
    let alone_before = xml[line_start..from].chars().all(|c| c == ' ' || c == '\t');
    let rest = &xml[to..];
    let line_len = rest.find('\n').unwrap_or(rest.len());
    let alone_after = rest[..line_len].trim_end_matches('\r').trim().is_empty();
    if alone_before && alone_after && line_len < rest.len() {
        (line_start, to + line_len + 1)
    } else {
        (from, to)
    }
}

fn is_bookmark(e: &BytesStart) -> bool {
    e.local_name().as_ref() == "bookmark"
}

fn is_for(e: &BytesStart, path: &Path) -> bool {
    attribute(e, "href")
        .and_then(|href| path_of_uri(&href))
        .is_some_and(|p| p == path)
}

/// An attribute's value, its XML escapes undone.
fn attribute(e: &BytesStart, name: &str) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    let found = attrs.flatten().find(|a| a.key.as_ref() == name)?;
    quick_xml::escape::unescape(&found.value)
        .ok()
        .map(std::borrow::Cow::into_owned)
}

/// An ISO 8601 time (`2024-05-01T10:20:30Z`, with fractions of a second or an offset
/// `+02:00`); `None` for anything else.
pub(super) fn parse_time(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', ' '])?;
    let mut ymd = date.splitn(3, '-').map(|n| n.parse::<i64>().ok());
    let (y, m, d) = (ymd.next()??, ymd.next()??, ymd.next()??);
    let time_end = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(time_end);
    let mut hms = clock.splitn(3, ':');
    let h: i64 = hms.next()?.parse().ok()?;
    let min: i64 = hms.next()?.parse().ok()?;
    // Whole seconds: the fraction after a dot is dropped.
    let s: i64 = hms.next()?.split('.').next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    let offset = match zone.as_bytes().first() {
        Some(&sign @ (b'+' | b'-')) => {
            let (oh, om) = zone[1..]
                .split_once(':')
                .unwrap_or_else(|| (&zone[1..], "0"));
            let secs = oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60;
            if sign == b'+' { secs } else { -secs }
        }
        _ => 0,
    };
    let secs =
        arke_core::time::days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60 + s - offset;
    match u64::try_from(secs) {
        Ok(secs) => Some(UNIX_EPOCH + Duration::from_secs(secs)),
        Err(_) => UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs())),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use super::{EMPTY_LIST, format_time, parse, parse_time, with_opened, without};

    const LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0"
      xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks"
      xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info">
  <bookmark href="file:///home/me/old.txt" added="2024-05-01T10:00:00Z" modified="2024-05-01T10:00:00Z" visited="2024-05-01T10:00:00Z">
    <info>
      <metadata owner="http://freedesktop.org">
        <mime:mime-type type="text/plain"/>
        <bookmark:applications>
          <bookmark:application name="gedit" exec="&apos;gedit %u&apos;" modified="2024-05-02T10:00:00Z" count="1"/>
        </bookmark:applications>
      </metadata>
    </info>
  </bookmark>
  <bookmark href="file:///home/me/My%20Doc%20%26%20more.odt" added="2024-06-01T08:30:00.25Z" modified="2024-06-01T08:30:00Z" visited="2024-06-03T09:00:00Z">
    <info/>
  </bookmark>
  <bookmark href="sftp://host/a" added="2024-07-01T00:00:00Z" modified="2024-07-01T00:00:00Z" visited="2024-07-01T00:00:00Z"/>
  <bookmark href="file:///tmp/x" modified="2024-04-01T00:00:00Z"/>
</xbel>
"#;

    #[test]
    fn the_list_gives_local_files_newest_first() {
        let found = parse(LIST);
        let paths: Vec<&Path> = found.iter().map(|r| r.path.as_path()).collect();
        assert_eq!(
            paths,
            [
                Path::new("/home/me/My Doc & more.odt"),
                Path::new("/home/me/old.txt"),
                Path::new("/tmp/x"),
            ]
        );
        // The latest of visited and modified.
        assert_eq!(found[0].used, parse_time("2024-06-03T09:00:00Z").unwrap());
    }

    #[test]
    fn times_are_read_in_utc_with_fractions_and_offsets() {
        let at = |text| parse_time(text).and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        assert_eq!(at("1970-01-02T00:00:00Z"), Some(Duration::from_hours(24)));
        assert_eq!(at("1970-01-01T00:00:05.9Z"), Some(Duration::from_secs(5)));
        assert_eq!(at("1970-01-01T02:00:00+02:00"), Some(Duration::ZERO));
        assert_eq!(
            at("2024-05-01T10:20:30Z"),
            Some(Duration::from_secs(1_714_558_830))
        );
        assert_eq!(at("soon"), None);
        assert_eq!(at("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn removing_a_file_cuts_its_bookmark_and_nothing_else() {
        let out = without(LIST, Path::new("/home/me/old.txt")).unwrap();
        let expected = LIST
            .lines()
            .enumerate()
            .filter(|(i, _)| !(4..=13).contains(i))
            .flat_map(|(_, l)| [l, "\n"])
            .collect::<String>();
        assert_eq!(out, expected);
        // A self-closing one, and a path that is escaped in the list.
        let out = without(LIST, Path::new("/tmp/x")).unwrap();
        assert!(!out.contains("/tmp/x"));
        assert!(out.contains("sftp://host/a") && out.contains("old.txt"));
        let out = without(LIST, Path::new("/home/me/My Doc & more.odt")).unwrap();
        assert!(!out.contains("odt") && out.contains("old.txt"));
        assert_eq!(without(LIST, Path::new("/nowhere")), None);
        assert_eq!(parse(&out).len(), 2);
    }

    #[test]
    fn times_are_written_as_xbel_has_them() {
        let at = UNIX_EPOCH + Duration::from_micros(1_714_558_830_000_250);
        let text = format_time(at);
        assert_eq!(text, "2024-05-01T10:20:30.000250Z");
        assert_eq!(
            parse_time(&text),
            Some(UNIX_EPOCH + Duration::from_secs(1_714_558_830))
        );
    }

    #[test]
    fn an_opened_file_goes_on_the_list() {
        let now = UNIX_EPOCH + Duration::from_hours(500_000);
        let path = Path::new("/home/me/a & b.txt");
        let out = with_opened(EMPTY_LIST, path, "text/plain", "gedit %U", now).unwrap();
        assert!(out.ends_with("</xbel>\n"), "{out}");
        assert_eq!(parse(&out)[0].path, path);
        assert_eq!(parse(&out)[0].used, now);
        assert!(
            out.contains(r#"href="file:///home/me/a%20&amp;%20b.txt""#),
            "{out}"
        );
        assert!(
            out.contains(r#"<mime:mime-type type="text/plain"/>"#),
            "{out}"
        );
        assert!(
            out.contains(r#"name="Arke" exec="&apos;gedit %U&apos;""#)
                && out.contains(r#"count="1""#),
            "{out}"
        );
        // Opened again: still one entry, counted twice.
        let later = now + Duration::from_hours(1);
        let again = with_opened(&out, path, "text/plain", "gedit %U", later).unwrap();
        assert_eq!(again.matches("<bookmark ").count(), 1, "{again}");
        assert!(again.contains(r#"count="2""#), "{again}");
        assert!(
            again.contains(&format!(r#"added="{}""#, format_time(now))),
            "{again}"
        );
        assert_eq!(parse(&again)[0].used, later);
        // Not a list: left alone.
        assert_eq!(with_opened("<html/>", path, "text/plain", "x", now), None);
    }

    #[test]
    fn a_file_on_the_list_keeps_what_others_recorded() {
        let now = UNIX_EPOCH + Duration::from_hours(500_000);
        let path = Path::new("/home/me/old.txt");
        let out = with_opened(LIST, path, "text/plain", "gnome-text-editor %U", now).unwrap();
        // The others are as they were.
        assert!(
            out.contains("My%20Doc") && out.contains("sftp://host/a") && out.contains("/tmp/x")
        );
        assert_eq!(out.matches("old.txt").count(), 1, "{out}");
        assert!(out.contains(r#"added="2024-05-01T10:00:00Z""#), "{out}");
        // gedit's record of it stays beside Arke's.
        assert!(
            out.contains(r#"<bookmark:application name="gedit" exec="&apos;gedit %u&apos;" modified="2024-05-02T10:00:00Z" count="1"/>"#),
            "{out}"
        );
        assert!(out.contains(r#"name="Arke""#));
        assert_eq!(parse(&out)[0].path, path);
        assert_eq!(parse(&out).len(), 3);
    }
}
