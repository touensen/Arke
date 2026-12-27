// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Takes personal details out of text the user is about to share (Settings > About > Report a
//! problem): the profile folder, the account and computer names, server names, and optionally the
//! names of files and folders.
//!
//! - The profile folder becomes `%USERPROFILE%` wherever it appears (any case, `\` or `/`, after a
//!   `\\?\` prefix too); other accounts' folders under `X:\Users\` become `X:\Users\<user>`.
//! - The account and computer names become `<user>` and `<pc>` as whole words.
//! - Network servers (`\\server\share`, `sftp://user@host`, WebDAV `https://host`) become
//!   `<server>`. GitHub hosts stay, since update checks log them.
//! - With `mask_names`, names below the profile folder, on servers and on any drive (`D:\...`)
//!   become `***` (an extension is kept: `***.pdf`), except well-known folders (Documents,
//!   AppData, Program Files...) and Arke's own files, so the structure still helps to diagnose.
//!
//! Best effort on free text: a path in a log line has no clear end, so the user always sees the
//! exact result before it is sent.

/// Who to hide: values from the environment (`USERPROFILE`, `USERNAME`, `COMPUTERNAME`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// Profile folder, e.g. `C:\Users\alice`.
    pub profile: Option<String>,
    /// Account name, e.g. `alice`.
    pub user: Option<String>,
    /// Computer name, e.g. `DESKTOP-1234`.
    pub computer: Option<String>,
}

impl Identity {
    /// The signed-in user's details, from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            profile: var("USERPROFILE"),
            user: var("USERNAME"),
            computer: var("COMPUTERNAME"),
        }
    }
}

/// What the profile folder becomes.
pub const PROFILE: &str = "%USERPROFILE%";
/// What an account name becomes.
pub const USER: &str = "<user>";
/// What the computer name becomes.
pub const COMPUTER: &str = "<pc>";
/// What a server name becomes.
pub const SERVER: &str = "<server>";
/// What a hidden file or folder name becomes.
pub const HIDDEN: &str = "***";

/// Folder names kept when names are masked: Windows' own and Arke's, never personal.
const KNOWN: &[&str] = &[
    "3D Objects",
    "AppData",
    "Arke",
    "Contacts",
    "Desktop",
    "Documents",
    "Downloads",
    "Favorites",
    "Links",
    "Local",
    "LocalLow",
    "Microsoft",
    "Music",
    "OneDrive",
    "Packages",
    "Pictures",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "Programs",
    "Recent",
    "Roaming",
    "Saved Games",
    "Searches",
    "Start Menu",
    "Startup",
    "SysWOW64",
    "System32",
    "Temp",
    "Users",
    "Videos",
    "WinGet",
    "Windows",
    "apps",
    "current",
    "scoop",
    "shims",
    "updates",
    // Arke's own files
    "arke.exe",
    "arke.log",
    "arke.old.log",
    "folder_views.json",
    "index.bin",
    "known_hosts",
    "search_history.json",
    "session.json",
    "settings.json",
    "shelf.json",
    "tags.jsonl",
    "workspaces.json",
];

/// Account folders under `X:\Users\` that belong to nobody.
const SHARED_PROFILES: &[&str] = &["All Users", "Default", "Default User", "Public"];

/// Hosts that are not private (update checks).
const PUBLIC_HOSTS: &[&str] = &["github.com", "githubusercontent.com"];

/// URL schemes whose host is a server the user connected to.
const SERVER_SCHEMES: &[&str] = &[
    "sftp", "ssh", "ftp", "dav", "davs", "webdav", "webdavs", "http", "https",
];

/// Returns `text` without the details of `who`, see the module docs.
#[must_use]
pub fn scrub(text: &str, who: &Identity, mask_names: bool) -> String {
    let mut out = text.to_owned();
    if let Some(profile) = who
        .profile
        .as_deref()
        .map(|p| p.trim_end_matches(['\\', '/']))
        && profile.chars().count() >= 3
    {
        out = replace_path(&out, profile, PROFILE);
        // As `{:?}` prints paths in log lines: backslashes doubled.
        out = replace_path(&out, &profile.replace('\\', r"\\"), PROFILE);
    }
    out = other_profiles(&out);
    out = servers(&out, mask_names);
    if mask_names {
        out = mask_below(&out, PROFILE);
        // Other accounts' folders (`X:\Users\<user>`), and folders anywhere else: as personal,
        // `D:\data\Taxes 2025` was named in reports (#1409).
        out = mask_below(&out, USER);
        out = mask_drives(&out);
    }
    for (name, token) in [(&who.user, USER), (&who.computer, COMPUTER)] {
        if let Some(name) = name.as_deref().map(str::trim)
            && name.chars().count() >= 2
        {
            out = replace_word(&out, name, token);
        }
    }
    out
}

/// Case-insensitive char equality that treats `/` and `\` alike.
fn same(a: char, b: char) -> bool {
    let sep = |c| c == '\\' || c == '/';
    (sep(a) && sep(b)) || a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// Byte length of `needle` at the start of `hay` if it matches (see [`same`]).
fn match_len(hay: &str, needle: &str) -> Option<usize> {
    let mut hay_chars = hay.char_indices();
    for n in needle.chars() {
        let (_, h) = hay_chars.next()?;
        if !same(h, n) {
            return None;
        }
    }
    Some(hay_chars.next().map_or(hay.len(), |(i, _)| i))
}

/// A character that can be part of a name (so a match ending before it is only a prefix).
fn name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')
}

/// Ends a path segment in free text: separators, characters Windows forbids in names, and line
/// breaks.
const fn ends_segment(c: char) -> bool {
    matches!(
        c,
        '\\' | '/' | '"' | '\'' | '<' | '>' | '|' | '*' | '?' | ':' | ';' | '\n' | '\r' | '\t'
    )
}

/// Replaces every occurrence of the path `from` that is not a prefix of a longer name.
fn replace_path(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(len) = match_len(rest, from)
            && !rest[len..].chars().next().is_some_and(name_char)
        {
            out.push_str(to);
            i += len;
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Replaces `word` where it stands alone (no name characters on either side).
fn replace_word(text: &str, word: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut prev: Option<char> = None;
    while i < text.len() {
        let rest = &text[i..];
        if !prev.is_some_and(word_char)
            && let Some(len) = match_len(rest, word)
            && !rest[len..].chars().next().is_some_and(word_char)
        {
            out.push_str(to);
            i += len;
            prev = to.chars().last();
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
        prev = Some(c);
    }
    out
}

/// Part of a word for whole-word matching of account and computer names.
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A drive path (`D:\`, `d:/`) at the start of `text`.
fn drive_at(text: &str) -> bool {
    matches!(
        text.as_bytes(),
        [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic()
    )
}

/// Whether a space before `after` ends a path in free text: another path starts there (a drive,
/// or a separator, which no name ends in a space before).
fn path_follows(after: &str) -> bool {
    // `old -> new`: a rename's two paths, as the visit log prints them (`folder_visit.rs`).
    let after = after.strip_prefix("-> ").unwrap_or(after);
    drive_at(after) || after.starts_with(['\\', '/'])
}

/// The segment at the start of `text` (up to a separator, a character that ends it, or a space
/// before another path) and its byte length. When nothing follows on the path, a `)` that closes
/// nothing in it ends it (a path in parentheses), so does a space after `name.ext`, and a comma
/// or dot after it is left out (Windows names never end in a dot).
fn segment(text: &str) -> (&str, usize) {
    let end = text
        .char_indices()
        .find(|&(at, c)| ends_segment(c) || (c == ' ' && path_follows(&text[at + 1..])))
        .map_or(text.len(), |(i, _)| i);
    let mut seg = &text[..end];
    let is_last = !text[end..].starts_with(['\\', '/']);
    if is_last {
        if let Some(close) = unmatched_close(seg) {
            seg = &seg[..close];
        }
        if let Some(space) = seg.find(' ')
            && seg[..space].contains('.')
        {
            seg = &seg[..space];
        }
        seg = seg.trim_end_matches([',', '.']);
    }
    (seg, seg.len())
}

/// Where the first `)` without a `(` before it is in `seg`: a name can hold `(x86)`, not a lone
/// `)`.
fn unmatched_close(seg: &str) -> Option<usize> {
    let mut open = 0usize;
    for (at, c) in seg.char_indices() {
        match c {
            '(' => open += 1,
            ')' if open == 0 => return Some(at),
            ')' => open -= 1,
            _ => {}
        }
    }
    None
}

/// `X:\Users\<name>` for accounts other than the shared ones -> `X:\Users\<user>`.
fn other_profiles(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(len) = match_len(rest, ":\\Users\\") {
            out.push_str(&rest[..len]);
            i += len;
            let (name, name_len) = segment(&text[i..]);
            let keep = name.is_empty()
                || name == PROFILE
                || name == USER
                || SHARED_PROFILES.iter().any(|s| s.eq_ignore_ascii_case(name));
            out.push_str(if keep { name } else { USER });
            i += name_len;
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A masked name: `***`, with the extension of a file name kept (`***.pdf`).
fn masked(name: &str) -> String {
    let ext = name
        .rfind('.')
        .filter(|&dot| dot > 0)
        .map(|dot| &name[dot + 1..])
        .filter(|ext| {
            (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
        });
    ext.map_or_else(|| HIDDEN.to_owned(), |ext| format!("{HIDDEN}.{ext}"))
}

/// A file or folder name as `mask_names` shows it: a well-known folder or one of Arke's own files
/// stays, any other name becomes `***` (a file keeps its extension, `***.pdf`). For a path the
/// report builds itself, which it masks name by name instead of leaving it to [`scrub`].
#[must_use]
pub fn mask_name(name: &str) -> String {
    if known(name) {
        name.to_owned()
    } else {
        masked(name)
    }
}

/// Whether a name stays when names are masked.
fn known(name: &str) -> bool {
    name.is_empty()
        || name == HIDDEN
        || name == USER
        || name == SERVER
        || KNOWN.iter().any(|k| k.eq_ignore_ascii_case(name))
}

/// Folders of Windows' own, kept below the Windows folder besides [`KNOWN`].
const WINDOWS_KNOWN: &[&str] = &[
    "Fonts",
    "Framework",
    "Framework64",
    "Microsoft.NET",
    "SystemApps",
    "SystemResources",
    "WinSxS",
    "assembly",
    "drivers",
];

/// Whether `name` is a program file below the Windows folder, kept so a crash line still names
/// its module (`ntdll.dll+0x1A2B`): a name with an executable's extension, an offset after it
/// allowed.
fn windows_module(name: &str) -> bool {
    let file = name.split_once('+').map_or(name, |(file, _)| file);
    file.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && ["dll", "exe", "sys", "drv", "ocx", "cpl", "mui", "winmd"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
    })
}

/// Masks the path segments at the start of `text` (each after a separator), writing to `out`.
/// Returns the bytes consumed.
fn mask_segments(text: &str, out: &mut String) -> usize {
    mask_segments_in(text, out, false)
}

/// [`mask_segments`]; `windows`: the path is in the Windows folder, where Windows' own folders
/// ([`WINDOWS_KNOWN`]) and program files ([`windows_module`]) stay too.
fn mask_segments_in(text: &str, out: &mut String, windows: bool) -> usize {
    let mut i = 0;
    while let Some(sep) = text[i..].chars().next().filter(|c| matches!(c, '\\' | '/')) {
        out.push(sep);
        i += 1;
        let (name, len) = segment(&text[i..]);
        // A drive path glued on (`D:\a\b\d:\c`): the letter and colon stay, what follows is masked.
        if len == 1 && drive_at(&text[i..]) {
            out.push_str(&text[i..i + 2]);
            i += 2;
            continue;
        }
        let windows_own = windows
            && (windows_module(name) || WINDOWS_KNOWN.iter().any(|k| k.eq_ignore_ascii_case(name)));
        if known(name) || windows_own {
            out.push_str(name);
        } else {
            out.push_str(&masked(name));
        }
        i += len;
    }
    i
}

/// Masks the names below every `root` token (the profile folder, another account's folder).
fn mask_below(text: &str, root: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(root) {
        let after = at + root.len();
        out.push_str(&rest[..after]);
        let used = mask_segments(&rest[after..], &mut out);
        rest = &rest[after + used..];
    }
    out.push_str(rest);
    out
}

/// Masks the names below every drive root that starts a path (`D:\`, `d:/`, after `\\?\` too),
/// as [`mask_below`] does below the profile. `C:\` alone stays. In the Windows folder Windows'
/// own folders and program files stay too (the module a crash line names), but not other names:
/// a path that doesn't exist can end up there (a relative one taken from System32, #1409).
fn mask_drives(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if drive_at(rest) && drive_can_start(&out) {
            out.push_str(&rest[..2]);
            i += 2;
            let windows = segment(&rest[3..]).0.eq_ignore_ascii_case("Windows");
            i += mask_segments_in(&rest[2..], &mut out, windows);
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Whether a drive path can start after `before` in free text: where [`starts_a_path`] says, at
/// the start, or after a `\\?\` or `\\.\` prefix. Not inside a word (`https://`, `file.rs:12`).
fn drive_can_start(before: &str) -> bool {
    before.chars().last().is_none_or(starts_a_path)
        || before.ends_with(r"\\?\")
        || before.ends_with(r"\\.\")
}

/// Whether a path can start after this character in free text (start of a word, after a quote or
/// bracket). A `\\` elsewhere is part of something else, like an escaped path.
const fn starts_a_path(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '(' | '[' | '=' | ',')
}

/// Whether a URL host is one of the public ones that stay.
fn public_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    PUBLIC_HOSTS
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// Server names in UNC paths and URLs -> `<server>`; with `mask_names`, the names on them too.
fn servers(text: &str, mask_names: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        // `\\server\share`, `\\?\UNC\server\share`; not `\\?\C:` or `\\.\pipe`.
        let unc = match_len(rest, "\\\\?\\UNC\\").or_else(|| {
            (rest.starts_with("\\\\") && !rest[2..].starts_with(['?', '.', '\\'])).then_some(2)
        });
        if let Some(lead) = unc
            && out.chars().last().is_none_or(starts_a_path)
        {
            let (host, len) = segment(&rest[lead..]);
            if !host.is_empty() && !host.contains(' ') {
                out.push_str(&rest[..lead]);
                out.push_str(SERVER);
                i += lead + len;
                if mask_names {
                    i += mask_segments(&text[i..], &mut out);
                }
                continue;
            }
        }
        if let Some((scheme_len, sep_len)) = url_start(rest, &out) {
            let host_start = scheme_len + sep_len;
            let host_end = rest[host_start..]
                .char_indices()
                .find(|&(_, c)| c == '/' || c == '\\' || c.is_whitespace() || c == '"' || c == ')')
                .map_or(rest.len(), |(at, _)| host_start + at);
            let authority = &rest[host_start..host_end];
            let host = authority.rsplit('@').next().unwrap_or_default();
            let host = host.split(':').next().unwrap_or_default();
            if !host.is_empty() && !public_host(host) {
                out.push_str(&rest[..host_start]);
                out.push_str(SERVER);
                i += host_end;
                if mask_names {
                    i += mask_segments(&text[i..], &mut out);
                }
                continue;
            }
            out.push_str(&rest[..host_end]);
            i += host_end;
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A server URL at the start of `rest`: the scheme's byte length and the separator's (`://`, or
/// `:\\` for a URL that went through a path).
fn url_start(rest: &str, before: &str) -> Option<(usize, usize)> {
    if before.ends_with(|c: char| c.is_ascii_alphanumeric()) {
        return None;
    }
    // Schemes are short; looking further would make the scan quadratic.
    let colon = rest.bytes().take(9).position(|b| b == b':')?;
    let scheme = &rest[..colon];
    if !SERVER_SCHEMES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(scheme))
    {
        return None;
    }
    let after = &rest[colon..];
    if after.starts_with("://") || after.starts_with(":\\\\") {
        Some((colon, 3))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alice() -> Identity {
        Identity {
            profile: Some(r"C:\Users\alice".into()),
            user: Some("alice".into()),
            computer: Some("DESKTOP-42".into()),
        }
    }

    #[test]
    fn replaces_the_profile_in_every_spelling() {
        let who = alice();
        assert_eq!(
            scrub(r"open C:\Users\alice\Documents", &who, false),
            r"open %USERPROFILE%\Documents"
        );
        assert_eq!(
            scrub(r"\\?\C:\USERS\Alice\x.txt", &who, false),
            r"\\?\%USERPROFILE%\x.txt"
        );
        assert_eq!(
            scrub("c:/users/alice/AppData", &who, false),
            "%USERPROFILE%/AppData"
        );
        assert_eq!(scrub(r"C:\Users\alice", &who, false), "%USERPROFILE%");
        // Debug-printed paths double their backslashes.
        assert_eq!(
            scrub(r#"path: "C:\\Users\\alice\\x""#, &who, false),
            r#"path: "%USERPROFILE%\\x""#
        );
    }

    #[test]
    fn a_longer_account_folder_is_not_the_profile() {
        let who = alice();
        // alicex is someone else: their folder name is hidden, but not as the profile.
        assert_eq!(
            scrub(r"C:\Users\alicex\a", &who, false),
            r"C:\Users\<user>\a"
        );
        assert_eq!(
            scrub(r"C:\Users\Public\x", &who, false),
            r"C:\Users\Public\x"
        );
        assert_eq!(scrub(r"D:\Users\bob\x", &who, false), r"D:\Users\<user>\x");
    }

    #[test]
    fn replaces_account_and_computer_names_as_words() {
        let who = alice();
        assert_eq!(
            scrub("signed in as ALICE on desktop-42.", &who, false),
            "signed in as <user> on <pc>."
        );
        // Inside another word it stays.
        assert_eq!(scrub("malice aliceberg", &who, false), "malice aliceberg");
    }

    #[test]
    fn handles_names_that_are_not_ascii() {
        let who = Identity {
            profile: Some(r"C:\Users\王小明".into()),
            user: Some("王小明".into()),
            computer: None,
        };
        assert_eq!(
            scrub(
                r"王小明 opened C:\Users\王小明\Desktop\報告.docx",
                &who,
                true
            ),
            r"<user> opened %USERPROFILE%\Desktop\***.docx"
        );
    }

    #[test]
    fn masks_names_below_the_profile_but_keeps_the_structure() {
        let who = alice();
        assert_eq!(
            scrub(
                r"cannot read C:\Users\alice\Documents\Taxes 2025\invoice.pdf: denied",
                &who,
                true
            ),
            r"cannot read %USERPROFILE%\Documents\***\***.pdf: denied"
        );
        assert_eq!(
            scrub(
                r"C:\Users\alice\AppData\Roaming\Arke\settings.json",
                &who,
                true
            ),
            r"%USERPROFILE%\AppData\Roaming\Arke\settings.json"
        );
        // A path at the end of a sentence: the words after `name.ext` stay.
        assert_eq!(
            scrub(r"C:\Users\alice\Desktop\notes.txt was moved", &who, true),
            r"%USERPROFILE%\Desktop\***.txt was moved"
        );
        // Without masking, names stay.
        assert_eq!(
            scrub(r"C:\Users\alice\Desktop\notes.txt", &who, false),
            r"%USERPROFILE%\Desktop\notes.txt"
        );
    }

    /// Names on any drive are as personal as those in the profile (#1409): log lines named
    /// `D:\data\...` in reports.
    #[test]
    fn masks_names_on_every_drive() {
        let who = alice();
        assert_eq!(
            scrub(
                r"listed 3 entries (0 hidden): enumerate 0.2 ms, sort 0.0 ms, D:\data\资源",
                &who,
                true
            ),
            r"listed 3 entries (0 hidden): enumerate 0.2 ms, sort 0.0 ms, D:\***\***"
        );
        // A path in parentheses keeps the closing one; a file keeps its extension.
        assert_eq!(
            scrub(
                r"main started (0.12.3 D:\soft\tools\arke-0.11.1.exe)",
                &who,
                true
            ),
            r"main started (0.12.3 D:\***\***\***.exe)"
        );
        // Windows' own folders and a drive alone stay; forward slashes and `\\?\` too.
        assert_eq!(
            scrub(
                r"C:\Program Files (x86)\Tools\x.dll, C:\, e:/Work/plan.docx, \\?\F:\a",
                &who,
                true
            ),
            r"C:\Program Files (x86)\***\***.dll, C:\, e:/***/***.docx, \\?\F:\***"
        );
        // Windows' own files stay: a crash line names the module.
        assert_eq!(
            scrub(
                r"crashed at c:\windows\System32\ntdll.dll+0x1A2B",
                &who,
                true
            ),
            r"crashed at c:\windows\System32\ntdll.dll+0x1A2B"
        );
        // Other names in the Windows folder don't: a relative path taken from System32 (#1409).
        assert_eq!(
            scrub(
                r"shell window for C:\Windows\system32\2025\private: not found",
                &who,
                true
            ),
            r"shell window for C:\Windows\system32\***\***: not found"
        );
        assert_eq!(
            scrub(
                r"C:\Windows\WinSxS\amd64_x_31bf\comctl32.dll, C:\Windows\Fonts\Mine.ttf",
                &who,
                true
            ),
            r"C:\Windows\WinSxS\***\comctl32.dll, C:\Windows\Fonts\***.ttf"
        );
        // Two paths in a line: the second is masked too, not taken as part of the first.
        assert_eq!(
            scrub(r"copied D:\a\x.txt to E:\b\y.txt", &who, true),
            r"copied D:\***\***.txt to E:\***\***.txt"
        );
        // Debug-printed, with doubled backslashes.
        assert_eq!(
            scrub(r#"path: "D:\\data\\x""#, &who, true),
            r#"path: "D:\\***\\***""#
        );
        // Other accounts' folders are masked below `<user>`.
        assert_eq!(
            scrub(r"C:\Users\bob\Documents\plan.docx", &who, true),
            r"C:\Users\<user>\Documents\***.docx"
        );
        // A colon inside a word is no drive (URLs, source lines, drive letters in prose).
        assert_eq!(
            scrub(
                "https://github.com/a/b ERROR src/window.rs:1572 P: not registered",
                &who,
                true
            ),
            "https://github.com/a/b ERROR src/window.rs:1572 P: not registered"
        );
        // Without masking, names stay.
        assert_eq!(scrub(r"D:\data\edge", &who, false), r"D:\data\edge");
    }

    /// A second drive path in the same line, after a space or glued on, was left readable
    /// (#1646): the visit log prints a rename as `old -> new`.
    #[test]
    fn masks_a_drive_path_that_follows_another() {
        let who = alice();
        assert_eq!(
            scrub(
                r"UPDATEDIR x1 (D:\aa\bb\cc -> D:\dd\ee\ff.xlsx)",
                &who,
                true
            ),
            r"UPDATEDIR x1 (D:\***\***\*** -> D:\***\***\***.xlsx)"
        );
        assert_eq!(
            scrub(r"seen D:\aa\bb\cc\d:\dd\ee\ff.xlsx here", &who, true),
            r"seen D:\***\***\***\d:\***\***\***.xlsx here"
        );
        // Nothing else changes: times, URLs, a drive alone, `\\?\`, IPv6, source lines.
        assert_eq!(
            scrub(
                "12:30 https://github.com/a/b [fe80::1]:80 x.rs:12",
                &who,
                true
            ),
            "12:30 https://github.com/a/b [fe80::1]:80 x.rs:12"
        );
        assert_eq!(scrub(r"at C:\", &who, true), r"at C:\");
        assert_eq!(scrub(r"at \\?\E:\aa", &who, true), r"at \\?\E:\***");
        assert_eq!(
            scrub(r"D:\aa\bb: failed", &who, true),
            r"D:\***\***: failed"
        );
    }

    #[test]
    fn hides_servers() {
        let who = Identity::default();
        assert_eq!(
            scrub(r"listing \\nas\photos\2024 failed", &who, false),
            r"listing \\<server>\photos\2024 failed"
        );
        assert_eq!(
            scrub(r"listing \\nas\photos\2024", &who, true),
            r"listing \\<server>\***\***"
        );
        assert_eq!(
            scrub(r"\\?\UNC\nas\share\x", &who, false),
            r"\\?\UNC\<server>\share\x"
        );
        assert_eq!(
            scrub(
                "connect sftp://bob@files.example.com:2222/home/bob",
                &who,
                true
            ),
            "connect sftp://<server>/***/***"
        );
        assert_eq!(
            scrub("dav https://dav.example.com/files", &who, false),
            "dav https://<server>/files"
        );
        // Update checks: GitHub stays.
        assert_eq!(
            scrub("GET https://api.github.com/repos/x/y/releases", &who, true),
            "GET https://api.github.com/repos/x/y/releases"
        );
        // Device paths and pipes are not servers.
        assert_eq!(
            scrub(r"\\.\pipe\arke.1.x", &who, false),
            r"\\.\pipe\arke.1.x"
        );
        assert_eq!(scrub(r"\\?\C:\x", &who, false), r"\\?\C:\x");
    }

    /// One name at a time: well-known folders and Arke's files stay, the rest is hidden.
    #[test]
    fn masks_a_single_name() {
        assert_eq!(mask_name("Programs"), "Programs");
        assert_eq!(mask_name("arke.exe"), "arke.exe");
        assert_eq!(mask_name("My Tools"), HIDDEN);
        assert_eq!(mask_name("arke-0.13.0.exe"), "***.exe");
        assert_eq!(mask_name(""), "");
    }

    #[test]
    fn missing_or_tiny_values_change_nothing() {
        let who = Identity {
            profile: Some(r"C:\".into()),
            user: Some("a".into()),
            computer: Some(String::new()),
        };
        assert_eq!(scrub(r"a C:\x", &who, false), r"a C:\x");
        assert_eq!(scrub("", &alice(), true), "");
    }
}
