// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Auto-update: look on GitHub Releases (`build_info::RELEASES_REPO`) for a newer version, download
//! the single exe, swap it in and restart.
//!
//! - Channels: stable sees stable only; RC sees RC and stable; nightly sees everything. Versions
//!   compare by SemVer (`0.2.0-nightly.20261110` < `0.2.0-rc.1` < `0.2.0`).
//! - Downloads go to `%LOCALAPPDATA%\Arke\updates` and are installed only with a valid signature
//!   from Arke's update key (`update_sig.rs`); the notes shown about an update are signed too.
//! - Swap: a running exe can be renamed on Windows, so `arke.exe` -> `arke.exe.old` and the new one
//!   becomes `arke.exe`, rolled back on failure. Then start the new one
//!   (`--after-update <old pid>`, which waits for this process to exit before taking over
//!   residency) and exit; `.old` is deleted on next start.
//! - Linux: the release has a tarball per architecture (`packaging/linux/bundle.sh`); the program
//!   is taken out of it and swapped in the same way. A copy a distribution package installed
//!   ([`package_manager`]) leaves updates to that package manager.
//! - Network and file work run on background threads; the UI only reads [`UpdateState`].
//! - With automatic updates on, a found version downloads in the background and goes in at the
//!   next restart (`update_quiet.rs`); this file is the manual flow and the pieces both share.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use gpui::{App, Global};
use rust_i18n::t;
use sha2::{Digest, Sha256};

use crate::build_info::{self, Channel};

/// Argument for the new version's launch, followed by the old pid (waits for it to exit before
/// taking over).
pub(crate) const AFTER_UPDATE_ARG: &str = "--after-update";

// ───────────────────────── Version ─────────────────────────

/// SemVer, only as much as comparison needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    core: (u64, u64, u64),
    pre: Vec<String>,
}

impl Version {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches('v');
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, p.split('.').map(str::to_string).collect()),
            None => (text, Vec::new()),
        };
        let mut parts = core.split('.').map(str::parse::<u64>);
        let (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        Some(Self {
            core: (a, b, c),
            pre,
        })
    }

    /// Channel of this version (from the pre-release tag).
    pub(crate) fn channel(&self) -> Channel {
        match self.pre.first().map(String::as_str) {
            None => Channel::Stable,
            Some("rc") => Channel::Rc,
            Some(_) => Channel::Nightly,
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| {
            // No pre-release tag ranks higher; otherwise compare segment by segment (numbers
            // numerically).
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if order != Ordering::Equal {
                            return order;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            }
        })
    }
}

// ───────────────────────── Releases ─────────────────────────

/// Why checking, downloading or installing an update failed. Display is the text shown in
/// Settings > About.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UpdateError {
    /// This build has no release repository to check.
    #[error("{}", t!("update.no_source"))]
    NoSource,
    /// This build's own version does not parse.
    #[error("version")]
    BadVersion,
    /// `LOCALAPPDATA` is not set, so there is nowhere to download to.
    #[error("LOCALAPPDATA")]
    NoUpdatesDir,
    /// The release list or a file could not be fetched.
    #[error(transparent)]
    Http(#[from] crate::platform::http::HttpError),
    /// A download file could not be created, read or moved.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The download does not match its published SHA-256.
    #[error("{}", t!("update.bad_hash"))]
    BadHash,
    /// The download has no signature from Arke's update key, or one for another file or version
    /// (`update_sig.rs`): not installed.
    #[error("{}", t!("update.bad_signature"))]
    BadSignature,
    /// The running exe could not be swapped for the new one.
    #[error("{}", t!("update.cannot_replace", error = .0))]
    Replace(#[source] std::io::Error),
    /// The new exe didn't start, so the running version went back in place.
    #[error("{}", t!("update.rolled_back", error = .0))]
    NotStarted(#[source] std::io::Error),
}

/// A newer release on GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Release {
    pub(crate) version: String,
    /// Download URL and size of the single exe
    pub(crate) exe_url: String,
    pub(crate) exe_name: String,
    pub(crate) size: u64,
    /// `.sha256` download URL, if any
    pub(crate) sha_url: Option<String>,
    /// `.minisig` download URL: the signature the download must have (`update_sig.rs`)
    pub(crate) sig_url: String,
    /// Release notes (Markdown) and web page
    pub(crate) notes: String,
    pub(crate) page: String,
}

/// Suffix of this build's release asset: `arke-<version>.exe` is x64, `arke-<version>-arm64.exe`
/// is ARM64 (the names `cargo xtask build` gives them).
pub(crate) const ARCH_SUFFIX: &str = if cfg!(target_arch = "aarch64") {
    "-arm64"
} else {
    ""
};

/// Whether `name` is the release asset for `version` that ends in `suffix` (what follows
/// `arke-<version>`: `.exe`, `-arm64-setup.exe`, `-linux-x86_64.tar.gz`, see [`asset_suffix`]).
fn is_exe_for(name: &str, version: &str, suffix: &str) -> bool {
    name.eq_ignore_ascii_case(&format!("arke-{version}{suffix}"))
}

/// The end of a Linux release tarball's name; the program in it is [`TARBALL_PROGRAM`].
const TARBALL_EXTENSION: &str = ".tar.gz";

/// The program inside a release tarball (`packaging/linux/bundle.sh` lays it out).
const TARBALL_PROGRAM: &str = "arke.app/bin/arke";

/// The video host inside a release tarball, which goes beside the program (`video_host.rs`).
const TARBALL_VIDEO_HOST: &str = "arke.app/bin/arke-video-host";

/// Whether a downloaded update is a release tarball rather than the program itself.
pub(crate) fn is_tarball(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(TARBALL_EXTENSION))
}

/// Added to the asset name for the installer (`installer/arke.iss`): `arke-<version>-setup.exe`,
/// `arke-<version>-arm64-setup.exe`.
const SETUP_SUFFIX: &str = "-setup";

/// Pick from the GitHub releases list the newest one visible on this channel, newer than `current`,
/// with an exe for this architecture: the installer when the installer put this copy here (it
/// keeps Settings > Apps up to date and can write to Program Files), else the single exe.
pub(crate) fn pick(json: &str, channel: Channel, current: &Version) -> Option<Release> {
    pick_for(json, channel, current, &asset_suffix())
}

/// Whether the installer put the running exe where it is (its uninstaller sits next to it).
pub(crate) fn installed_by_setup() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| std::env::current_exe().is_ok_and(|exe| setup_install_at(&exe)))
}

/// Whether `exe` is an installed copy: Inno Setup's `unins000.exe` is in the same folder.
pub(crate) fn setup_install_at(exe: &Path) -> bool {
    exe.parent()
        .is_some_and(|dir| dir.join(SETUP_UNINSTALLER).is_file())
}

/// The uninstaller Inno Setup leaves next to the exe.
pub(crate) const SETUP_UNINSTALLER: &str = "unins000.exe";

/// Whether a downloaded update is the installer rather than the exe itself.
pub(crate) fn is_setup(path: &Path) -> bool {
    path.file_stem()
        .is_some_and(|stem| stem.to_string_lossy().ends_with(SETUP_SUFFIX))
}

/// [`pick`] for the architecture whose assets end in `suffix`.
fn pick_for(json: &str, channel: Channel, current: &Version, suffix: &str) -> Option<Release> {
    let list: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut best: Option<(Version, Release)> = None;
    for item in list.as_array()? {
        if item["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(version) = item["tag_name"].as_str().and_then(Version::parse) else {
            continue;
        };
        if version.channel() > channel || version <= *current {
            continue;
        }
        if best.as_ref().is_some_and(|(v, _)| *v >= version) {
            continue;
        }
        let assets = item["assets"].as_array().cloned().unwrap_or_default();
        let tag = item["tag_name"].as_str().unwrap_or_default();
        let tag = tag.strip_prefix('v').unwrap_or(tag);
        let exe = assets.iter().find(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| is_exe_for(n, tag, suffix))
        });
        let Some(exe) = exe else {
            continue;
        };
        let exe_name = exe["name"].as_str().unwrap_or_default().to_string();
        let sha_url = assets
            .iter()
            .find(|a| a["name"].as_str() == Some(&format!("{exe_name}.sha256")))
            .and_then(|a| a["browser_download_url"].as_str())
            .map(str::to_string);
        let exe_url = exe["browser_download_url"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let release = Release {
            version: item["tag_name"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches('v')
                .to_string(),
            sig_url: format!("{exe_url}.minisig"),
            exe_url,
            exe_name,
            size: exe["size"].as_u64().unwrap_or(0),
            sha_url,
            notes: item["body"].as_str().unwrap_or_default().to_string(),
            page: item["html_url"].as_str().unwrap_or_default().to_string(),
        };
        best = Some((version, release));
    }
    best.map(|(_, r)| r)
}

/// Check once (background thread): `Ok(None)` means up to date.
pub(crate) fn check(channel: Channel) -> Result<Option<Release>, UpdateError> {
    let repo = build_info::RELEASES_REPO;
    if repo.is_empty() {
        return Err(UpdateError::NoSource);
    }
    let current = Version::parse(build_info::VERSION).ok_or(UpdateError::BadVersion)?;
    let found = match routed_text(
        &format!("https://api.github.com/repos/{repo}/releases?per_page=30"),
        &["Accept: application/vnd.github+json"],
    ) {
        Ok(json) => pick(&json, channel, &current),
        // The API allows 60 requests an hour per address without signing in, soon used up
        // where many people share one (a school, an office, a café) (#183).
        Err(crate::platform::http::HttpError::Status(403 | 429)) => {
            log::info!("update check: GitHub API limit reached, reading the releases feed");
            let feed = routed_text(&format!("https://github.com/{repo}/releases.atom"), &[])?;
            pick_from_feed(&feed, repo, channel, &current)
        }
        Err(err) => return Err(err.into()),
    };
    Ok(found.map(|release| with_signed_notes(release, repo)))
}

/// Release asset name of the notes Arke shows about `version` (`cargo xtask publish` signs it).
fn notes_asset(version: &str) -> String {
    format!("arke-{version}-notes.md")
}

/// `release` with the notes from the signed notes file instead of the release's text, which
/// nothing vouches for; without a valid signature, no notes (the release page is a click away).
fn with_signed_notes(mut release: Release, repo: &str) -> Release {
    let asset = notes_asset(&release.version);
    let url = format!(
        "https://github.com/{repo}/releases/download/v{}/{asset}",
        release.version
    );
    release.notes = match signed_text(&url, &asset, &release.version) {
        Ok(notes) => notes,
        Err(err) => {
            log::info!("update notes not shown: {err}");
            String::new()
        }
    };
    release
}

/// The text at `url` (release asset `asset` of `version`), once its signature (`<url>.minisig`)
/// checks out. Blocks on the network: background thread.
pub(crate) fn signed_text(url: &str, asset: &str, version: &str) -> Result<String, UpdateError> {
    let text = routed_text(url, &[])?;
    let signature = signature_at(&format!("{url}.minisig"))?;
    if let Err(err) = crate::update_sig::verify(text.as_bytes(), &signature, asset, version) {
        log::warn!("{asset}: {err}");
        return Err(UpdateError::BadSignature);
    }
    Ok(text)
}

/// GETs `url` (a GitHub address) through the update route (`update_route.rs`), or from GitHub
/// directly when that fails.
fn routed_text(url: &str, headers: &[&str]) -> Result<String, crate::platform::http::HttpError> {
    crate::update_route::fetch(url, |url, proxy| {
        crate::platform::http::get_text_via(url, headers, proxy)
    })
}

/// A `.minisig` file's text; a missing one is an unsigned file.
fn signature_at(url: &str) -> Result<String, UpdateError> {
    signature_from(routed_text(url, &[]))
}

/// [`signature_at`] straight from GitHub.
fn signature_direct(url: &str) -> Result<String, UpdateError> {
    signature_from(crate::platform::http::get_text(url, &[]))
}

fn signature_from(
    got: Result<String, crate::platform::http::HttpError>,
) -> Result<String, UpdateError> {
    match got {
        Ok(text) => Ok(text),
        Err(crate::platform::http::HttpError::Status(404)) => Err(UpdateError::BadSignature),
        Err(err) => Err(err.into()),
    }
}

/// [`pick`] from the releases feed (`releases.atom`): a web page, not the API, so the API's
/// limit doesn't apply. It lists the newest releases, prereleases too, without their files; the
/// files' addresses follow from the tag and the names `cargo xtask build` gives them.
fn pick_from_feed(feed: &str, repo: &str, channel: Channel, current: &Version) -> Option<Release> {
    pick_from_feed_for(feed, repo, channel, current, &asset_suffix())
}

fn pick_from_feed_for(
    feed: &str,
    repo: &str,
    channel: Channel,
    current: &Version,
    suffix: &str,
) -> Option<Release> {
    let tag_page = format!("https://github.com/{repo}/releases/tag/");
    let mut best: Option<(Version, Release)> = None;
    for entry in feed.split("<entry>").skip(1) {
        let Some(at) = entry.find(&tag_page) else {
            continue;
        };
        let tag = &entry[at + tag_page.len()..];
        let tag = &tag[..tag.find('"').unwrap_or(tag.len())];
        let Some(version) = Version::parse(tag) else {
            continue;
        };
        if version.channel() > channel
            || version <= *current
            || best.as_ref().is_some_and(|(v, _)| *v >= version)
        {
            continue;
        }
        let number = tag.strip_prefix('v').unwrap_or(tag);
        let exe_name = format!("arke-{number}{suffix}");
        let exe_url = format!("https://github.com/{repo}/releases/download/{tag}/{exe_name}");
        let content = entry
            .split_once("<content type=\"html\">")
            .and_then(|(_, rest)| rest.split_once("</content>"))
            .map_or("", |(content, _)| content);
        // A release can ship for Windows alone (Linux is in RCs only until it leaves preview):
        // a tarball is there only when the page's download table links it.
        if suffix.ends_with(TARBALL_EXTENSION) && !content.contains(&exe_name) {
            continue;
        }
        let release = Release {
            version: number.to_owned(),
            sha_url: Some(format!("{exe_url}.sha256")),
            sig_url: format!("{exe_url}.minisig"),
            exe_url,
            exe_name,
            // Not in the feed: the download tells it.
            size: 0,
            notes: notes_from_feed(content),
            page: format!("{tag_page}{tag}"),
        };
        best = Some((version, release));
    }
    best.map(|(_, r)| r)
}

/// The release notes from the feed (escaped HTML GitHub made from the Markdown) back as the
/// Markdown the notes page reads: headings and list items as text, links and other markup
/// dropped.
fn notes_from_feed(content: &str) -> String {
    // Escaped twice: the HTML in the XML, and text in the HTML. `&amp;` last each time.
    let unescape = |s: &str| {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
    };
    let html = unescape(content);
    let text = |s: &str| {
        let mut out = String::new();
        let mut in_tag = false;
        for c in s.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
        unescape(out.trim())
    };
    let mut notes = String::new();
    let mut rest = html.as_str();
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let (tag, close) = if rest.starts_with("<h3") {
            ("### ", "</h3>")
        } else if rest.starts_with("<li") {
            ("- ", "</li>")
        } else {
            rest = &rest[1..];
            continue;
        };
        let end = rest.find(close).unwrap_or(rest.len());
        let body = &rest[rest.find('>').map_or(0, |i| i + 1).min(end)..end];
        if tag == "### " && !notes.is_empty() {
            notes.push('\n');
        }
        notes.push_str(tag);
        notes.push_str(&text(body));
        notes.push('\n');
        if tag == "### " {
            notes.push('\n');
        }
        rest = &rest[end..];
    }
    notes
}

pub(crate) fn updates_dir() -> Option<PathBuf> {
    crate::paths::updates_dir()
}

/// The extension of the release asset `name` (or of the assets ending in `name`): what `.part`
/// stands in for while it downloads.
fn asset_extension(name: &str) -> &'static str {
    if name.ends_with(TARBALL_EXTENSION) {
        TARBALL_EXTENSION
    } else {
        ".exe"
    }
}

/// Where `target` downloads to until it is complete: `arke-0.5.0.part` for `arke-0.5.0.exe`,
/// `arke-0.5.0-linux-x86_64.part` for `arke-0.5.0-linux-x86_64.tar.gz`.
fn part_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let stem = name.strip_suffix(asset_extension(&name)).unwrap_or(&name);
    target.with_file_name(format!("{stem}.part"))
}

/// Download the new version (background thread) and verify SHA-256. `progress(downloaded, total)`.
pub(crate) fn download(
    release: &Release,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, UpdateError> {
    let dir = updates_dir().ok_or(UpdateError::NoUpdatesDir)?;
    download_to(&dir, release, &mut |done, total| {
        progress(done, total);
        true
    })
}

/// [`download`] into `dir`, continuing the partial download (`.part`) an earlier try left;
/// partial downloads of other versions are stale and go. `progress` returns `false` to stop.
pub(crate) fn download_to(
    dir: &Path,
    release: &Release,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> Result<PathBuf, UpdateError> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(&release.exe_name);
    let part = part_path(&target);
    for entry in std::fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "part") && path != part {
            let _ = std::fs::remove_file(path);
        }
    }
    // Through the route first; a route that hands out something else (a mirror's error page
    // with status 200) gets one more try straight from GitHub.
    let mut direct = false;
    let (bytes, signature) = loop {
        {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&part)?;
            if direct {
                crate::platform::http::get_resumed_via(
                    &release.exe_url,
                    &mut file,
                    progress,
                    None,
                )?;
            } else {
                crate::update_route::fetch(&release.exe_url, |url, proxy| {
                    crate::platform::http::get_resumed_via(url, &mut file, progress, proxy)
                })?;
            }
        }
        // Nothing is installed without Arke's signature for this very file and version.
        let signature = if direct {
            signature_direct(&release.sig_url)?
        } else {
            signature_at(&release.sig_url)?
        };
        let bytes = std::fs::read(&part)?;
        match crate::update_sig::verify(&bytes, &signature, &release.exe_name, &release.version) {
            Ok(()) => break (bytes, signature),
            Err(err) => {
                log::warn!("{}: {err}", release.exe_name);
                let _ = std::fs::remove_file(&part);
                match crate::update_route::last() {
                    Some(crate::update_route::Used::Route(host)) if !direct => {
                        crate::update_route::fell_back(&host, &err.to_string());
                        direct = true;
                    }
                    _ => return Err(UpdateError::BadSignature),
                }
            }
        }
    };
    if let Some(sha_url) = &release.sha_url {
        let expected = routed_text(sha_url, &[])?;
        let expected = expected
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase();
        let actual = arke_core::format::hex(&Sha256::digest(&bytes));
        if actual != expected {
            let _ = std::fs::remove_file(&part);
            return Err(UpdateError::BadHash);
        }
    }
    // The signature stays with the file: it is checked again before the file goes in or runs
    // ([`check_download`]), however long it waits here.
    let _ = std::fs::remove_file(&target);
    std::fs::write(signature_path(&target), signature)?;
    std::fs::rename(&part, &target)?;
    Ok(target)
}

/// Where a download's signature is kept with it: `<file>.minisig`.
pub(crate) fn signature_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".minisig");
    PathBuf::from(name)
}

/// Deletes a download and the signature kept with it.
pub(crate) fn remove_download(file: &Path) {
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_file(signature_path(file));
}

/// A download that passed [`check_download`], held open until this is dropped: while it is,
/// nothing can write, rename or delete the file, so what goes in or runs is what was checked.
pub(crate) struct Checked {
    _file: std::fs::File,
}

/// Checks the download `file` against the signature kept with it, right before it goes in or runs
/// (and at startup, for one kept from before), as when it was downloaded: Arke's own, for the
/// version its name says. A file that doesn't pass is deleted. Reads the whole file: background
/// thread.
pub(crate) fn check_download(file: &Path) -> Result<Checked, UpdateError> {
    check_download_with(file, &asset_suffix(), &crate::update_sig::verify)
}

/// What [`crate::update_sig::verify`] does: whether a signature is for these bytes, asset and
/// version.
type Verify<'a> = &'a dyn Fn(&[u8], &str, &str, &str) -> Result<(), crate::update_sig::SigError>;

/// [`check_download`] for downloads named with `suffix`, signatures checked by `verify`.
fn check_download_with(file: &Path, suffix: &str, verify: Verify) -> Result<Checked, UpdateError> {
    use std::io::Read as _;
    let checked = (|| {
        let name = file.file_name().and_then(|n| n.to_str())?;
        let version = downloaded_number(name, suffix)?;
        let signature = std::fs::read_to_string(signature_path(file)).ok()?;
        let mut held = open_held(file).ok()?;
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes).ok()?;
        match verify(&bytes, &signature, name, version) {
            Ok(()) => Some(held),
            Err(err) => {
                log::warn!("update: {name} kept for later isn't signed for it: {err}");
                None
            }
        }
    })();
    if let Some(held) = checked {
        Ok(Checked { _file: held })
    } else {
        remove_download(file);
        Err(UpdateError::BadSignature)
    }
}

/// `file` open for reading, which others may do too (Windows does to run it), but not write,
/// rename or delete it while it is open.
fn open_held(file: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `FILE_SHARE_READ`, and no other sharing.
        const SHARE_READ: u32 = 1;
        options.share_mode(SHARE_READ);
    }
    options.open(file)
}

/// Replace the running exe (background thread): `arke.exe` -> `arke.exe.old`, the new one becomes
/// `arke.exe`. Returns the new exe's path.
pub(crate) fn install(new_exe: &Path) -> Result<PathBuf, UpdateError> {
    // The installer replaces the exe itself when it runs (`restart`), checked then.
    if is_setup(new_exe) {
        return Ok(new_exe.to_path_buf());
    }
    let checked = check_download(new_exe)?;
    let me = put_in(new_exe)?;
    drop(checked);
    remove_download(new_exe);
    Ok(me)
}

/// The swap of [`install`] alone, for a download that just passed [`check_download`] and is still
/// held by it. The download stays, so [`roll_back`] undoes all of it. Returns the new exe's path.
pub(crate) fn put_in(new_exe: &Path) -> Result<PathBuf, UpdateError> {
    let me = crate::paths::own_exe()?;
    swap_in(new_exe, &me)?;
    Ok(me)
}

/// The file steps that put a new program in place ([`swap_in`]) or take it back ([`roll_back`]).
/// Tests fail one of them on purpose: whichever fails, a program is left at its place (#2169).
trait SwapSteps {
    fn copy(&self, from: &Path, to: &Path) -> std::io::Result<()>;
    /// Renames `from` to `to`, replacing `to` when it is there.
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()>;
}

/// [`SwapSteps`] on the disk.
struct DiskSteps;

impl SwapSteps for DiskSteps {
    fn copy(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::copy(from, to).map(|_| ())
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }
}

/// Puts `new_exe` where `exe` is, keeping the old one as `.old`. The slow copy goes to a file next
/// to it first, so what's left between the two renames is a moment, not the copy: this also runs
/// while Windows shuts down, which may end Arke at any point. A release tarball gives its program
/// ([`TARBALL_PROGRAM`]) and the video host beside it ([`TARBALL_VIDEO_HOST`]); the rest of it
/// (icons, menu entry, license texts) is install.sh's.
///
/// Every way of updating the program file goes through here and [`roll_back`]: whatever step
/// fails, `exe` is there afterwards, the new version or the one from before ([`keep_program`]).
fn swap_in(new_exe: &Path, exe: &Path) -> Result<(), UpdateError> {
    swap_in_with(&DiskSteps, new_exe, exe)
}

/// [`swap_in`] through `steps`.
fn swap_in_with(steps: &dyn SwapSteps, new_exe: &Path, exe: &Path) -> Result<(), UpdateError> {
    let mut staged = exe.as_os_str().to_owned();
    staged.push(".new");
    let staged = PathBuf::from(staged);
    let copied = if is_tarball(new_exe) {
        extract_program(new_exe, TARBALL_PROGRAM, &staged)
    } else {
        steps.copy(new_exe, &staged)
    };
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&staged);
        keep_program(steps, exe);
        return Err(UpdateError::Replace(e));
    }
    let old = old_path(exe);
    // The program can be gone before anything here touched it: a security program took it, or an
    // update before this one couldn't put it back (#2169). Then nothing is set aside: the new
    // version goes where the program was, and `.old` (the version running now, when it is that)
    // stays where it is, to come back should even that fail.
    let set_aside = if exe.exists() {
        free_old(&old);
        steps.rename(exe, &old)
    } else {
        Err(std::io::ErrorKind::NotFound.into())
    };
    match set_aside {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::warn!(
                "update: {} was missing; the new version goes in its place",
                exe.display()
            );
        }
        Err(e) => {
            let _ = std::fs::remove_file(&staged);
            return Err(UpdateError::Replace(e));
        }
    }
    if let Err(e) = steps.rename(&staged, exe) {
        // Couldn't place it: the version from before goes back and things are as they were.
        let _ = std::fs::remove_file(&staged);
        keep_program(steps, exe);
        return Err(UpdateError::Replace(e));
    }
    if is_tarball(new_exe) {
        swap_in_video_host(new_exe, exe);
    }
    Ok(())
}

/// After a step of an update failed: makes sure the program `exe` is there. When it is gone, the
/// version set aside as `.old` comes back, by a rename or else by a copy (a security program
/// reading it may hold it against renames). Returns whether `exe` is there now.
///
/// When even that fails, nothing would start in its place, and File Explorer would answer every
/// folder opened with "Class not registered" (#2169): [`program_lost`] gives folders back to it.
fn keep_program(steps: &dyn SwapSteps, exe: &Path) -> bool {
    if exe.exists() {
        return true;
    }
    let old = old_path(exe);
    let back = steps.rename(&old, exe).or_else(|renamed| {
        log::warn!(
            "update: the version from before couldn't be renamed back ({renamed}), copying it"
        );
        steps.copy(&old, exe)
    });
    match back {
        Ok(()) => {
            log::warn!(
                "update: {} was gone; the version from before is back",
                exe.display()
            );
            true
        }
        Err(err) => {
            log::error!(
                "update: {} is gone and the version from before can't come back: {err}",
                exe.display()
            );
            program_lost(exe);
            false
        }
    }
}

/// The program `exe` is gone for good ([`keep_program`]). When it is this very Arke's and folders
/// open in it, File Explorer opens them again, as removing Arke does; the setting stays on, so the
/// next Arke that starts (installed again) registers itself again. Any other path (tests use
/// folders of their own) is left alone.
fn program_lost(exe: &Path) {
    if crate::paths::own_exe().ok().as_deref() != Some(exe) {
        return;
    }
    crate::platform::takeover::give_back_for_missing(exe);
}

/// Puts the tarball's video host beside the program `exe` just put in place, so the two speak
/// the same protocol. A host running meanwhile keeps the file it started from. A tarball without
/// one leaves things as they are, and a failure costs only videos (logged).
fn swap_in_video_host(tarball: &Path, exe: &Path) {
    let host = exe.with_file_name("arke-video-host");
    let staged = exe.with_file_name("arke-video-host.new");
    let placed = extract_program(tarball, TARBALL_VIDEO_HOST, &staged)
        .and_then(|()| std::fs::rename(&staged, &host));
    match placed {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("update: can't put the new video host in place: {e}"),
    }
    let _ = std::fs::remove_file(&staged);
}

/// Writes the program `member` of the release tarball `tarball` to `to`, executable.
fn extract_program(tarball: &Path, member: &str, to: &Path) -> std::io::Result<()> {
    let file = std::fs::File::open(tarball)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    for entry in archive.entries()? {
        let mut entry = entry?;
        // `tar` run as `tar -C dir -czf x .` names it `./arke.app/bin/arke`.
        let is_program = entry.header().entry_type().is_file()
            && entry
                .path()?
                .components()
                .filter(|c| *c != std::path::Component::CurDir)
                .eq(Path::new(member).components());
        if !is_program {
            continue;
        }
        let mut out = std::fs::File::create(to)?;
        std::io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            out.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        return out.sync_all();
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("{member} is not in the download"),
    ))
}

fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// Frees the name `old` ([`old_path`]). A program still running from it (a menu command's window,
/// left from before the last update) can't be deleted, but it can be renamed and runs on (#1739).
fn free_old(old: &Path) {
    if std::fs::remove_file(old).is_ok() || !old.exists() {
        return;
    }
    let aside = (1..100).map(|n| {
        let mut name = old.as_os_str().to_owned();
        name.push(n.to_string());
        PathBuf::from(name)
    });
    for name in aside {
        if !name.exists() && std::fs::rename(old, &name).is_ok() {
            return;
        }
    }
}

/// Deletes what earlier updates left of the program `exe`: `.old` and what [`free_old`] moved
/// aside, and `.kept` by the installer (`installer/arke.iss`). What still runs stays until the
/// next start.
fn delete_old(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let left = entry.file_name().to_str().is_some_and(|n| {
            n.strip_prefix(name).is_some_and(|rest| {
                [".old", ".kept"].iter().any(|kind| {
                    rest.strip_prefix(kind)
                        .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                })
            })
        });
        if left {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// At startup (background thread): delete the old programs beside this one ([`delete_old`]) and
/// what the updates folder holds for
/// this version or older (the update that ran, or one overtaken). Returns a download for a newer
/// version, waiting to be installed (downloaded in the background before a restart).
pub(crate) fn clean_up_old() -> Option<PathBuf> {
    if let Ok(me) = crate::paths::own_exe() {
        delete_old(&me);
    }
    let current = Version::parse(build_info::VERSION)?;
    let (dir, suffix) = (updates_dir()?, asset_suffix());
    *FAILED_SETUPS.lock() = failed_setups(&dir, &current, &suffix);
    let pending = keep_pending(&dir, &current, &suffix)?;
    // Waits for a restart only if it is still what was downloaded.
    check_download(&pending).ok().map(|_| pending)
}

/// The versions newer than this one whose installer failed here, as found at startup.
static FAILED_SETUPS: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// Whether the installer of `version` failed before this Arke started.
pub(crate) fn setup_failed_on(version: &str) -> bool {
    FAILED_SETUPS.lock().iter().any(|v| v == version)
}

/// The version a mark in the updates folder says the installer failed on: the download's name and
/// `.failed` (`installer/arke.iss`, `AfterFailure`).
fn failed_number<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    downloaded_number(name.strip_suffix(".failed")?, suffix)
}

/// The versions newer than `current` with such a mark in `dir`.
fn failed_setups(dir: &Path, current: &Version, suffix: &str) -> Vec<String> {
    let versions: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(failed_number(e.file_name().to_str()?, suffix)?.to_owned()))
        .filter(|n| Version::parse(n).is_some_and(|v| v > *current))
        .collect();
    for version in &versions {
        log::warn!(
            "update: the installer of {version} failed, see {}",
            setup_failed_log().map_or_else(
                || "setup-failed.log".to_owned(),
                |log| log.display().to_string()
            )
        );
    }
    versions
}

/// What follows `arke-<version>` in the name of the asset this copy updates from: on Windows the
/// exe (`.exe`, `-arm64.exe`), or the installer's (`-setup.exe`) when the installer put it here;
/// elsewhere the tarball for this system and processor (`-linux-x86_64.tar.gz`).
pub(crate) fn asset_suffix() -> String {
    if !cfg!(windows) {
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        format!("-{os}-{arch}{TARBALL_EXTENSION}")
    } else if installed_by_setup() {
        format!("{ARCH_SUFFIX}{SETUP_SUFFIX}.exe")
    } else {
        format!("{ARCH_SUFFIX}.exe")
    }
}

/// The version a finished download in the updates folder is for, if it is one for this copy
/// (`arke-<version><suffix>`).
pub(crate) fn downloaded_version(name: &str, suffix: &str) -> Option<Version> {
    downloaded_number(name, suffix).and_then(Version::parse)
}

/// [`downloaded_version`] as written in the name (`0.4.0-rc.2`).
pub(crate) fn downloaded_number<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let version = name.strip_prefix("arke-")?.strip_suffix(suffix)?;
    // `arke-0.4.0-setup.exe` is no single exe of a version `0.4.0-setup`.
    if version.ends_with(SETUP_SUFFIX) || version.ends_with("-arm64") {
        return None;
    }
    Some(version)
}

/// [`clean_up_old`] in `dir`: keeps the newest finished download newer than `current` and its
/// partial download, and the marks of newer versions that failed; deletes the rest.
fn keep_pending(dir: &Path, current: &Version, suffix: &str) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    let newest = entries
        .iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            downloaded_version(name, suffix)
                .filter(|v| v > current)
                .map(|v| (v, p))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, p)| p.clone());
    for path in &entries {
        // A partial download of a newer version is continued by the next try.
        let partial_newer = path.extension().is_some_and(|e| e == "part")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| {
                    downloaded_version(&format!("{s}{}", asset_extension(suffix)), suffix)
                })
                .is_some_and(|v| v > *current);
        let kept_signature = newest.as_ref().is_some_and(|n| *path == signature_path(n));
        let failed_newer = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| failed_number(n, suffix))
            .and_then(Version::parse)
            .is_some_and(|v| v > *current);
        if newest.as_ref() != Some(path) && !partial_newer && !kept_signature && !failed_newer {
            let _ = std::fs::remove_file(path);
        }
    }
    newest
}

/// This process is the new version the updater just started.
static JUST_UPDATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--after-update` was given: the first window brings back the tabs open before the update.
pub(crate) fn mark_just_updated() {
    JUST_UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Where the first window opens: the setting, except right after an update, which brings back the
/// tabs that were open (like a browser), so updating doesn't lose your place.
pub(crate) fn start_location(
    setting: crate::settings::StartLocation,
) -> crate::settings::StartLocation {
    if JUST_UPDATED.load(std::sync::atomic::Ordering::Relaxed) {
        crate::settings::StartLocation::LastSession
    } else {
        setting
    }
}

/// The first window has picked where to start; later windows follow the setting again.
pub(crate) fn start_handled() {
    JUST_UPDATED.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// New version launched by the old one: wait for the old process to exit (up to 15 s) before taking
/// over residency and single instance.
pub(crate) fn wait_for_previous(args: &[String]) {
    let Some(pid) = args
        .windows(2)
        .find(|w| w[0] == AFTER_UPDATE_ARG)
        .and_then(|w| w[1].parse::<u32>().ok())
    else {
        return;
    };
    crate::platform::sys::wait_for_process(pid, std::time::Duration::from_secs(15));
}

// ───────────────────────── Package managers ─────────────────────────

/// Package manager that installed this copy. It owns the exe, so Arke must not replace it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackageManager {
    Scoop,
    Winget,
    /// A `.deb` (Debian, Ubuntu)
    Apt,
    /// An `.rpm` on Fedora, AlmaLinux and their kin
    Dnf,
    /// An `.rpm` on openSUSE
    Zypper,
    /// An Arch Linux package (`.pkg.tar.zst`, or the AUR's `arke-bin`)
    Pacman,
    /// A Nix package in a user's profile (`nix profile`, NixOS or Nix elsewhere): its program is
    /// in the read-only Nix store
    Nix,
    /// A Nix package of NixOS's system configuration
    NixOs,
    /// The AUR's `arke-bin`, which an AUR helper updates
    Aur,
}

impl PackageManager {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Scoop => "Scoop",
            Self::Winget => "winget",
            Self::Apt => "APT",
            Self::Dnf => "DNF",
            Self::Zypper => "zypper",
            Self::Pacman => "pacman",
            Self::Nix => "Nix",
            Self::NixOs => "NixOS",
            Self::Aur => "AUR",
        }
    }

    /// Command that updates Arke through this package manager.
    pub(crate) const fn update_command(self) -> &'static str {
        match self {
            Self::Scoop => "scoop update arke",
            Self::Winget => "winget upgrade Koimsurai.Arke",
            Self::Apt => "sudo apt install --only-upgrade arke",
            Self::Dnf => "sudo dnf upgrade arke",
            Self::Zypper => "sudo zypper update arke",
            Self::Pacman => "sudo pacman -Syu",
            Self::Nix => "nix profile upgrade arke",
            Self::NixOs => "sudo nixos-rebuild switch --upgrade",
            // The usual AUR helpers (yay, paru) take pacman's options.
            Self::Aur => "yay -Syu",
        }
    }

    /// Command that removes Arke through this package manager.
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows' uninstall page shows it")
    )]
    pub(crate) const fn uninstall_command(self) -> &'static str {
        match self {
            Self::Scoop => "scoop uninstall arke",
            Self::Winget => "winget uninstall Koimsurai.Arke",
            Self::Apt => "sudo apt remove arke",
            Self::Dnf => "sudo dnf remove arke",
            Self::Zypper => "sudo zypper remove arke",
            Self::Pacman => "sudo pacman -R arke",
            Self::Nix => "nix profile remove arke",
            Self::NixOs => "sudo nixos-rebuild switch",
            Self::Aur => "sudo pacman -R arke-bin",
        }
    }
}

/// Whether a package manager owns the running exe: on Windows Scoop or winget, judged by where it
/// lives; elsewhere a distribution package ([`packaged_by`]). Cached; the first call reads a file,
/// so `app_main` makes it before the UI thread needs the answer.
pub(crate) fn package_manager() -> Option<PackageManager> {
    static FOUND: std::sync::OnceLock<Option<PackageManager>> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        if !cfg!(windows) {
            let found = packaged_by(&exe, PACKAGED_BY, Path::new("/usr/bin/zypper").exists());
            if found == Some(PackageManager::Nix) {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                return Some(nix_install(
                    &exe,
                    Path::new("/etc/NIXOS").exists(),
                    &nix_profiles(home.as_deref()),
                ));
            }
            return found;
        }
        let scoop_roots = ["SCOOP", "SCOOP_GLOBAL"]
            .iter()
            .filter_map(|var| std::env::var_os(var).map(PathBuf::from))
            .collect::<Vec<_>>();
        package_manager_for(&exe, &scoop_roots)
    })
}

/// Arke's own package repositories (github.com/Koimsurai/arke-packages): how to add them.
pub(crate) const REPOSITORY_URL: &str = "https://github.com/Koimsurai/arke-packages#readme";

/// Whether this Arke is one of its releases' own packages, installed with no Arke package
/// repository set up: its package manager then never sees a new version. A distribution's own
/// package (built with `ARKE_PACKAGED_BY`) comes from that distribution's repository. Cached.
pub(crate) fn repository_missing() -> bool {
    static MISSING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MISSING.get_or_init(|| {
        PACKAGED_BY.is_none()
            && package_manager().is_some_and(|manager| !has_repository(manager, Path::new("/")))
    })
}

/// Whether `manager`'s configuration under `root` names Arke's package repositories, as their
/// instructions add them. `true` for a manager they don't serve.
fn has_repository(manager: PackageManager, root: &Path) -> bool {
    let names = |file: &Path| {
        std::fs::read_to_string(file).is_ok_and(|text| text.contains("arke-packages"))
    };
    let any_in = |dir: &str| {
        std::fs::read_dir(root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| names(&entry.path()))
    };
    match manager {
        PackageManager::Apt => {
            any_in("etc/apt/sources.list.d") || names(&root.join("etc/apt/sources.list"))
        }
        PackageManager::Dnf => any_in("etc/yum.repos.d"),
        PackageManager::Zypper => any_in("etc/zypp/repos.d"),
        PackageManager::Pacman => names(&root.join("etc/pacman.conf")),
        PackageManager::Scoop
        | PackageManager::Winget
        | PackageManager::Nix
        | PackageManager::NixOs
        | PackageManager::Aur => true,
    }
}

/// The user's Nix profiles under `home`, where `nix profile` (and `nix-env`) install.
fn nix_profiles(home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    vec![
        home.join(".nix-profile"),
        home.join(".local/state/nix/profile"),
    ]
}

/// Who updates an Arke from the Nix store: NixOS's configuration, unless the program is the one
/// a user's profile (`profiles`) runs, or the system isn't NixOS (`nixos`).
fn nix_install(exe: &Path, nixos: bool, profiles: &[PathBuf]) -> PackageManager {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let in_profile = profiles.iter().any(|profile| {
        std::fs::canonicalize(profile.join("bin/arke")).is_ok_and(|program| program == exe)
    });
    if nixos && !in_profile {
        PackageManager::NixOs
    } else {
        PackageManager::Nix
    }
}

/// Set when Arke is compiled for a distribution's own package (`ARKE_PACKAGED_BY=rpm cargo build
/// ...`): its updates come from that package manager, never from Arke. The packages Arke's
/// releases have carry the same program as the tarball and say so with [`PACKAGED_BY_FILE`]
/// instead. One of the words [`package_manager_named`] reads.
const PACKAGED_BY: Option<&str> = option_env!("ARKE_PACKAGED_BY");

/// The file a package puts next to its program's `share` folder to name its kind
/// (`/usr/share/arke/packaged-by` for `/usr/bin/arke`; `packaging/linux/nfpm.yaml` writes it).
/// A tarball install has none and updates itself.
const PACKAGED_BY_FILE: &str = "share/arke/packaged-by";

/// The package manager for `exe` on Linux: the one Arke was compiled for (`built`), else the one
/// named in the [`PACKAGED_BY_FILE`] of its prefix. `zypper` tells openSUSE's `.rpm` from
/// Fedora's.
fn packaged_by(exe: &Path, built: Option<&str>, zypper: bool) -> Option<PackageManager> {
    if let Some(word) = built {
        return package_manager_named(word, zypper);
    }
    // Nothing in the Nix store can be replaced, whoever packaged it and whatever it says.
    if exe.starts_with("/nix/store") {
        return Some(PackageManager::Nix);
    }
    let prefix = exe.parent()?.parent()?;
    let word = std::fs::read_to_string(prefix.join(PACKAGED_BY_FILE)).ok()?;
    package_manager_named(&word, zypper)
}

/// The package manager a package kind (`deb`, `rpm`, `archlinux`, as nFPM names them) or a tool
/// (`apt`, `dnf`, `zypper`, `pacman`) stands for.
fn package_manager_named(word: &str, zypper: bool) -> Option<PackageManager> {
    match word.trim() {
        "deb" | "apt" => Some(PackageManager::Apt),
        "rpm" if zypper => Some(PackageManager::Zypper),
        "rpm" | "dnf" => Some(PackageManager::Dnf),
        "zypper" => Some(PackageManager::Zypper),
        "archlinux" | "pacman" => Some(PackageManager::Pacman),
        "aur" => Some(PackageManager::Aur),
        "nix" => Some(PackageManager::Nix),
        _ => None,
    }
}

/// `scoop_roots`: custom Scoop install folders from the SCOOP / SCOOP_GLOBAL variables.
pub(crate) fn package_manager_for(exe: &Path, scoop_roots: &[PathBuf]) -> Option<PackageManager> {
    let path = exe.to_string_lossy().to_lowercase().replace('/', "\\");
    let in_custom_scoop = scoop_roots.iter().any(|root| {
        let root = root.to_string_lossy().to_lowercase().replace('/', "\\");
        let root = root.trim_end_matches('\\');
        !root.is_empty() && path.starts_with(&format!("{root}\\apps\\"))
    });
    if in_custom_scoop || path.contains("\\scoop\\apps\\") {
        Some(PackageManager::Scoop)
    } else if path.contains("\\microsoft\\winget\\packages\\")
        || path.contains("\\microsoft\\winget\\links\\")
    {
        Some(PackageManager::Winget)
    } else {
        None
    }
}

// ───────────────────────── State ─────────────────────────

/// Update progress (read by Settings > About and the sidebar hint).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    /// Downloading: downloaded and total bytes (0 if unknown)
    Downloading(Release, u64, u64),
    /// Downloaded and swapped; "Restart" switches to the new version
    Ready(Release, PathBuf),
    /// The downloaded installer didn't install it; why. It is kept: "Try again" runs it again.
    Canceled(Release, PathBuf, Stopped),
    /// What went wrong, as shown to the user (the typed error is turned into text here, where
    /// it reaches the UI).
    Failed(String),
}

/// Why an installer didn't install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// Windows asked for approval and it was declined, or the question timed out.
    Declined,
    /// It ended by itself before it was done; its log says why.
    Midway,
}

impl Global for UpdateState {}

impl UpdateState {
    pub(crate) fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    pub(crate) fn set(cx: &mut App, state: Self) {
        cx.set_global(state);
    }

    #[cfg(test)]
    pub(crate) fn set_for_test(cx: &mut App, state: Self) {
        Self::set(cx, state);
    }

    /// A new version is available (whether the sidebar shows a hint). Not while it downloads in
    /// the background: nothing to do until it is ready.
    pub(crate) fn has_news(cx: &App) -> bool {
        matches!(
            Self::get(cx),
            Self::Available(_) | Self::Downloading(..) | Self::Ready(..) | Self::Canceled(..)
        ) && !crate::update_quiet::hidden(cx)
    }
}

/// Check for updates in the background; results go to [`UpdateState`].
pub(crate) fn start_check(channel: Channel, cx: &mut App) {
    if matches!(
        UpdateState::get(cx),
        UpdateState::Checking | UpdateState::Downloading(..)
    ) || crate::update_quiet::downloading(cx)
    {
        return;
    }
    UpdateState::set(cx, UpdateState::Checking);
    let (tx, rx) = flume::bounded(1);
    let host = crate::update_quiet::host(cx);
    crate::explorer::spawn_thread("update-check", move || {
        let _ = tx.send(host.check(channel));
    });
    cx.spawn(async move |cx| {
        let Ok(result) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| checked(channel, result, cx));
    })
    .detach();
}

/// A check for `channel` came back.
pub(crate) fn checked(
    channel: Channel,
    result: Result<Option<Release>, UpdateError>,
    cx: &mut App,
) {
    // The channel changed while this was running: its answer is for the old one.
    let now = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .update_channel();
    if now != channel {
        UpdateState::set(cx, UpdateState::Idle);
        start_check(now, cx);
        return;
    }
    match result {
        // With automatic updates on, it downloads in the background (`update_quiet.rs`).
        Ok(Some(release)) => crate::update_quiet::found(release, cx),
        Ok(None) => {
            // A download waiting for a restart whose release was taken back goes too.
            crate::update_quiet::forget(cx);
            UpdateState::set(cx, UpdateState::UpToDate);
        }
        Err(e) => {
            if !crate::update_quiet::show_ready(cx) {
                UpdateState::set(cx, UpdateState::Failed(e.to_string()));
            }
        }
    }
    crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(|st| st.update_checked = Some(unix_now()), cx);
    });
}

/// Download and swap in the new version in the background; progress and result go to
/// [`UpdateState`].
pub(crate) fn start_download(release: Release, cx: &mut App) {
    // Chosen by hand: a background download or its next try stops.
    crate::update_quiet::stop(cx);
    UpdateState::set(
        cx,
        UpdateState::Downloading(release.clone(), 0, release.size),
    );
    let (tx, rx) = flume::unbounded::<Result<(u64, u64), Result<PathBuf, UpdateError>>>();
    let job = release.clone();
    crate::explorer::spawn_thread("update-download", move || {
        let progress_tx = tx.clone();
        let mut last = std::time::Instant::now();
        let result = download(&job, &mut |done, total| {
            if last.elapsed() >= std::time::Duration::from_millis(150) {
                last = std::time::Instant::now();
                let _ = progress_tx.send(Ok((done, total.unwrap_or(job.size))));
            }
        })
        .and_then(|path| install(&path));
        // Whether an installer needs "Update as administrator" (`needs_admin`), found out here
        // rather than when the card is drawn.
        crate::update_quiet::probe_install_folder();
        let _ = tx.send(Err(result));
    });
    cx.spawn(async move |cx| {
        while let Ok(message) = rx.recv_async().await {
            let done = cx.update(|cx| match message {
                Ok((got, total)) => {
                    UpdateState::set(cx, UpdateState::Downloading(release.clone(), got, total));
                    false
                }
                Err(Ok(exe)) => {
                    UpdateState::set(cx, UpdateState::Ready(release.clone(), exe));
                    true
                }
                Err(Err(e)) => {
                    UpdateState::set(cx, UpdateState::Failed(e.to_string()));
                    true
                }
            });
            if done {
                break;
            }
        }
    })
    .detach();
}

/// Restart into the new version: launch the new exe (it waits for this process to exit), then quit.
/// An installer is handled by [`run_setup`], a background download by `update_quiet.rs`. Waits
/// for the running file operations.
pub(crate) fn restart(exe: &Path, cx: &mut App) {
    if needs_admin(exe, cx) {
        update_as_admin(exe, cx);
        return;
    }
    if crate::update_quiet::owns(exe, cx) {
        crate::update_quiet::restart_now(cx);
        return;
    }
    let exe = exe.to_path_buf();
    crate::update_quiet::restart_when_done(move |cx| restart_into(&exe, cx), cx);
}

fn restart_into(exe: &Path, cx: &mut App) {
    if is_setup(exe) {
        run_setup(exe, cx);
        return;
    }
    let spawned = std::process::Command::new(exe)
        .arg(AFTER_UPDATE_ARG)
        .arg(std::process::id().to_string())
        .spawn();
    match spawned {
        Ok(_) => crate::update_quiet::quit(crate::update_quiet::QuitReason::Update, cx),
        // The exe was already swapped: put the old one back, or Arke's next start (or the next
        // folder opened) would run what can't start.
        Err(e) => {
            let message = match roll_back(exe) {
                Ok(()) => t!("update.rolled_back", error = e.to_string()).into_owned(),
                Err(undo) => format!("{e} ({undo})"),
            };
            log::warn!("update: the new version didn't start: {e}");
            UpdateState::set(cx, UpdateState::Failed(message));
        }
    }
}

/// Whether an installer started by [`run_setup`] is still running, so a second click doesn't
/// start another.
static SETUP_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Marks an installer as running; `false` if one already is.
pub(crate) fn claim_setup() -> bool {
    !SETUP_RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst)
}

/// The installer [`claim_setup`] was for didn't start.
pub(crate) fn release_setup() {
    SETUP_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the downloaded `file` is an installer that can't go in without administrator approval:
/// Arke's folder can't be written as this user (#2165, a per-user install put under a Program
/// Files folder, or an install for all users). It goes in only by "Update as administrator"
/// ([`update_as_admin`]), never by itself or as Arke quits. The folder was looked at on a
/// background thread when the download finished or was found at startup.
pub(crate) fn needs_admin(file: &Path, cx: &App) -> bool {
    is_setup(file) && !crate::update_quiet::host(cx).installs_silently()
}

/// Set while the installer started by [`update_as_admin`] runs: the `--quit` it sends doesn't close
/// Arke, which starts the new version itself once the installer ends
/// ([`crate::resident_service`]).
#[derive(Default)]
struct AdminSetup {
    running: bool,
}

impl gpui::Global for AdminSetup {}

/// Whether the installer started by "Update as administrator" is running.
pub(crate) fn admin_setup_running(cx: &App) -> bool {
    cx.try_global::<AdminSetup>().is_some_and(|a| a.running)
}

/// "Update as administrator" (#2165): runs the installer `file` with administrator approval, once
/// the running file operations are done. Only when the user presses it. Installed, the new version
/// starts as this user and this one quits; refused or failed, this version stays and the card
/// says the update wasn't installed, with "Try again".
pub(crate) fn update_as_admin(file: &Path, cx: &mut App) {
    let file = file.to_path_buf();
    crate::update_quiet::restart_when_done(move |cx| run_as_admin(&file, cx), cx);
}

fn run_as_admin(file: &Path, cx: &mut App) {
    if !claim_setup() {
        return;
    }
    let release = match UpdateState::get(cx) {
        UpdateState::Ready(release, _) | UpdateState::Canceled(release, ..) => Some(release),
        _ => None,
    };
    log::info!("update: updating as administrator, as the user asked");
    cx.default_global::<AdminSetup>().running = true;
    let host = crate::update_quiet::host(cx);
    let work = cx.background_executor().spawn({
        let file = file.to_path_buf();
        async move { host.apply_as_admin(&file) }
    });
    let file = file.to_path_buf();
    cx.spawn(async move |cx| {
        let done = work.await;
        cx.update(|cx| {
            release_setup();
            cx.default_global::<AdminSetup>().running = false;
            let not_installed = |why: String, stopped| {
                log::warn!("update: not installed as administrator ({why}); this version stays");
                match release {
                    Some(release) => UpdateState::Canceled(release, file, stopped),
                    None => UpdateState::Failed(why),
                }
            };
            match done {
                crate::update_quiet::AsAdmin::Quit => {
                    log::info!("update: installed as administrator, the new version starts");
                    crate::update_quiet::quit(crate::update_quiet::QuitReason::Update, cx);
                }
                crate::update_quiet::AsAdmin::Declined => {
                    let why = t!("update.declined").into_owned();
                    UpdateState::set(cx, not_installed(why, Stopped::Declined));
                }
                crate::update_quiet::AsAdmin::NotInstalled(why) => {
                    UpdateState::set(cx, not_installed(why, Stopped::Midway));
                }
                crate::update_quiet::AsAdmin::NotStarted(why) => {
                    log::warn!(
                        "update: installed as administrator, but the new version didn't start: \
                         {why}"
                    );
                    UpdateState::set(cx, UpdateState::Failed(why));
                }
            }
        });
    })
    .detach();
}

/// Run the installer without its wizard. Arke stays open: the installer closes it once it starts
/// installing (`arke --quit`, then Windows) and starts the new version when done. Windows first
/// asks for approval when Arke is installed for all users; if that's declined the installer exits
/// without changing anything, and Arke, still open, says the update didn't happen. Quitting right
/// away would leave the user with no Arke and nothing to say why.
fn run_setup(exe: &Path, cx: &mut App) {
    use crate::update_quiet::Host as _;
    use std::sync::atomic::Ordering;
    if SETUP_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let per_user = crate::update_quiet::RealHost.installs_silently();
    let exe = exe.to_path_buf();
    // Checking reads the whole installer: not on the UI thread.
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("update-setup-start", move || {
        let started = check_download(&exe).and_then(|checked| {
            let child = setup_command(&exe, per_user).arg(SETUP_LAUNCH).spawn()?;
            Ok((child, checked))
        });
        let _ = tx.send(started);
    });
    cx.spawn(async move |cx| {
        let Ok(started) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| match started {
            Ok((child, checked)) => watch_setup(child, Some(checked), cx),
            Err(e) => {
                SETUP_RUNNING.store(false, Ordering::SeqCst);
                UpdateState::set(cx, UpdateState::Failed(e.to_string()));
            }
        });
    })
    .detach();
}

/// The installer's flags for an update: no wizard, no questions (`installer/arke.iss`).
pub(crate) const SETUP_SILENT: [&str; 3] = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"];
/// With [`SETUP_SILENT`] for a per-user install: no RedirectionGuard. Inno Setup would pass it on
/// to the Arke it starts, which then couldn't open junctions a standard user made (#406), and a
/// Setup that runs as the user without approval has nothing for it to guard. An all-users install's
/// Setup runs elevated and keeps it (Inno Setup 6.7.4 doesn't pass it on to the Arke it starts as
/// the user).
pub(crate) const SETUP_NO_REDIRECTION_GUARD: &str = "/NOREDIRECTIONGUARD";

/// What [`run_setup`] and a background update pass the installer: [`SETUP_SILENT`], and
/// [`SETUP_NO_REDIRECTION_GUARD`] when Arke is installed for this user (`per_user`).
pub(crate) fn setup_flags(per_user: bool) -> Vec<&'static str> {
    let mut flags = SETUP_SILENT.to_vec();
    if per_user {
        flags.push(SETUP_NO_REDIRECTION_GUARD);
    }
    flags
}

/// The installer `setup` with [`setup_flags`], as both [`run_setup`] and an update going in by
/// itself start it. Says in the log which copy it updates and how, for a report of an update that
/// didn't go in (#2165): the installer goes by the install it finds, which may be in a folder
/// this user can't write to without approval.
pub(crate) fn setup_command(setup: &Path, per_user: bool) -> std::process::Command {
    let mut command = std::process::Command::new(setup);
    command.args(setup_args(setup, per_user, false));
    command
}

/// [`setup_flags`] for running `setup`, said in the log with the copy it updates, as this user or
/// as administrator (`elevated`, "Update as administrator"). Every way of running the installer
/// for an update goes through here, so a report shows how it ran.
pub(crate) fn setup_args(setup: &Path, per_user: bool, elevated: bool) -> Vec<&'static str> {
    let flags = setup_flags(per_user);
    let exe =
        std::env::current_exe().map_or_else(|_| "?".to_owned(), |exe| exe.display().to_string());
    log::info!(
        "update: running {} {} {} for the copy at {exe} (installed by the installer: {}, its \
         folder writable without approval: {per_user}); a failure is kept in {}",
        setup.display(),
        flags.join(" "),
        if elevated {
            "as administrator"
        } else {
            "as this user"
        },
        installed_by_setup(),
        setup_failed_log().map_or_else(|| "?".to_owned(), |log| log.display().to_string()),
    );
    flags
}

/// Where the installer keeps its log when it fails (`installer/arke.iss`, `AfterFailure`):
/// `setup-failed.log` beside Arke's own log.
pub(crate) fn setup_failed_log() -> Option<PathBuf> {
    crate::crashlog::log_path().map(|log| log.with_file_name("setup-failed.log"))
}

/// The installer starts Arke again when it is done, with the tabs that were open.
pub(crate) const SETUP_LAUNCH: &str = "/LAUNCH";
/// With [`SETUP_LAUNCH`]: in the background instead, no window (`--background`).
pub(crate) const SETUP_BACKGROUND: &str = "/BACKGROUND";

/// The exit code of an installer that asked for approval and didn't get it (Windows'
/// `ERROR_CANCELLED`).
const APPROVAL_DECLINED: i32 = 1223;

/// An installer's exit code once it ends, from a background thread.
pub(crate) type SetupExit = flume::Receiver<std::io::Result<Option<i32>>>;

/// Waits for `child` on a background thread, holding its file (`checked`, none in tests) until it
/// ends: the installer reads itself while it runs.
pub(crate) fn wait_for_setup(
    mut child: std::process::Child,
    checked: Option<Checked>,
) -> SetupExit {
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("update-setup", move || {
        let exit = child.wait().map(|status| status.code());
        drop(checked);
        let _ = tx.send(exit);
    });
    rx
}

/// Waits for the installer [`run_setup`] started, holding its file. Normally this copy is closed
/// before it exits.
pub(crate) fn watch_setup(child: std::process::Child, checked: Option<Checked>, cx: &mut App) {
    watch_installer(wait_for_setup(child, checked), cx);
}

/// [`watch_setup`] for an installer that reports on `rx`.
pub(crate) fn watch_installer(rx: SetupExit, cx: &mut App) {
    use std::sync::atomic::Ordering;
    cx.spawn(async move |cx| {
        let Ok(result) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            SETUP_RUNNING.store(false, Ordering::SeqCst);
            match result {
                // Installed, but this copy wasn't closed: the new version is already starting.
                Ok(Some(0)) => {
                    log::info!("update: the installer exited with 0 and this copy still runs");
                    crate::update_quiet::quit(crate::update_quiet::QuitReason::Update, cx);
                }
                Ok(code) => {
                    log::warn!(
                        "update: the installer exited with {code:?} before installing; its log, \
                         when it failed: {}",
                        setup_failed_log()
                            .map_or_else(|| "?".to_owned(), |log| log.display().to_string())
                    );
                    let stopped = if code == Some(APPROVAL_DECLINED) {
                        Stopped::Declined
                    } else {
                        Stopped::Midway
                    };
                    // Keep the downloaded installer, the notice and the badge, so the user sees
                    // why nothing happened and can try again.
                    let state = match UpdateState::get(cx) {
                        UpdateState::Ready(release, exe)
                        | UpdateState::Canceled(release, exe, _) => {
                            UpdateState::Canceled(release, exe, stopped)
                        }
                        _ => UpdateState::Failed(t!("update.setup_canceled").into_owned()),
                    };
                    UpdateState::set(cx, state);
                }
                Err(e) => {
                    log::warn!("update: the installer's exit code is unknown: {e}");
                    UpdateState::set(cx, UpdateState::Failed(e.to_string()));
                }
            }
        });
    })
    .detach();
}

/// Undoes [`install`] when the new exe can't be started (antivirus software often blocks a new,
/// unsigned exe): the running version's file goes back to `exe`, the new one is dropped.
pub(crate) fn roll_back(exe: &Path) -> std::io::Result<()> {
    roll_back_with(&DiskSteps, exe)
}

/// [`roll_back`] through `steps`.
fn roll_back_with(steps: &dyn SwapSteps, exe: &Path) -> std::io::Result<()> {
    let old = old_path(exe);
    if !old.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the previous version is gone",
        ));
    }
    // One rename that replaces the new program: there is never a moment without one, and a new
    // program a security program already took away doesn't stop the old one coming back. Deleting
    // the new one first stopped right there when it was gone, and left no program at all (#2169).
    let back = steps.rename(&old, exe);
    if back.is_err() && !exe.exists() && keep_program(steps, exe) {
        return Ok(());
    }
    back
}

/// What to do with the shown result once the update channel changes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OnChannelChange {
    /// A download is running or done: that release stays.
    Keep,
    /// Checks are off: drop the old channel's answer, don't contact GitHub.
    Forget,
    /// Check the new channel right away.
    Check,
}

pub(crate) const fn on_channel_change(state: &UpdateState, can_check: bool) -> OnChannelChange {
    match state {
        UpdateState::Downloading(..) | UpdateState::Ready(..) | UpdateState::Canceled(..) => {
            OnChannelChange::Keep
        }
        _ if can_check => OnChannelChange::Check,
        _ => OnChannelChange::Forget,
    }
}

/// The channel was changed in Settings. Without this the page kept showing the old channel's
/// answer ("up to date") until the next check, so switching seemed to do nothing.
pub(crate) fn channel_changed(channel: Channel, cx: &mut App) {
    let auto = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .update_auto;
    let can_check = auto && !build_info::RELEASES_REPO.is_empty() && package_manager().is_none();
    // A background download the new channel doesn't offer is dropped; one it does stays.
    if crate::update_quiet::channel_changed(channel, cx) {
        if can_check {
            start_check(channel, cx);
        }
        return;
    }
    match on_channel_change(&UpdateState::get(cx), can_check) {
        OnChannelChange::Keep => {}
        OnChannelChange::Forget => UpdateState::set(cx, UpdateState::Idle),
        // A check for the old channel may be running; it restarts itself when it lands.
        OnChannelChange::Check => start_check(channel, cx),
    }
}

/// "Update automatically" was just flipped in Settings. Turning it on looks for an update right
/// away (not at the next hourly round), so the card shows what there is: found, then
/// downloading in the background.
pub(crate) fn auto_changed(cx: &mut App) {
    let settings = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .clone();
    if !settings.update_auto || !crate::update_quiet::host(cx).can_update() {
        return;
    }
    start_check(settings.update_channel(), cx);
}

/// The version a pre-release will become (`0.12.0` for `0.12.0-rc.2`), when `current` is a
/// pre-release and `channel` is Stable: a stable check found nothing newer, so this test version
/// is ahead of the stable releases, and Arke has no downgrade to offer (it follows the stable
/// channel again once that release is out).
pub(crate) fn ahead_of_stable(channel: Channel, current: &str) -> Option<String> {
    let version = Version::parse(current)?;
    if channel != Channel::Stable || version.channel() == Channel::Stable {
        return None;
    }
    let (a, b, c) = version.core;
    Some(format!("{a}.{b}.{c}"))
}

/// Least time between two automatic checks. A release can follow another within hours (0.10.0
/// and 0.10.1 came out the same day), so Arke looks about once an hour, as VS Code does; just
/// under the hour, so the hourly timer in `lib.rs` isn't skipped by a few seconds' drift. When
/// many people share one address the API limit falls back to the releases feed (`check`).
const CHECK_EVERY_SECS: u64 = 50 * 60;

/// Automatic check after startup and on the hourly timer: when enabled and at least
/// [`CHECK_EVERY_SECS`] since the last check.
pub(crate) fn auto_check(cx: &mut App) {
    landed_while_resident(cx);
    let settings = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .clone();
    if !settings.update_auto || build_info::RELEASES_REPO.is_empty() || package_manager().is_some()
    {
        return;
    }
    if check_due(settings.update_checked, unix_now()) {
        start_check(settings.update_channel(), cx);
    } else {
        // Found on a metered connection: download it once the connection allows.
        crate::update_quiet::resume(cx);
    }
}

/// A package manager upgraded Arke while this process kept running in the background (#1920): the
/// new program is on disk, but this one still shows the old version. It is told as a downloaded
/// update waiting for a restart is ([`UpdateState::Ready`]): the sidebar badge, and Settings >
/// About with "Restart", which starts the new program and quits this one ([`restart`]). Looked at on
/// the hourly timer ([`auto_check`]) and when a window is activated or opened (at most once a
/// minute), and cheap: the system says whether the file was replaced
/// (`platform::sys::replaced_program`, one link read), and only then is the new program asked its
/// version, on a thread of its own.
pub(crate) fn landed_while_resident(cx: &mut App) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST_LOOK: AtomicU64 = AtomicU64::new(0);
    if package_manager().is_none() || matches!(UpdateState::get(cx), UpdateState::Ready(..)) {
        return;
    }
    let now = unix_now();
    let last = LAST_LOOK.load(Ordering::Relaxed);
    if now >= last && now - last < 60 {
        return;
    }
    LAST_LOOK.store(now, Ordering::Relaxed);
    let Some(exe) = crate::platform::sys::replaced_program() else {
        return;
    };
    let (tx, rx) = flume::bounded(1);
    crate::explorer::spawn_thread("update-replaced", move || {
        let version = program_version(&exe);
        let _ = tx.send((exe, version));
    });
    cx.spawn(async move |cx| {
        let Ok((exe, version)) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            log::info!("update: the program was replaced on disk by {version}; restart to use it");
            UpdateState::set(cx, UpdateState::Ready(release_on_disk(version), exe));
        });
    })
    .detach();
}

/// The version `exe` says it is (`arke --version` prints `arke 0.13.2`), as far as it tells.
fn program_version(exe: &Path) -> String {
    std::process::Command::new(exe)
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.split_whitespace().last().map(str::to_owned)
        })
        .unwrap_or_default()
}

/// A release that is only on disk already: nothing to download, so only its version is filled in.
fn release_on_disk(version: String) -> Release {
    Release {
        version,
        exe_url: String::new(),
        exe_name: String::new(),
        size: 0,
        sha_url: None,
        sig_url: String::new(),
        notes: String::new(),
        page: String::new(),
    }
}

/// Whether an automatic check is due at `now`, the last one having been at `last` (Unix seconds).
/// A last check in the future means the clock was set back: due, or checks would wait for the
/// clock to catch up.
fn check_due(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|at| now < at || now - at >= CHECK_EVERY_SECS)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hourly timer checks on every tick, even one a little early, and never twice in a row
    /// right after a check (a restart soon after starting doesn't ask GitHub again).
    #[test]
    fn automatic_checks_come_about_hourly() {
        let at = 1_000_000;
        assert!(check_due(None, at), "never checked");
        assert!(!check_due(Some(at), at + 60), "a minute later");
        assert!(check_due(Some(at), at + 3600), "an hour later");
        assert!(check_due(Some(at), at + 3590), "a tick a few seconds early");
        assert!(check_due(Some(at), at + 20 * 3600), "after a day away");
        // A clock set back doesn't hold checks until it catches up.
        assert!(
            check_due(Some(at), at - 3 * 86_400),
            "clock set back three days"
        );
    }

    /// A test version newer than the stable release says so on the stable channel; a stable build,
    /// or any other channel, says nothing.
    #[test]
    fn a_prerelease_ahead_of_stable_names_the_release_it_becomes() {
        assert_eq!(
            ahead_of_stable(Channel::Stable, "0.12.0-rc.2").as_deref(),
            Some("0.12.0")
        );
        assert_eq!(
            ahead_of_stable(Channel::Stable, "0.12.1-nightly.20261201").as_deref(),
            Some("0.12.1")
        );
        assert_eq!(ahead_of_stable(Channel::Stable, "0.11.2"), None);
        assert_eq!(ahead_of_stable(Channel::Rc, "0.12.0-rc.2"), None);
        assert_eq!(ahead_of_stable(Channel::Nightly, "0.12.0-rc.2"), None);
        assert_eq!(ahead_of_stable(Channel::Stable, "garbage"), None);
    }

    #[test]
    fn detects_scoop_and_winget_installs() {
        let pm = |p: &str, roots: &[&str]| {
            let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
            package_manager_for(Path::new(p), &roots)
        };
        assert_eq!(
            pm(r"C:\Users\me\scoop\apps\arke\current\arke.exe", &[]),
            Some(PackageManager::Scoop)
        );
        assert_eq!(
            pm(r"D:\Tools\apps\arke\0.2.0\arke.exe", &[r"D:\Tools\"]),
            Some(PackageManager::Scoop)
        );
        assert_eq!(
            pm(
                r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\Koimsurai.Arke_x\arke.exe",
                &[]
            ),
            Some(PackageManager::Winget)
        );
        assert_eq!(pm(r"C:\Users\me\Downloads\arke.exe", &[r"D:\Tools"]), None);
        assert_eq!(pm(r"D:\Tools-old\apps\arke.exe", &[r"D:\Tools"]), None);
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn per_user_updates_turn_redirection_guard_off() {
        assert_eq!(
            setup_flags(true),
            [
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/NOREDIRECTIONGUARD"
            ]
        );
        // An all-users install's Setup runs elevated: it keeps the protection.
        assert_eq!(
            setup_flags(false),
            ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
        );
    }

    #[test]
    fn versions_order_like_semver() {
        assert!(v("0.2.0-nightly.20261110") < v("0.2.0-nightly.20261111"));
        assert!(v("0.2.0-nightly.20261111") < v("0.2.0-rc.1"));
        assert!(v("0.2.0-rc.1") < v("0.2.0-rc.2"));
        assert!(v("0.2.0-rc.2") < v("0.2.0"));
        assert!(v("0.2.0") < v("0.2.1-nightly.20261101"));
        assert!(v("v1.0.0") > v("0.9.9"));
        assert_eq!(v("0.2.0-rc.1").channel(), Channel::Rc);
        assert_eq!(v("0.2.0").channel(), Channel::Stable);
        assert_eq!(v("0.2.0-nightly.1").channel(), Channel::Nightly);
        assert!(Version::parse("garbage").is_none());
    }

    #[test]
    fn picks_the_newest_release_the_channel_can_see() {
        let json = r#"[
          {"tag_name":"v0.3.0-nightly.20261112","draft":false,"body":"n","html_url":"p3",
           "assets":[{"name":"arke-0.3.0-nightly.20261112.exe","browser_download_url":"u3","size":3},
                     {"name":"arke-0.3.0-nightly.20261112.exe.sha256","browser_download_url":"s3"}]},
          {"tag_name":"v0.2.0-rc.1","draft":false,"body":"r","html_url":"p2",
           "assets":[{"name":"arke-0.2.0-rc.1.exe","browser_download_url":"u2","size":2}]},
          {"tag_name":"v0.2.0","draft":true,"body":"","html_url":"",
           "assets":[{"name":"arke-0.2.0.exe","browser_download_url":"x","size":1}]},
          {"tag_name":"v0.1.5","draft":false,"body":"s","html_url":"p1",
           "assets":[{"name":"arke-0.1.5.exe","browser_download_url":"u1","size":1}]}
        ]"#;
        // The x64 exe's assets, whatever system the test runs on.
        let pick =
            |json: &str, channel, current: &Version| pick_for(json, channel, current, ".exe");
        let current = v("0.1.0");
        let nightly = pick(json, Channel::Nightly, &current).unwrap();
        assert_eq!(nightly.version, "0.3.0-nightly.20261112");
        assert_eq!(nightly.sha_url.as_deref(), Some("s3"));
        assert_eq!(
            pick(json, Channel::Rc, &current).unwrap().version,
            "0.2.0-rc.1"
        );
        // Drafts don't count.
        assert_eq!(
            pick(json, Channel::Stable, &current).unwrap().version,
            "0.1.5"
        );
        assert!(
            pick(json, Channel::Stable, &v("0.1.5")).is_none(),
            "already up to date"
        );
        assert!(pick("not json", Channel::Stable, &current).is_none());
    }

    /// With the API's hourly limit used up, the releases feed gives the same choice; the files'
    /// addresses come from the tag, the notes from the feed's HTML (#183).
    #[test]
    fn picks_from_the_releases_feed_when_the_api_is_limited() {
        let entry = |tag: &str, content: &str| {
            format!(
                "<entry>\n<id>tag:github.com,2008:Repository/1/{tag}</id>\n\
                 <link rel=\"alternate\" type=\"text/html\" \
                 href=\"https://github.com/o/r/releases/tag/{tag}\"/>\n<title>Arke {tag}</title>\n\
                 <content type=\"html\">{content}</content>\n</entry>\n"
            )
        };
        let notes = "&lt;p&gt;(2026-11-18)&lt;/p&gt;\n&lt;h3&gt;Fixes&lt;/h3&gt;\n&lt;ul&gt;\n\
             &lt;li&gt;Updates work behind a shared address (&lt;a class=&quot;issue-link&quot; \
             href=&quot;https://github.com/o/r/issues/183&quot;&gt;#183&lt;/a&gt;)&lt;/li&gt;\n\
             &lt;li&gt;Tom &amp;amp; Jerry &amp;lt;3&lt;/li&gt;\n&lt;/ul&gt;";
        let feed = format!(
            "<?xml version=\"1.0\"?>\n<feed>\n<link href=\"https://github.com/o/r/releases\"/>\n{}{}{}{}</feed>",
            entry("v0.6.2-rc.1", "rc"),
            entry("v0.6.1", notes),
            entry("v0.6.0", "old"),
            entry("nightly-junk", "")
        );
        let current = v("0.6.0");

        let stable = pick_from_feed_for(&feed, "o/r", Channel::Stable, &current, ".exe").unwrap();
        assert_eq!(stable.version, "0.6.1");
        assert_eq!(stable.exe_name, "arke-0.6.1.exe");
        assert_eq!(
            stable.exe_url,
            "https://github.com/o/r/releases/download/v0.6.1/arke-0.6.1.exe"
        );
        assert_eq!(
            stable.sha_url.as_deref(),
            Some("https://github.com/o/r/releases/download/v0.6.1/arke-0.6.1.exe.sha256")
        );
        assert_eq!(stable.page, "https://github.com/o/r/releases/tag/v0.6.1");
        assert_eq!(
            stable.notes,
            "### Fixes\n\n- Updates work behind a shared address (#183)\n- Tom & Jerry <3\n"
        );

        let rc =
            pick_from_feed_for(&feed, "o/r", Channel::Rc, &current, "-arm64-setup.exe").unwrap();
        assert_eq!(rc.version, "0.6.2-rc.1");
        assert_eq!(
            rc.exe_url,
            "https://github.com/o/r/releases/download/v0.6.2-rc.1/arke-0.6.2-rc.1-arm64-setup.exe"
        );
        // A tarball only where the page's download table links it: 0.6.1 shipped for Windows
        // alone, 0.6.2-rc.1 for Linux too.
        let linux = "-linux-x86_64.tar.gz";
        let feed = format!(
            "<feed>\n{}{}</feed>",
            entry(
                "v0.6.2-rc.1",
                "&lt;a href=&quot;https://github.com/o/r/releases/download/v0.6.2-rc.1/\
                 arke-0.6.2-rc.1-linux-x86_64.tar.gz&quot;&gt;tar.gz&lt;/a&gt;"
            ),
            entry("v0.6.1", notes),
        );
        assert!(pick_from_feed_for(&feed, "o/r", Channel::Stable, &current, linux).is_none());
        let tarball = pick_from_feed_for(&feed, "o/r", Channel::Rc, &current, linux).unwrap();
        assert_eq!(
            (tarball.exe_name.as_str(), tarball.sig_url.as_str()),
            (
                "arke-0.6.2-rc.1-linux-x86_64.tar.gz",
                "https://github.com/o/r/releases/download/v0.6.2-rc.1/arke-0.6.2-rc.1-linux-x86_64.tar.gz.minisig"
            )
        );
        assert!(pick_from_feed_for(&feed, "o/r", Channel::Stable, &v("0.6.1"), ".exe").is_none());
        assert!(pick_from_feed_for("<html>", "o/r", Channel::Stable, &current, ".exe").is_none());
    }

    #[test]
    fn changing_the_channel_rechecks_unless_a_download_holds_on() {
        let release = Release {
            version: "0.4.0-rc.1".into(),
            exe_url: String::new(),
            exe_name: String::new(),
            size: 0,
            sha_url: None,
            sig_url: String::new(),
            notes: String::new(),
            page: String::new(),
        };
        for state in [
            UpdateState::Idle,
            UpdateState::UpToDate,
            UpdateState::Checking,
            UpdateState::Available(release.clone()),
            UpdateState::Failed("x".into()),
        ] {
            assert_eq!(on_channel_change(&state, true), OnChannelChange::Check);
            assert_eq!(on_channel_change(&state, false), OnChannelChange::Forget);
        }
        let held = [
            UpdateState::Downloading(release.clone(), 1, 2),
            UpdateState::Ready(release.clone(), PathBuf::new()),
            UpdateState::Canceled(release, PathBuf::new(), Stopped::Midway),
        ];
        for state in held {
            assert_eq!(on_channel_change(&state, true), OnChannelChange::Keep);
        }
    }

    /// Right after an update the first window brings back the last tabs, whatever the setting;
    /// after that the setting applies again.
    #[test]
    fn the_start_after_an_update_restores_tabs() {
        use crate::settings::StartLocation;
        assert_eq!(start_location(StartLocation::Home), StartLocation::Home);
        mark_just_updated();
        assert_eq!(
            start_location(StartLocation::Home),
            StartLocation::LastSession
        );
        assert_eq!(
            start_location(StartLocation::HomePage),
            StartLocation::LastSession
        );
        start_handled();
        assert_eq!(
            start_location(StartLocation::HomePage),
            StartLocation::HomePage
        );
    }

    /// Against the real releases: `cargo nextest run -p arke-app --run-ignored only live_`.
    /// The feed picks what the API picks, with the same files.
    #[test]
    #[ignore = "network"]
    fn live_channels() {
        let json = crate::platform::http::get_text(
            "https://api.github.com/repos/Koimsurai/Arke/releases?per_page=30",
            &["Accept: application/vnd.github+json"],
        )
        .unwrap();
        let feed =
            crate::platform::http::get_text("https://github.com/Koimsurai/Arke/releases.atom", &[])
                .unwrap();
        for (current, channel) in [
            (v("0.3.0"), Channel::Stable),
            (v("0.3.0"), Channel::Rc),
            (v("0.5.2"), Channel::Stable),
        ] {
            let api = pick_for(&json, channel, &current, "-setup.exe").unwrap();
            let from_feed =
                pick_from_feed_for(&feed, "Koimsurai/Arke", channel, &current, "-setup.exe")
                    .unwrap();
            assert_eq!(
                (&from_feed.version, &from_feed.exe_url, &from_feed.sha_url),
                (&api.version, &api.exe_url, &api.sha_url),
                "{channel:?} from {current:?}"
            );
            assert!(!from_feed.notes.is_empty());
        }
        assert!(pick(&json, Channel::Stable, &v("0.3.0")).is_none_or(|r| !r.version.contains('-')));
        let latest = pick_from_feed_for(
            &feed,
            "Koimsurai/Arke",
            Channel::Stable,
            &v("0.5.2"),
            ".exe",
        )
        .unwrap();
        let sha = crate::platform::http::get_text(latest.sha_url.as_deref().unwrap(), &[]).unwrap();
        assert_eq!(sha.split_whitespace().next().map(str::len), Some(64));
        assert!(latest.notes.starts_with("### ") && latest.notes.contains("\n\n### "));
    }

    /// #249 against the real releases, through an HTTP proxy as the download route
    /// (`ARKE_TEST_PROXY=127.0.0.1:18080`): the 0.8.1 installer comes through the route whole.
    /// 0.8.1 predates update signatures, so its `.sha256` stands in for them here.
    #[test]
    #[ignore = "network"]
    fn live_download_through_a_proxy() {
        let proxy = std::env::var("ARKE_TEST_PROXY").expect("ARKE_TEST_PROXY=host:port");
        crate::update_route::set(&proxy);
        let url = "https://github.com/Koimsurai/Arke/releases/download/v0.8.1/arke-0.8.1-setup.exe";
        let tmp_dir = tempfile::tempdir().unwrap();
        let path = tmp_dir.path().join("arke-live-route.exe");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        crate::update_route::fetch(url, |url, proxy| {
            crate::platform::http::get_resumed_via(url, &mut file, &mut |_, _| true, proxy)
        })
        .unwrap();
        drop(file);
        let used = crate::update_route::last();
        assert!(
            matches!(&used, Some(crate::update_route::Used::Route(_))),
            "{used:?}"
        );
        let sha = crate::update_route::fetch(&format!("{url}.sha256"), |url, proxy| {
            crate::platform::http::get_text_via(url, &[], proxy)
        })
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        crate::update_route::set("");
        let actual = arke_core::format::hex(&Sha256::digest(&bytes));
        assert_eq!(
            sha.split_whitespace().next().map(str::to_ascii_lowercase),
            Some(actual),
            "{} bytes",
            bytes.len()
        );
    }

    #[test]
    fn picks_the_exe_for_this_architecture() {
        let json = r#"[
          {"tag_name":"v0.3.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.3.0-arm64.exe","browser_download_url":"a","size":2},
                     {"name":"arke-0.3.0-arm64.exe.sha256","browser_download_url":"as"},
                     {"name":"arke-0.3.0.exe","browser_download_url":"x","size":1},
                     {"name":"arke-0.3.0.exe.sha256","browser_download_url":"xs"}]},
          {"tag_name":"v0.2.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.2.0.exe","browser_download_url":"old","size":1}]}
        ]"#;
        let current = v("0.1.0");
        let x64 = pick_for(json, Channel::Stable, &current, ".exe").unwrap();
        assert_eq!(
            (x64.exe_url.as_str(), x64.sha_url.as_deref()),
            ("x", Some("xs"))
        );
        let arm = pick_for(json, Channel::Stable, &current, "-arm64.exe").unwrap();
        assert_eq!(
            (arm.exe_url.as_str(), arm.sha_url.as_deref()),
            ("a", Some("as"))
        );
        // An ARM64 build skips releases that only have the x64 exe.
        assert!(pick_for(json, Channel::Stable, &v("0.3.0"), "-arm64.exe").is_none());
        assert_eq!(
            pick_for(
                &json.replace("arke-0.3.0-arm64", "gone"),
                Channel::Stable,
                &current,
                "-arm64.exe"
            ),
            None,
            "no ARM64 exe in either release"
        );
    }

    #[test]
    fn an_installed_copy_updates_through_the_installer() {
        let json = r#"[
          {"tag_name":"v0.4.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.4.0.exe","browser_download_url":"x","size":1},
                     {"name":"arke-0.4.0-setup.exe","browser_download_url":"s","size":3},
                     {"name":"arke-0.4.0-setup.exe.sha256","browser_download_url":"ss"},
                     {"name":"arke-0.4.0-arm64-setup.exe","browser_download_url":"as","size":4}]},
          {"tag_name":"v0.3.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.3.0.exe","browser_download_url":"old","size":1}]}
        ]"#;
        let current = v("0.2.0");
        let setup = pick_for(json, Channel::Stable, &current, "-setup.exe").unwrap();
        assert_eq!(
            (
                setup.exe_url.as_str(),
                setup.sha_url.as_deref(),
                setup.exe_name.as_str()
            ),
            ("s", Some("ss"), "arke-0.4.0-setup.exe")
        );
        let arm = pick_for(json, Channel::Stable, &current, "-arm64-setup.exe").unwrap();
        assert_eq!(arm.exe_url, "as");
        // Releases from before the installer have none: an installed copy waits for one.
        assert!(pick_for(json, Channel::Stable, &v("0.4.0"), "-setup.exe").is_none());
        assert!(is_setup(Path::new(r"C:\u\arke-0.4.0-setup.exe")));
        assert!(is_setup(Path::new(r"C:\u\arke-0.4.0-arm64-setup.exe")));
        assert!(!is_setup(Path::new(r"C:\u\arke-0.4.0.exe")));
    }

    #[test]
    fn a_new_exe_that_cant_start_is_rolled_back() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let exe = dir.join("arke.exe");
        // What `install` leaves: the new exe in place, the running one beside it as .old.
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(old_path(&exe), b"old").unwrap();
        roll_back(&exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!old_path(&exe).exists());
        // Nothing to go back to: the new exe stays rather than leaving no exe at all.
        std::fs::write(&exe, b"new").unwrap();
        assert!(roll_back(&exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
    }

    #[test]
    fn reads_the_version_of_a_finished_download() {
        let at = |name: &str, suffix: &str| downloaded_version(name, suffix).map(|v| v.core);
        assert_eq!(at("arke-0.4.0.exe", ".exe"), Some((0, 4, 0)));
        assert_eq!(
            at("arke-0.4.0-rc.2-arm64-setup.exe", "-arm64-setup.exe"),
            Some((0, 4, 0))
        );
        assert_eq!(
            downloaded_version("arke-0.4.0-rc.2.exe", ".exe").map(|v| v.channel()),
            Some(Channel::Rc)
        );
        let linux = "-linux-x86_64.tar.gz";
        assert_eq!(
            at("arke-0.4.0-rc.2-linux-x86_64.tar.gz", linux),
            Some((0, 4, 0))
        );
        // Another copy's kind of download isn't this one's.
        assert_eq!(at("arke-0.4.0-setup.exe", ".exe"), None);
        assert_eq!(at("arke-0.4.0-arm64.exe", ".exe"), None);
        assert_eq!(at("arke-0.4.0.exe", "-setup.exe"), None);
        assert_eq!(at("arke-0.4.0.part", ".exe"), None);
        assert_eq!(at("notes.txt", ".exe"), None);
        assert_eq!(at("arke-0.4.0-linux-aarch64.tar.gz", linux), None);
        assert_eq!(at("arke-0.4.0-linux-x86_64.tar.gz", ".exe"), None);
    }

    /// Each system updates from its own kind of file: Linux from the tarball for its processor.
    #[test]
    fn this_copy_updates_from_its_own_kind_of_file() {
        let suffix = asset_suffix();
        if cfg!(windows) {
            // As a whole name: the x64 exe's suffix is `.exe` alone, which Path reads as a hidden
            // name without an extension.
            assert_eq!(
                Path::new(&format!("arke-0.14.0{suffix}")).extension(),
                Some("exe".as_ref()),
                "{suffix}"
            );
        } else {
            assert_eq!(
                suffix,
                format!(
                    "-{}-{}.tar.gz",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                )
            );
        }
        let json = r#"[
          {"tag_name":"v0.14.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.14.0.exe","browser_download_url":"x","size":1},
                     {"name":"arke-0.14.0-linux-aarch64.tar.gz","browser_download_url":"a","size":2},
                     {"name":"arke-0.14.0-linux-x86_64.tar.gz","browser_download_url":"t","size":3},
                     {"name":"arke-0.14.0-linux-x86_64.tar.gz.sha256","browser_download_url":"ts"},
                     {"name":"arke-0.14.0-linux-x86_64.deb","browser_download_url":"d","size":4}]}
        ]"#;
        let tarball =
            pick_for(json, Channel::Stable, &v("0.13.0"), "-linux-x86_64.tar.gz").unwrap();
        assert_eq!(
            (
                tarball.exe_url.as_str(),
                tarball.sha_url.as_deref(),
                tarball.sig_url.as_str()
            ),
            ("t", Some("ts"), "t.minisig")
        );
        // A release from before the Linux tarballs has nothing for a Linux copy.
        let windows_only = r#"[{"tag_name":"v0.14.0","draft":false,"body":"","html_url":"p",
           "assets":[{"name":"arke-0.14.0.exe","browser_download_url":"x","size":1}]}]"#;
        assert!(
            pick_for(
                windows_only,
                Channel::Stable,
                &v("0.13.0"),
                "-linux-x86_64.tar.gz"
            )
            .is_none()
        );
        assert!(is_tarball(Path::new("/u/arke-0.14.0-linux-x86_64.tar.gz")));
        assert!(!is_tarball(Path::new(r"C:\u\arke-0.14.0.exe")));
        assert!(!is_setup(Path::new("/u/arke-0.14.0-linux-x86_64.tar.gz")));
    }

    /// A Linux copy that a distribution package put in place leaves updates to the package
    /// manager: the package says which with a file under its prefix, or the build said so.
    #[test]
    fn packages_name_their_package_manager() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let usr = tmp_dir.path().join("usr");
        let exe = usr.join("bin").join("arke");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        // A tarball install has no such file: it updates itself.
        assert_eq!(packaged_by(&exe, None, false), None);
        let marker = usr.join(PACKAGED_BY_FILE);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        for (word, zypper, manager) in [
            ("deb\n", false, PackageManager::Apt),
            ("rpm\n", false, PackageManager::Dnf),
            ("rpm\n", true, PackageManager::Zypper),
            ("archlinux\n", false, PackageManager::Pacman),
            ("aur\n", false, PackageManager::Aur),
        ] {
            std::fs::write(&marker, word).unwrap();
            assert_eq!(packaged_by(&exe, None, zypper), Some(manager), "{word}");
        }
        std::fs::write(&marker, "something else").unwrap();
        assert_eq!(packaged_by(&exe, None, false), None);
        // Compiled for a distribution's package: no file needed.
        let elsewhere = tmp_dir.path().join("opt").join("bin").join("arke");
        assert_eq!(
            packaged_by(&elsewhere, Some("pacman"), false),
            Some(PackageManager::Pacman)
        );
        assert_eq!(
            packaged_by(&elsewhere, Some("zypper"), false),
            Some(PackageManager::Zypper)
        );
        // In the Nix store: read-only, so Nix's even with no file saying so.
        assert_eq!(
            packaged_by(
                Path::new("/nix/store/0abc-arke-0.13.0/bin/arke"),
                None,
                false
            ),
            Some(PackageManager::Nix)
        );
        assert_eq!(
            packaged_by(&elsewhere, Some("nix"), false),
            Some(PackageManager::Nix)
        );
    }

    /// Arke's repositories are found where their instructions put them, for each package manager.
    #[test]
    fn a_set_up_repository_is_found() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let root = tmp_dir.path();
        let managers = [
            PackageManager::Apt,
            PackageManager::Dnf,
            PackageManager::Zypper,
            PackageManager::Pacman,
        ];
        for manager in managers {
            assert!(
                !has_repository(manager, root),
                "{manager:?} with nothing set up"
            );
        }
        let write = |file: &str, text: &str| {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "etc/pacman.conf",
            "[core]\nInclude = /etc/pacman.d/mirrorlist\n",
        );
        write(
            "etc/apt/sources.list.d/debian.sources",
            "URIs: http://deb.debian.org/debian\n",
        );
        assert!(!has_repository(PackageManager::Pacman, root));
        assert!(!has_repository(PackageManager::Apt, root));
        let site = "https://koimsurai.github.io/arke-packages";
        write(
            "etc/apt/sources.list.d/arke.sources",
            &format!("URIs: {site}/deb\n"),
        );
        write(
            "etc/yum.repos.d/arke-rc.repo",
            &format!("baseurl={site}/rpm/rc\n"),
        );
        write(
            "etc/zypp/repos.d/arke-rc.repo",
            &format!("baseurl={site}/rpm/rc\n"),
        );
        write(
            "etc/pacman.conf",
            &format!("[arke]\nServer = {site}/arch/rc/$arch\n"),
        );
        for manager in managers {
            assert!(has_repository(manager, root), "{manager:?} set up");
        }
        assert!(has_repository(PackageManager::Nix, root));
    }

    /// On NixOS an Arke from the store is the system configuration's, unless a user's profile
    /// runs it; elsewhere Nix installs only into profiles.
    #[cfg(unix)]
    #[test]
    fn nixos_tells_a_profile_from_the_system() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let store = tmp_dir.path().join("store").join("0abc-arke").join("bin");
        std::fs::create_dir_all(&store).unwrap();
        let exe = store.join("arke");
        std::fs::write(&exe, b"").unwrap();
        let profile = tmp_dir.path().join("profile");
        let profiles = [profile.clone()];
        assert_eq!(nix_install(&exe, true, &profiles), PackageManager::NixOs);
        assert_eq!(nix_install(&exe, false, &profiles), PackageManager::Nix);
        std::fs::create_dir_all(profile.join("bin")).unwrap();
        std::os::unix::fs::symlink(&exe, profile.join("bin/arke")).unwrap();
        assert_eq!(nix_install(&exe, true, &profiles), PackageManager::Nix);
        assert_eq!(nix_profiles(None), Vec::<PathBuf>::new());
    }

    /// A tarball update puts only its program and video host in place, executable, keeping the
    /// old program as `.old` like the exe swap.
    #[test]
    fn swaps_in_the_program_of_a_release_tarball() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let tarball = dir.join("arke-0.14.0-linux-x86_64.tar.gz");
        {
            let file = std::fs::File::create(&tarball).unwrap();
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut builder = tar::Builder::new(gz);
            for (path, data) in [
                ("./arke.app/share/doc/arke/LICENSE", &b"license"[..]),
                ("./arke.app/bin/arke", &b"new program"[..]),
                ("./arke.app/bin/arke-video-host", &b"new host"[..]),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, path, data).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        let exe = dir.join("arke");
        let host = dir.join("arke-video-host");
        std::fs::write(&exe, b"old program").unwrap();
        std::fs::write(&host, b"old host").unwrap();
        swap_in(&tarball, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new program");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old program");
        assert_eq!(std::fs::read(&host).unwrap(), b"new host");
        assert!(!dir.join("arke-video-host.new").exists());
        // The download goes once it is in (`install`), not here.
        assert!(tarball.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for program in [&exe, &host] {
                let mode = std::fs::metadata(program).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o755);
            }
        }
        // A tarball without the program changes nothing.
        let empty = dir.join("arke-0.15.0-linux-x86_64.tar.gz");
        {
            let file = std::fs::File::create(&empty).unwrap();
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            tar::Builder::new(gz)
                .into_inner()
                .unwrap()
                .finish()
                .unwrap();
        }
        assert!(matches!(
            swap_in(&empty, &exe),
            Err(UpdateError::Replace(_))
        ));
        assert_eq!(std::fs::read(&exe).unwrap(), b"new program");
        assert!(!dir.join("arke.new").exists());
    }

    #[test]
    fn a_download_continues_from_a_part_file_named_after_it() {
        let dir = Path::new("/u");
        assert_eq!(
            part_path(&dir.join("arke-0.5.0.exe")),
            dir.join("arke-0.5.0.part")
        );
        assert_eq!(
            part_path(&dir.join("arke-0.5.0-linux-x86_64.tar.gz")),
            dir.join("arke-0.5.0-linux-x86_64.part")
        );
    }

    /// At startup the newest download newer than this version stays for the next restart (and a
    /// newer partial one for the next try); what went in already or was overtaken goes.
    #[test]
    fn startup_keeps_only_a_newer_download() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        for name in [
            "arke-0.3.0.exe",
            "arke-0.4.0.exe",
            "arke-0.5.0.exe",
            "arke-0.6.0.exe",
            "arke-0.6.0.exe.minisig",
            "arke-0.5.0.exe.minisig",
            "arke-0.7.0.part",
            "arke-0.2.0.part",
            "arke-0.6.0-setup.exe",
            // The installer failed on these (a mark is only for a version still to come).
            "arke-0.6.0.exe.failed",
            "arke-0.3.0.exe.failed",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        assert_eq!(failed_setups(&dir, &v("0.4.0"), ".exe"), ["0.6.0"]);
        let kept = keep_pending(&dir, &v("0.4.0"), ".exe");
        assert_eq!(kept, Some(dir.join("arke-0.6.0.exe")));
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "arke-0.6.0.exe",
                "arke-0.6.0.exe.failed",
                "arke-0.6.0.exe.minisig",
                "arke-0.7.0.part"
            ]
        );
        assert_eq!(keep_pending(&dir, &v("0.7.0"), ".exe"), None, "all went in");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // The same for Linux's tarballs.
        let linux = "-linux-x86_64.tar.gz";
        for name in [
            "arke-0.5.0-linux-x86_64.tar.gz",
            "arke-0.5.0-linux-x86_64.tar.gz.minisig",
            "arke-0.3.0-linux-x86_64.tar.gz.minisig",
            "arke-0.6.0-linux-x86_64.part",
            "arke-0.3.0-linux-x86_64.part",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        assert_eq!(
            keep_pending(&dir, &v("0.4.0"), linux),
            Some(dir.join("arke-0.5.0-linux-x86_64.tar.gz"))
        );
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "arke-0.5.0-linux-x86_64.tar.gz",
                "arke-0.5.0-linux-x86_64.tar.gz.minisig",
                "arke-0.6.0-linux-x86_64.part"
            ]
        );
    }

    /// The new exe goes in by two renames after the copy, the old one stays as `.old`.
    #[test]
    fn swaps_the_exe_keeping_the_old_one() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let exe = dir.join("arke.exe");
        let new = dir.join("arke-0.5.0.exe");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        swap_in(&new, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        assert!(!dir.join("arke.exe.new").exists());
    }

    /// [`SwapSteps`] on the disk that fail on purpose: every copy when `copy` says so, and the
    /// first `times` renames onto a file named `rename_to`.
    struct Failing {
        copy: bool,
        rename_to: &'static str,
        times: std::sync::atomic::AtomicUsize,
    }

    impl Failing {
        fn renames(rename_to: &'static str, times: usize) -> Self {
            Self {
                copy: false,
                rename_to,
                times: std::sync::atomic::AtomicUsize::new(times),
            }
        }
    }

    impl SwapSteps for Failing {
        fn copy(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if self.copy {
                return Err(std::io::Error::other("copy refused"));
            }
            DiskSteps.copy(from, to)
        }

        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            use std::sync::atomic::Ordering;
            let named = to.file_name().is_some_and(|n| n == self.rename_to);
            if named
                && self
                    .times
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
            {
                return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
            }
            DiskSteps.rename(from, to)
        }
    }

    /// A folder with the program `arke.exe` holding `program` (none for `None`), what is set aside
    /// as `arke.exe.old` (none for `None`), and the download `arke-0.6.0.exe`.
    fn update_folder(
        program: Option<&[u8]>,
        set_aside: Option<&[u8]>,
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp_dir = tempfile::tempdir().unwrap();
        let exe = tmp_dir.path().join("arke.exe");
        let new = tmp_dir.path().join("arke-0.6.0.exe");
        if let Some(program) = program {
            std::fs::write(&exe, program).unwrap();
        }
        if let Some(set_aside) = set_aside {
            std::fs::write(old_path(&exe), set_aside).unwrap();
        }
        std::fs::write(&new, b"new").unwrap();
        (tmp_dir, exe, new)
    }

    /// Whichever step of putting the new program in place fails, a program is left at its place:
    /// the version from before (#2169).
    #[test]
    fn a_failed_step_never_leaves_no_program() {
        // The download is gone before it is copied.
        let (_dir, exe, new) = update_folder(Some(b"old"), None);
        std::fs::remove_file(&new).unwrap();
        assert!(matches!(swap_in(&new, &exe), Err(UpdateError::Replace(_))));
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");

        // The copy fails.
        let (dir, exe, new) = update_folder(Some(b"old"), None);
        let copy = Failing {
            copy: true,
            ..Failing::renames("", 0)
        };
        assert!(swap_in_with(&copy, &new, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.path().join("arke.exe.new").exists());

        // The running program can't be set aside.
        let (dir, exe, new) = update_folder(Some(b"old"), None);
        assert!(swap_in_with(&Failing::renames("arke.exe.old", 1), &new, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.path().join("arke.exe.new").exists());

        // The new one can't be moved in: the one set aside is renamed back.
        let (dir, exe, new) = update_folder(Some(b"old"), None);
        assert!(swap_in_with(&Failing::renames("arke.exe", 1), &new, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.path().join("arke.exe.new").exists());

        // Nor can the one set aside be renamed back (a security program reads it): it is copied.
        let (_dir, exe, new) = update_folder(Some(b"old"), None);
        assert!(swap_in_with(&Failing::renames("arke.exe", 2), &new, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    /// The program was already gone when the update went in, as in #2169's log (`os error 2` on
    /// the swap): the new version goes in its place, and the version running now, set aside as
    /// `.old` before, stays there to come back if even that fails.
    #[test]
    fn a_program_already_gone_is_replaced_by_the_new_version() {
        let (_dir, exe, new) = update_folder(None, Some(b"running"));
        swap_in(&new, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"running");

        let (_dir, exe, new) = update_folder(None, Some(b"running"));
        assert!(swap_in_with(&Failing::renames("arke.exe", 1), &new, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"running");

        // Nothing to bring back: an error, and nothing else is touched (this isn't the running
        // program, so the folder handler is left alone).
        let (dir, exe, new) = update_folder(None, None);
        assert!(swap_in_with(&Failing::renames("arke.exe", 3), &new, &exe).is_err());
        assert!(!exe.exists());
        assert!(!dir.path().join("arke.exe.new").exists());
        assert!(new.exists(), "the download stays for another try");
    }

    /// Rolling back puts the version from before in place even when the new program is already
    /// gone (a security program took it as it failed to start), and copies it when it can't be
    /// renamed (#2169). Before, it stopped at deleting the new program and left none.
    #[test]
    fn rolling_back_never_leaves_no_program() {
        let (_dir, exe, _new) = update_folder(None, Some(b"old"));
        roll_back(&exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!old_path(&exe).exists());

        let (_dir, exe, _new) = update_folder(None, Some(b"old"));
        roll_back_with(&Failing::renames("arke.exe", 2), &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");

        // The new program is there but can't be replaced (still held): it stays, never none.
        let (_dir, exe, _new) = update_folder(Some(b"new"), Some(b"old"));
        assert!(roll_back_with(&Failing::renames("arke.exe", 1), &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
    }

    /// Something still runs from the program of the update before (a menu command's window): the
    /// next update goes in all the same, and what is left is deleted once nothing runs from it.
    #[test]
    #[cfg(windows)]
    fn an_old_exe_still_running_doesnt_stop_the_next_update() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let exe = dir.join("arke.exe");
        let new = dir.join("arke-0.6.0.exe");
        std::fs::write(&exe, b"0.5.0").unwrap();
        std::fs::write(&new, b"0.6.0").unwrap();
        // A program that runs for a while on its own, as arke.exe.old.
        let system = std::env::var_os("SystemRoot").unwrap();
        let ping = Path::new(&system).join(r"System32\PING.EXE");
        std::fs::copy(ping, old_path(&exe)).unwrap();
        let mut running = std::process::Command::new(old_path(&exe))
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();

        let swapped = swap_in(&new, &exe);
        let still_runs = running.try_wait().unwrap().is_none();
        delete_old(&exe);
        let while_running = std::fs::read_dir(&dir).unwrap().count();
        running.kill().unwrap();
        running.wait().unwrap();
        swapped.unwrap();
        assert!(still_runs);
        assert_eq!(std::fs::read(&exe).unwrap(), b"0.6.0");
        assert_eq!(while_running, 3, "arke.exe, the download, what still runs");
        // The installer's name for it goes too.
        std::fs::write(dir.join("arke.exe.kept"), b"x").unwrap();
        delete_old(&exe);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    /// A download kept for later goes in or runs only while it is still what was downloaded:
    /// signed for the version its name says, with the signature kept beside it. While it goes in
    /// it can't be changed, moved or deleted. Anything else is deleted, signature and all.
    #[test]
    fn a_download_is_checked_again_before_it_goes_in() {
        let key = crate::update_sig::tests::TestKey::new();
        let public = key.public();
        let verify = |data: &[u8], sig: &str, asset: &str, version: &str| {
            crate::update_sig::verify_with(&[&public], data, sig, asset, version)
        };
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path();
        let signed = |name: &str, data: &[u8], signed_as: (&str, &str)| {
            let file = dir.join(name);
            std::fs::write(&file, data).unwrap();
            std::fs::write(
                signature_path(&file),
                key.sign(data, signed_as.0, signed_as.1),
            )
            .unwrap();
            file
        };
        let gone = |file: &Path| !file.exists() && !signature_path(file).exists();

        let good = signed("arke-0.9.0.exe", b"new arke", ("arke-0.9.0.exe", "0.9.0"));
        let held = check_download_with(&good, ".exe", &verify).unwrap();
        #[cfg(windows)]
        {
            assert!(std::fs::OpenOptions::new().write(true).open(&good).is_err());
            assert!(std::fs::rename(&good, dir.join("moved.exe")).is_err());
            assert!(std::fs::remove_file(&good).is_err());
        }
        // Others may still read it, as Windows does to run it.
        assert_eq!(std::fs::read(&good).unwrap(), b"new arke");
        drop(held);
        let setup = signed(
            "arke-0.9.0-setup.exe",
            b"installer",
            ("arke-0.9.0-setup.exe", "0.9.0"),
        );
        assert!(check_download_with(&setup, "-setup.exe", &verify).is_ok());
        let tarball = signed(
            "arke-0.9.0-linux-x86_64.tar.gz",
            b"tarball",
            ("arke-0.9.0-linux-x86_64.tar.gz", "0.9.0"),
        );
        assert!(check_download_with(&tarball, "-linux-x86_64.tar.gz", &verify).is_ok());

        // Without its signature.
        let bare = dir.join("arke-1.0.0.exe");
        std::fs::write(&bare, b"x").unwrap();
        assert!(matches!(
            check_download_with(&bare, ".exe", &verify),
            Err(UpdateError::BadSignature)
        ));
        assert!(gone(&bare));
        // Changed after it was downloaded.
        std::fs::write(&good, b"other").unwrap();
        assert!(check_download_with(&good, ".exe", &verify).is_err());
        assert!(gone(&good));
        // Signed, but for another version than its name says.
        let renamed = signed("arke-2.0.0.exe", b"new arke", ("arke-0.9.0.exe", "0.9.0"));
        assert!(check_download_with(&renamed, ".exe", &verify).is_err());
        assert!(gone(&renamed));
        // Not a download of this copy's kind.
        let other = signed(
            "arke-0.9.0-arm64.exe",
            b"arm",
            ("arke-0.9.0-arm64.exe", "0.9.0"),
        );
        assert!(check_download_with(&other, ".exe", &verify).is_err());
    }

    #[test]
    fn tells_installed_copies_by_the_uninstaller_next_to_them() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let exe = dir.join("arke.exe");
        std::fs::write(&exe, b"").unwrap();
        assert!(!setup_install_at(&exe));
        std::fs::write(dir.join(SETUP_UNINSTALLER), b"").unwrap();
        assert!(setup_install_at(&exe));
    }
}
