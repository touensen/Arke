// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke release tool: `cargo xtask <command>`.
//!
//! ```text
//! cargo xtask change <patch|minor|major> <text> --area <area> --zh-TW <text> --zh-CN <text>
//!                    [--issues <N,N>] [--behavior] [--highlight <1-4> [--media <name>]]
//!                                                 record a change (.changeset/*.md, knope format,
//!                                                 with the translations; see crates/notes): one
//!                                                 sentence, the part of the notes it is listed
//!                                                 in, the issues it is about, and --behavior when
//!                                                 something works differently after the update; a
//!                                                 highlight is a card on What's new, its picture
//!                                                 .changeset/media/<name>.webp and
//!                                                 <name>-dark.webp
//! cargo xtask status                              next version, pending changes, and what the
//!                                                 highlights still lack; fails when a changeset
//!                                                 can't go into the notes as it is
//! cargo xtask version                             bump version from changesets, write the three
//!                                                 changelogs (CHANGELOG.md, .zh-TW.md, .zh-CN.md)
//!                                                 and move the highlights' pictures into
//!                                                 crates/app/assets/whats_new
//! cargo xtask release-version <stable|rc|nightly> [--number N]
//!                                                 print the version a build would get
//! cargo xtask i18n <status|report|check|missing|merge|add> ...
//!                                                 translation helper for the locale files, and
//!                                                 the tool that adds a language (i18n.rs)
//! cargo xtask licenses                            regenerate THIRD_PARTY_LICENSES.md (cargo-about)
//! cargo xtask headers                             put the copyright and license header on the
//!                                                 source files that lack it (headers.rs)
//! cargo xtask build <stable|rc|nightly> [--number N] [--arch x64|arm64] [--fast]
//!                                                 package the exes into dist/ (exe, installer,
//!                                                 each with a .sha256, the exe's .pdb, notes,
//!                                                 THIRD_PARTY_LICENSES.md); --fast builds the
//!                                                 `release-fast` profile into dist-fast/, for
//!                                                 trying a build on a device, never published
//! cargo xtask publish <stable|rc|nightly> [--number N] [--arch x64|arm64] [--prebuilt]
//!                                                 build (or with --prebuilt take what is in dist/),
//!                                                 then upload to GitHub Releases (repo from
//!                                                 release.toml; needs GITHUB_TOKEN; curl), each
//!                                                 file Arke downloads signed with
//!                                                 MINISIGN_SECRET_KEY (.minisig)
//! cargo xtask sign-check                          check that MINISIGN_SECRET_KEY is the key whose
//!                                                 public half Arke has, without releasing
//! cargo xtask gpui-patches <export|apply|check> ...
//!                                                 keep the GPUI changes in third_party as patch
//!                                                 files against the crates.io packages
//!                                                 (gpui_patches.rs)
//! ```
//!
//! On Linux `build` makes this machine's architecture (`--arch x86_64|aarch64`):
//! `arke-<version>-linux-<arch>.tar.gz` and, with nFPM, the .deb, .rpm and Arch packages of the
//! same program (`packaging/linux/bundle.sh`, see `packaging/linux/README.md`) with its video
//! host `arke-video-host` beside it, and copies install.sh next to them; `publish --prebuilt`
//! uploads the Linux files it finds in dist/.
//!
//! Both architectures are built unless `--arch` picks one: `arke-<version>.exe` (x64) and
//! `arke-<version>-arm64.exe`, and with Inno Setup 6.7.4+ installed (or `ISCC` pointing at
//! `ISCC.exe`) their installers `arke-<version>[-arm64]-setup.exe` (`installer/arke.iss`).
//! `ARKE_REQUIRE_SETUP` makes a missing Inno Setup an error, as the release workflow wants. ARM64 needs the MSVC ARM64 build tools (Visual Studio component
//! "MSVC ARM64/ARM64EC build tools") and `rustup target add aarch64-pc-windows-msvc`.
//!
//! Versions: stable is the `Cargo.toml` version; RC is the version the pending changesets lead to
//! plus `-rc.N`; nightly is that version plus `-nightly.YYYYMMDD`. So 0.2.0-nightly < 0.2.0-rc.1
//! < 0.2.0, which is how the update check compares them.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "command-line tool: prints its output"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};

use notes::{Area, Bump, ChangeText, LANGS};

mod gpui_patches;
mod headers;
mod i18n;
use arke_notes as notes;

fn root() -> PathBuf {
    // tools/xtask -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// On 0.x a major change only bumps the minor version, as in Cargo.
const fn apply(bump: Bump, (major, minor, patch): (u64, u64, u64)) -> (u64, u64, u64) {
    match bump {
        Bump::Major if major == 0 => (0, minor + 1, 0),
        Bump::Major => (major + 1, 0, 0),
        Bump::Minor => (major, minor + 1, 0),
        Bump::Patch => (major, minor, patch + 1),
    }
}

/// One changeset.
struct Change {
    path: PathBuf,
    text: ChangeText,
}

fn changesets() -> Vec<Change> {
    changesets_in(&root())
}

/// The changeset files in `root`'s `.changeset` folder, by name.
fn changeset_files(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root.join(".changeset")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .filter(|p| p.file_name().is_some_and(|n| n != "README.md"))
        .collect();
    paths.sort();
    paths
}

/// The changesets in `root`'s `.changeset` folder, by file name.
fn changesets_in(root: &Path) -> Vec<Change> {
    changeset_files(root)
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            ChangeText::parse(&text).map(|text| Change { path, text })
        })
        .collect()
}

/// What is wrong with the changesets in `root`, as `file: what`: one that can't be read, which
/// [`changesets_in`] passes over, and what [`ChangeText::problems`] says of the others. The notes
/// are looked through by area, and the release bot and the notes find the issues in their field.
fn note_problems(root: &Path) -> Vec<String> {
    changeset_files(root)
        .into_iter()
        .flat_map(|path| {
            let name = path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            let problems = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| ChangeText::parse(&text))
                .map_or_else(
                    || vec!["no \"default: patch\" (or minor, major) at the top".to_owned()],
                    |text| text.problems(),
                );
            problems.into_iter().map(move |p| format!("{name}: {p}"))
        })
        .collect()
}

/// Changesets missing a translation, as `file (languages)`.
fn untranslated(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| {
            let missing: Vec<&str> = LANGS[1..]
                .iter()
                .copied()
                .filter(|l| !c.text.has(l))
                .collect();
            let name = c.path.file_name()?.to_string_lossy().into_owned();
            (!missing.is_empty()).then(|| format!("{name} ({})", missing.join(", ")))
        })
        .collect()
}

/// Where a highlight's pictures wait for the release: `.changeset/media/<name>.webp` and
/// `<name>-dark.webp`.
const CHANGESET_MEDIA: &str = ".changeset/media";
/// Where the released version's pictures are built into Arke from (`crates/app/build.rs`).
const APP_MEDIA: &str = "crates/app/assets/whats_new";
/// A highlight's picture files after its name: the light theme's and the dark theme's.
const MEDIA_FILES: [&str; 2] = [".webp", "-dark.webp"];
/// The largest a picture file may be: they are built into the exe.
const MAX_MEDIA_BYTES: u64 = 500 * 1024;

/// A changeset's file name, for messages.
fn file_name(change: &Change) -> String {
    change
        .path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned())
}

/// Whether `name` can name a picture: lowercase letters, digits and `-`, as file names and the
/// changelog's `<!-- media: name -->` take it, and not ending as a dark picture's file does.
fn valid_media_name(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with("-dark")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The files of `pictures`: the light and the dark one of each.
fn media_files(pictures: &[String]) -> impl Iterator<Item = String> {
    pictures
        .iter()
        .flat_map(|picture| MEDIA_FILES.map(|end| format!("{picture}{end}")))
}

/// What is wrong with the highlights of `changes` (a release refuses them) and what only looks
/// wrong (`status` says so): at most four, each place once, a card title in every language,
/// and each picture's two files in `root`'s `.changeset/media`, none over 500 KB. A feature
/// release (`bump` minor or more) without any highlight is only a warning.
fn highlight_report(root: &Path, changes: &[Change], bump: Bump) -> (Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    let highlighted: Vec<&Change> = changes
        .iter()
        .filter(|c| c.text.highlight.is_some())
        .collect();
    if highlighted.len() > usize::from(notes::MAX_HIGHLIGHTS) {
        problems.push(format!(
            "{} highlights; a version has at most {}",
            highlighted.len(),
            notes::MAX_HIGHLIGHTS
        ));
    }
    if highlighted.is_empty() && bump >= Bump::Minor {
        warnings.push(
            "a feature release without highlights: mark up to four changes with highlight: N \
             (cargo xtask change ... --highlight N --media NAME)"
                .to_owned(),
        );
    }
    let mut places = std::collections::BTreeSet::new();
    for c in &highlighted {
        let name = file_name(c);
        let place = c.text.highlight.unwrap_or_default();
        if !(1..=notes::MAX_HIGHLIGHTS).contains(&place) {
            problems.push(format!(
                "{name}: highlight: {place}; the places are 1 to {}",
                notes::MAX_HIGHLIGHTS
            ));
        } else if !places.insert(place) {
            problems.push(format!("{name}: another highlight is at place {place} too"));
        }
        let untitled: Vec<&str> = LANGS
            .iter()
            .copied()
            .filter(|l| !c.text.has_title(l))
            .collect();
        if !untitled.is_empty() {
            problems.push(format!(
                "{name}: no card title (a \"# Title\" line at the top of the text) in {}",
                untitled.join(", ")
            ));
        }
    }
    let mut pictures = std::collections::BTreeSet::new();
    for c in changes {
        let Some(media) = &c.text.media else {
            continue;
        };
        let name = file_name(c);
        if c.text.highlight.is_none() {
            warnings.push(format!(
                "{name}: media: {media} without highlight: N is never shown"
            ));
            continue;
        }
        let own = c.text.pictures();
        if own.iter().any(|picture| !pictures.insert(picture.clone())) {
            problems.push(format!(
                "{name}: media: {media} is another highlight's picture too"
            ));
            continue;
        }
        if !valid_media_name(media) {
            problems.push(format!(
                "{name}: media: {media}; use lowercase letters, digits and -, not ending in -dark"
            ));
            continue;
        }
        for file in media_files(&own) {
            let file = root.join(CHANGESET_MEDIA).join(file);
            match std::fs::metadata(&file) {
                Ok(meta) if meta.len() > MAX_MEDIA_BYTES => problems.push(format!(
                    "{name}: {} is {} KB; at most {} KB",
                    file.display(),
                    meta.len().div_ceil(1024),
                    MAX_MEDIA_BYTES / 1024
                )),
                Ok(_) => {}
                Err(_) => problems.push(format!("{name}: {} not found", file.display())),
            }
        }
    }
    (problems, warnings)
}

/// The released version's pictures in place of the last ones, when it has highlights: empties
/// `APP_MEDIA` of pictures, then moves the highlights' files there from `.changeset/media`
/// (removed once empty). A version without highlights keeps the last ones, so an update past a
/// feature release to a fix release still shows that release's cards with their pictures.
fn move_media(root: &Path, changes: &[Change]) -> Result<()> {
    if !changes.iter().any(|c| c.text.highlight.is_some()) {
        return Ok(());
    }
    let dest = root.join(APP_MEDIA);
    std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
    let entries =
        std::fs::read_dir(&dest).with_context(|| format!("reading {}", dest.display()))?;
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().is_some_and(|e| e == "webp") {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    let source = root.join(CHANGESET_MEDIA);
    for change in changes.iter().filter(|c| c.text.highlight.is_some()) {
        for file in media_files(&change.text.pictures()) {
            let from = source.join(&file);
            let to = dest.join(&file);
            std::fs::copy(&from, &to)
                .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
            std::fs::remove_file(&from).with_context(|| format!("removing {}", from.display()))?;
        }
    }
    // Gone once nothing is left in it; a picture no highlight names stays, for someone to see.
    if std::fs::read_dir(&source).is_ok_and(|mut d| d.next().is_none()) {
        std::fs::remove_dir(&source).with_context(|| format!("removing {}", source.display()))?;
    }
    Ok(())
}

fn cargo_toml() -> PathBuf {
    root().join("Cargo.toml")
}

/// Workspace version (`[workspace.package] version`).
fn current_version() -> Result<(u64, u64, u64)> {
    let path = cargo_toml();
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("version = \""))
        .context("no version found in Cargo.toml")?;
    parse_triple(line.split('"').nth(1).unwrap_or_default())
}

fn parse_triple(v: &str) -> Result<(u64, u64, u64)> {
    let mut parts = v.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) => Ok((a, b, c)),
        _ => bail!("unrecognized version: {v}"),
    }
}

fn fmt_triple((a, b, c): (u64, u64, u64)) -> String {
    format!("{a}.{b}.{c}")
}

/// Version the pending changesets lead to (patch if there are none).
fn next_version(changes: &[Change]) -> Result<(u64, u64, u64)> {
    Ok(apply(pending_bump(changes), current_version()?))
}

/// Today's date (UTC) as YYYYMMDD.
fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let (y, m, d) = civil(days);
    format!("{y:04}{m:02}{d:02}")
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(root())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `repo = "owner/name"` from `release.toml`: the GitHub repo that hosts releases.
fn releases_repo() -> String {
    std::fs::read_to_string(root().join("release.toml"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "repo").then(|| v.trim().trim_matches('"').to_string())
        })
        .unwrap_or_default()
}

fn value_of(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

/// Full license texts of everything in arke.exe, generated by cargo-about from `about.toml` and
/// `about.hbs`. The exe embeds it (Settings › About › Licenses) and each release carries it.
const LICENSES: &str = "THIRD_PARTY_LICENSES.md";

/// Regenerates `THIRD_PARTY_LICENSES.md` for the crates in arke.exe, and after them those only
/// Linux's video host `arke-video-host` has (offline: only the license files in the local
/// registry, so the output depends on nothing but `Cargo.lock`).
fn cmd_licenses() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // cargo-about reads `cargo metadata` for every platform, so crates a Windows build never
    // downloads (macOS-only ones) must be in the registry first; a fresh CI runner lacks them.
    let fetched = Command::new(&cargo)
        .args(["fetch", "--locked"])
        .current_dir(root())
        .status()
        .with_context(|| format!("running {cargo} fetch"))?;
    ensure!(fetched.success(), "cargo fetch failed");
    let about = |manifest: &str, out: &[&str]| -> Result<()> {
        let status = Command::new(&cargo)
            .args([
                "about",
                "generate",
                "--locked",
                "--offline",
                "--fail",
                "-c",
                "about.toml",
                "-m",
                manifest,
            ])
            .args(out)
            .current_dir(root())
            .status()
            .with_context(|| format!("running {cargo} about"))?;
        ensure!(
            status.success(),
            "cargo about failed; install it with: cargo install cargo-about --locked --features cli"
        );
        Ok(())
    };
    about("crates/app/Cargo.toml", &["-o", LICENSES, "about.hbs"])?;
    let json = |manifest: &str| -> Result<serde_json::Value> {
        let dir = std::env::temp_dir().join(format!("arke-about-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let out = dir.join("about.json");
        let path = out.to_string_lossy().into_owned();
        let ran = about(manifest, &["--format", "json", "-o", &path]);
        let text = ran.and_then(|()| Ok(std::fs::read_to_string(&out)?));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(serde_json::from_str(&text?)?)
    };
    let app = json("crates/app/Cargo.toml")?;
    let host = json("crates/video-host/Cargo.toml")?;
    let mut text = std::fs::read_to_string(root().join(LICENSES))?;
    text.push_str(&host_only_licenses(&app, &host));
    std::fs::write(root().join(LICENSES), text)?;
    println!("wrote {LICENSES}");
    Ok(())
}

/// The section of `THIRD_PARTY_LICENSES.md` for the crates in cargo-about's `host` listing
/// (`--format json`) that `app`'s hasn't, laid out as `about.hbs` lays out the others.
fn host_only_licenses(app: &serde_json::Value, host: &serde_json::Value) -> String {
    use std::fmt::Write as _;

    let crate_of = |user: &serde_json::Value| {
        let c = &user["crate"];
        (
            c["name"].as_str().unwrap_or_default().to_owned(),
            c["version"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let licenses =
        |about: &serde_json::Value| about["licenses"].as_array().cloned().unwrap_or_default();
    let in_app: std::collections::HashSet<_> = licenses(app)
        .iter()
        .flat_map(|l| l["used_by"].as_array().cloned().unwrap_or_default())
        .map(|u| crate_of(&u))
        .collect();
    let mut out = String::from(
        "\n# Also in arke-video-host\n\nLinux's video player (`arke-video-host`, beside `arke`) \
         also includes these crates.\n",
    );
    let mut any = false;
    for license in licenses(host) {
        let users: Vec<_> = license["used_by"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|u| !in_app.contains(&crate_of(u)))
            .collect();
        if users.is_empty() {
            continue;
        }
        any = true;
        let name = license["name"].as_str().unwrap_or_default();
        let _ = write!(out, "\n## {name}\n\nUsed by:\n\n");
        for user in &users {
            let (crate_name, version) = crate_of(user);
            let _ = match user["crate"]["repository"].as_str() {
                Some(repo) => writeln!(out, "- {crate_name} {version} ({repo})"),
                None => writeln!(out, "- {crate_name} {version}"),
            };
        }
        let text = license["text"].as_str().unwrap_or_default();
        let _ = write!(out, "\n````text\n{text}\n````\n");
    }
    if any { out } else { String::new() }
}

/// Full version for this build.
fn release_version(channel: &str, args: &[String]) -> Result<String> {
    let changes = changesets();
    match channel {
        "stable" => {
            ensure!(
                changes.is_empty(),
                "{} unused changesets: run cargo xtask version before a stable release",
                changes.len()
            );
            Ok(fmt_triple(current_version()?))
        }
        "rc" => {
            let next = fmt_triple(next_version(&changes)?);
            // Not given: number of local v<version>-rc.* tags plus one.
            let number = if let Some(n) = value_of(args, "--number") {
                n.parse::<u32>()
                    .with_context(|| format!("invalid --number: {n}"))?
            } else {
                let tags = git(&["tag", "-l", &format!("v{next}-rc.*")]).unwrap_or_default();
                u32::try_from(tags.lines().count()).unwrap_or(0) + 1
            };
            Ok(format!("{next}-rc.{number}"))
        }
        "nightly" => Ok(format!(
            "{}-nightly.{}",
            fmt_triple(next_version(&changes)?),
            today()
        )),
        other => bail!("unknown channel: {other} (stable, rc, nightly)"),
    }
}

/// Release notes: this version's CHANGELOG section for stable, pending changesets for RC and
/// nightly.
fn release_notes(channel: &str, version: &str) -> String {
    if channel == "stable" {
        let changelog = std::fs::read_to_string(root().join("CHANGELOG.md")).unwrap_or_default();
        let head = format!("## {version}");
        if let Some(at) = changelog.find(&head) {
            let rest = &changelog[at + head.len()..];
            let end = rest.find("\n## ").unwrap_or(rest.len());
            return rest[..end].trim().to_string();
        }
        return String::new();
    }
    let changes = changesets();
    if changes.is_empty() {
        return "(No changes recorded for this build.)".into();
    }
    section(&changes, "en")
}

/// The notes of `changes` in `lang` ([`notes::section`]).
fn section(changes: &[Change], lang: &str) -> String {
    let texts: Vec<&ChangeText> = changes.iter().map(|c| &c.text).collect();
    notes::section(&texts, lang)
}

/// The changeset file `cargo xtask change <args>` asks for; an error when it couldn't go into the
/// notes as it is ([`ChangeText::problems`]).
fn new_changeset(args: &[String]) -> Result<String> {
    const USAGE: &str = "usage: cargo xtask change <patch|minor|major> <summary> --area <area> \
                         --zh-TW <text> --zh-CN <text> [--issues <N,N>] [--behavior] \
                         [--highlight <1-4> [--media <name>]]";
    let bump = args.first().and_then(|b| Bump::parse(b)).context(USAGE)?;
    // English words until the first --lang option; each option but --behavior takes the next
    // argument.
    let mut english = Vec::new();
    let mut translations: Vec<(&str, String)> = Vec::new();
    let mut area: Option<Area> = None;
    let mut behavior = false;
    let mut issues: Vec<u64> = Vec::new();
    let mut highlight: Option<u8> = None;
    let mut media: Option<String> = None;
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.strip_prefix("--") {
            Some("area") => {
                let slug = rest
                    .next()
                    .with_context(|| format!("--area needs one of {}", Area::slugs()))?;
                area =
                    Some(Area::parse(slug).with_context(|| {
                        format!("--area {slug}: the areas are {}", Area::slugs())
                    })?);
            }
            Some("behavior") => behavior = true,
            Some("issues") => {
                let list = rest.next().context("--issues needs issue numbers")?;
                issues = notes::parse_issues(list)
                    .with_context(|| format!("--issues {list}: write them as 312,1199"))?;
            }
            Some("highlight") => {
                let place = rest.next().with_context(|| {
                    format!("--highlight needs a place, 1 to {}", notes::MAX_HIGHLIGHTS)
                })?;
                let place = place
                    .parse::<u8>()
                    .ok()
                    .filter(|p| (1..=notes::MAX_HIGHLIGHTS).contains(p))
                    .with_context(|| {
                        format!(
                            "--highlight {place}: the places are 1 to {}",
                            notes::MAX_HIGHLIGHTS
                        )
                    })?;
                highlight = Some(place);
            }
            Some("media") => {
                let name = rest.next().context("--media needs a name")?;
                ensure!(
                    valid_media_name(name),
                    "--media {name}: use lowercase letters, digits and -"
                );
                media = Some(name.clone());
            }
            Some(lang) => {
                let lang = LANGS[1..]
                    .iter()
                    .copied()
                    .find(|l| l.eq_ignore_ascii_case(lang))
                    .with_context(|| format!("unknown option --{lang}; {USAGE}"))?;
                let text = rest
                    .next()
                    .with_context(|| format!("--{lang} needs a text"))?;
                translations.push((lang, text.trim().to_string()));
            }
            None => english.push(arg.as_str()),
        }
    }
    let summary = english.join(" ");
    ensure!(!summary.trim().is_empty(), "a summary is required");
    ensure!(
        media.is_none() || highlight.is_some(),
        "--media is a highlight's picture: give --highlight too"
    );
    let area = area.with_context(|| format!("--area is required: one of {}", Area::slugs()))?;
    let mut texts: Vec<(&str, &str)> = vec![("en", summary.trim())];
    texts.extend(translations.iter().map(|(l, t)| (*l, t.as_str())));
    let file = notes::Front {
        bump,
        area,
        behavior,
        issues: &issues,
        highlight,
        media: media.as_deref(),
    }
    .to_file(&texts);
    let problems = ChangeText::parse(&file).map_or_default(|c| c.problems());
    ensure!(problems.is_empty(), "{}", problems.join("\n"));
    Ok(file)
}

fn cmd_change(args: &[String]) -> Result<()> {
    let file = new_changeset(args)?;
    let change = ChangeText::parse(&file).context("the changeset can't be read back")?;
    let dir = root().join(".changeset");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let slug: String = change
        .text("en")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(24)
        .collect::<String>()
        .to_lowercase();
    let name = if slug.is_empty() {
        format!("{stamp}.md")
    } else {
        format!("{stamp}-{slug}.md")
    };
    let path = dir.join(name);
    std::fs::write(&path, &file).with_context(|| format!("writing {}", path.display()))?;
    println!("recorded: {}", path.display());
    if change.highlight.is_some() {
        println!("a highlight: start each language's text with its card title, a \"# Title\" line");
        println!("to show it in steps, add \"## Step\" lines, each with its text under it");
    }
    if let Some(media) = &change.media {
        println!(
            "its picture: {CHANGESET_MEDIA}/{media}.webp and {media}-dark.webp (the light and the \
             dark theme's), each at most 500 KB; .changeset/README.md has the sizes"
        );
    }
    let missing: Vec<&str> = LANGS[1..]
        .iter()
        .copied()
        .filter(|l| !change.has(l))
        .collect();
    if !missing.is_empty() {
        println!(
            "still to add before the release: {} (a <!-- lang --> block in the file)",
            missing.join(", ")
        );
    }
    Ok(())
}

fn cmd_status() -> Result<()> {
    let changes = changesets();
    let current = fmt_triple(current_version()?);
    let next = fmt_triple(next_version(&changes)?);
    println!("current version: {current}");
    println!(
        "these changes bump to: {next} ({} changesets)",
        changes.len()
    );
    if !changes.is_empty() {
        println!("\n{}", section(&changes, "en"));
    }
    let missing = untranslated(&changes);
    if !missing.is_empty() {
        println!("\nnot translated yet:\n  {}", missing.join("\n  "));
    }
    let (problems, warnings) = highlight_report(&root(), &changes, pending_bump(&changes));
    if !problems.is_empty() {
        println!(
            "\nhighlights to fix before the release:\n  {}",
            problems.join("\n  ")
        );
    }
    if !warnings.is_empty() {
        println!("\nhighlights:\n  {}", warnings.join("\n  "));
    }
    check_notes(&root())
}

/// Fails with what [`note_problems`] says of `root`'s changesets.
fn check_notes(root: &Path) -> Result<()> {
    let problems = note_problems(root);
    ensure!(
        problems.is_empty(),
        "these changesets can't go into the notes (.changeset/README.md has the form):\n  {}",
        problems.join("\n  ")
    );
    Ok(())
}

/// The largest bump among `changes` (patch if there are none), as [`next_version`] applies it.
fn pending_bump(changes: &[Change]) -> Bump {
    changes
        .iter()
        .map(|c| c.text.bump)
        .max()
        .unwrap_or(Bump::Patch)
}

fn cmd_version() -> Result<()> {
    check_notes(&root())?;
    let changes = changesets();
    ensure!(
        !changes.is_empty(),
        "no changesets: record what changed with cargo xtask change first"
    );
    let missing = untranslated(&changes);
    ensure!(
        missing.is_empty(),
        "every changeset needs its zh-TW and zh-CN text (Arke shows the notes in the user's \
         language); missing:\n  {}",
        missing.join("\n  ")
    );
    let (problems, _) = highlight_report(&root(), &changes, pending_bump(&changes));
    ensure!(
        problems.is_empty(),
        "the highlights aren't ready (What's new shows them as cards):\n  {}",
        problems.join("\n  ")
    );
    let current = fmt_triple(current_version()?);
    let next = fmt_triple(next_version(&changes)?);
    write_version(&root(), &changes, &current, &next, &today())?;
    println!(
        "{current} -> {next}: updated Cargo.toml and the changelogs, used {} changesets",
        changes.len()
    );
    println!("next: git commit, git tag v{next}, cargo xtask publish stable");
    Ok(())
}

/// Releases `changes` in `root` as version `next` on `date` (YYYYMMDD): the version in
/// Cargo.toml, the three changelogs, the highlights' pictures in place of the last ones when it
/// has highlights ([`move_media`]), and the changesets deleted.
fn write_version(
    root: &Path,
    changes: &[Change],
    current: &str,
    next: &str,
    date: &str,
) -> Result<()> {
    // Cargo.toml: replace only the [workspace.package] line.
    let path = root.join("Cargo.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let old = format!("version = \"{current}\"");
    ensure!(text.contains(&old), "{old} not found in Cargo.toml");
    std::fs::write(
        &path,
        text.replacen(&old, &format!("version = \"{next}\""), 1),
    )
    .with_context(|| format!("writing {}", path.display()))?;
    // The changelogs: newest version on top.
    for lang in LANGS {
        let entry = format!(
            "## {next} ({}-{}-{})\n\n{}\n\n",
            &date[..4],
            &date[4..6],
            &date[6..],
            section(changes, lang)
        );
        let changelog_path = root.join(notes::changelog_file(lang));
        let changelog = std::fs::read_to_string(&changelog_path)
            .unwrap_or_else(|_| notes::changelog_header(lang).into());
        std::fs::write(&changelog_path, with_entry(&changelog, &entry, lang))
            .with_context(|| format!("writing {}", changelog_path.display()))?;
    }
    move_media(root, changes)?;
    for c in changes {
        std::fs::remove_file(&c.path).with_context(|| format!("removing {}", c.path.display()))?;
    }
    Ok(())
}

/// `changelog` with `entry` above its newest version.
fn with_entry(changelog: &str, entry: &str, lang: &str) -> String {
    let (head, rest) = changelog
        .find("\n## ")
        .map_or((changelog, ""), |at| changelog.split_at(at + 1));
    let head = if head.trim().is_empty() {
        notes::changelog_header(lang)
    } else {
        head
    };
    format!("{}\n\n{entry}{rest}", head.trim_end())
}

/// A Windows architecture Arke ships for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Arch {
    /// `--arch` value
    name: &'static str,
    /// Rust target triple
    target: &'static str,
    /// Added to the exe name; the updater looks for its own (`update::ARCH_SUFFIX`)
    suffix: &'static str,
}

/// x64 first: it is uploaded first, so older x64 builds that take the first `arke-*.exe` asset
/// keep getting theirs.
const ARCHES: [Arch; 2] = [
    Arch {
        name: "x64",
        target: "x86_64-pc-windows-msvc",
        suffix: "",
    },
    Arch {
        name: "arm64",
        target: "aarch64-pc-windows-msvc",
        suffix: "-arm64",
    },
];

/// The architectures `--arch` asks for (all by default).
fn arches(args: &[String]) -> Result<Vec<Arch>> {
    match value_of(args, "--arch").as_deref() {
        None | Some("all") => Ok(ARCHES.to_vec()),
        Some(name) => ARCHES
            .iter()
            .find(|a| a.name == name)
            .map(|a| vec![*a])
            .with_context(|| format!("unknown --arch {name} (x64, arm64 or all)")),
    }
}

/// The Linux architectures Arke ships for: a tarball and packages each
/// (`packaging/linux/bundle.sh`). The updater looks for its own tarball (`update::asset_suffix`).
const LINUX_ARCHES: [Arch; 2] = [
    Arch {
        name: "x86_64",
        target: "x86_64-unknown-linux-gnu",
        suffix: "-linux-x86_64",
    },
    Arch {
        name: "aarch64",
        target: "aarch64-unknown-linux-gnu",
        suffix: "-linux-aarch64",
    },
];

/// The Linux architecture `--arch` asks for, by default this machine's: bundle.sh runs the
/// program it packages, so each is built on its own kind of machine.
fn linux_arch(args: &[String]) -> Result<Arch> {
    let name = value_of(args, "--arch").unwrap_or_else(|| std::env::consts::ARCH.to_owned());
    LINUX_ARCHES
        .iter()
        .find(|a| a.name == name)
        .copied()
        .with_context(|| format!("unknown --arch {name} on Linux (x86_64 or aarch64)"))
}

/// What a Linux release has per architecture, by the end of its name: the tarball install.sh
/// installs and Arke updates from, then the .deb, .rpm and Arch packages (with nFPM).
const LINUX_FILES: [&str; 4] = [".tar.gz", ".deb", ".rpm", ".pkg.tar.zst"];

/// Release asset names of the Linux files for `arch`, the tarball first.
fn linux_names(version: &str, arch: Arch) -> Vec<String> {
    LINUX_FILES
        .iter()
        .map(|ext| format!("arke-{version}{}{ext}", arch.suffix))
        .collect()
}

/// The per-user Linux installer (`packaging/linux/install.sh`), published with each release, so
/// `releases/latest/download/install.sh` is the latest one.
const INSTALL_SCRIPT: &str = "install.sh";

/// Packages the Linux `program` for `arch` into `dist` with `packaging/linux/bundle.sh`, each file
/// with a .sha256, and puts install.sh next to them. Returns the files, the tarball first.
fn package_linux(version: &str, arch: Arch, program: &Path, dist: &Path) -> Result<Vec<PathBuf>> {
    let status = Command::new("sh")
        .arg(root().join("packaging").join("linux").join("bundle.sh"))
        .args([version, arch.name])
        .arg(program)
        .arg(dist)
        .status()
        .context("running packaging/linux/bundle.sh")?;
    ensure!(status.success(), "bundle.sh failed");
    let mut made = Vec::new();
    for name in linux_names(version, arch) {
        let file = dist.join(&name);
        // Without nFPM there are no packages, only the tarball (checked below).
        if !file.is_file() {
            continue;
        }
        let (hash, len) = write_sha256(&file)?;
        println!(
            "done: {} ({:.1} MB, SHA-256 {hash})",
            file.display(),
            len as f64 / 1_048_576.0
        );
        made.push(file);
    }
    let tarball = dist.join(&linux_names(version, arch)[0]);
    ensure!(
        made.first() == Some(&tarball),
        "{} was not made",
        tarball.display()
    );
    let script = dist.join(INSTALL_SCRIPT);
    std::fs::copy(
        root().join("packaging").join("linux").join(INSTALL_SCRIPT),
        &script,
    )
    .with_context(|| format!("copying install.sh to {}", script.display()))?;
    write_sha256(&script)?;
    made.push(script);
    Ok(made)
}

/// Release asset name of the exe for `arch`.
fn exe_name(version: &str, arch: Arch) -> String {
    format!("arke-{version}{}.exe", arch.suffix)
}

/// Release asset name of the symbols (PDB) of the exe for `arch`: the function names that turn a
/// crash log's `arke.exe+0x…` offsets into code (#1356). Public symbols only (`strip =
/// "debuginfo"`): names, no source lines.
fn pdb_name(version: &str, arch: Arch) -> String {
    format!("arke-{version}{}.pdb", arch.suffix)
}

/// Release asset name of the installer for `arch`.
fn setup_name(version: &str, arch: Arch) -> String {
    format!("arke-{version}{}-setup.exe", arch.suffix)
}

/// The exes and installers of a stable release by the name without a version that the README's
/// `https://github.com/<repo>/releases/latest/download/<name>` links use: (name with the version,
/// name without it), `arke-0.12.0-setup.exe` and `arke-setup.exe`, `arke-0.12.0-arm64.exe` and
/// `arke-arm64.exe`. GitHub's `latest` link needs one name that stays the same from release to
/// release. The Linux tarballs too (`arke-linux-x86_64.tar.gz`), for install.sh.
fn latest_names(version: &str) -> Vec<(String, String)> {
    let windows = ARCHES.iter().flat_map(|arch| {
        [
            (
                setup_name(version, *arch),
                format!("arke{}-setup.exe", arch.suffix),
            ),
            (exe_name(version, *arch), format!("arke{}.exe", arch.suffix)),
        ]
    });
    let linux = LINUX_ARCHES.iter().map(|arch| {
        (
            linux_names(version, *arch).swap_remove(0),
            format!("arke{}.tar.gz", arch.suffix),
        )
    });
    windows.chain(linux).collect()
}

/// Makes the fixed-name copies ([`latest_names`]) of a stable release's files next to them, each
/// with its own `.sha256` naming the fixed file, so they go through the same signing and upload
/// as the versioned files. Returns the copies; a name whose versioned file wasn't packaged (no
/// Inno Setup) is skipped.
fn make_latest_copies(packaged: &[PathBuf], version: &str) -> Result<Vec<PathBuf>> {
    let mut copies = Vec::new();
    for (versioned, fixed) in latest_names(version) {
        let made = packaged.iter().find(|f| {
            f.file_name()
                .is_some_and(|n| n.to_string_lossy() == versioned)
        });
        if let Some(file) = made {
            let copy = file.with_file_name(&fixed);
            std::fs::copy(file, &copy)
                .with_context(|| format!("copying {} to {}", file.display(), copy.display()))?;
            write_sha256(&copy)?;
            copies.push(copy);
        }
    }
    Ok(copies)
}

/// The release page: the download table, then the notes. Arke's own notes file stays the list.
/// The Linux row is there when the release has Linux files.
fn release_page(repo: &str, version: &str, packaged: &[PathBuf], notes: &str) -> String {
    let linux = packaged
        .iter()
        .any(|f| f.to_string_lossy().ends_with(LINUX_FILES[0]));
    format!("{}\n\n{notes}", download_table(repo, version, linux))
}

/// The table that opens the release page: the installer and the portable exe for each
/// architecture, linked to this release's files (`repo` is `owner/name`); with `linux`, a row
/// with the Linux tarball and packages too (x86_64 under x64, aarch64 under ARM64).
fn download_table(repo: &str, version: &str, linux: bool) -> String {
    let link = |file: &str, label: &str| {
        format!("[{label}](https://github.com/{repo}/releases/download/v{version}/{file})")
    };
    let row = |label: &str, name: fn(&str, Arch) -> String| {
        let cells: Vec<String> = ARCHES
            .iter()
            .map(|arch| {
                let file = name(version, *arch);
                link(&file, &file)
            })
            .collect();
        format!("| **{label}** | {} |", cells.join(" | "))
    };
    let mut table = format!(
        "| | x64 | ARM64 |\n| --- | --- | --- |\n{}\n{}",
        row("Installer", setup_name),
        row("Portable", exe_name)
    );
    if linux {
        let cells: Vec<String> = LINUX_ARCHES
            .iter()
            .map(|arch| {
                let names = linux_names(version, *arch);
                let labels = ["tar.gz", ".deb", ".rpm", "Arch"];
                let links: Vec<String> = names
                    .iter()
                    .zip(labels)
                    .map(|(file, label)| link(file, label))
                    .collect();
                links.join(" · ")
            })
            .collect();
        let _ = write!(table, "\n| **Linux** | {} |", cells.join(" | "));
    }
    table
}

/// Inno Setup's compiler: `ISCC`, or where its installer puts it.
fn iscc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ISCC") {
        return Some(PathBuf::from(path));
    }
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| {
            let base = PathBuf::from(base);
            if base.ends_with("Local") {
                base.join("Programs")
            } else {
                base
            }
        })
        .map(|base| base.join("Inno Setup 6").join("ISCC.exe"))
        .find(|path| path.is_file())
}

/// Writes `<file>.sha256` next to `file` and returns the hash.
fn write_sha256(file: &Path) -> Result<(String, u64)> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let hash = Sha256::digest(&bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
    let name = file
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let sha_path = file.with_file_name(format!("{name}.sha256"));
    std::fs::write(&sha_path, format!("{hash}  {name}\n"))
        .with_context(|| format!("writing {}", sha_path.display()))?;
    Ok((hash, bytes.len() as u64))
}

/// The update signing key from `MINISIGN_SECRET_KEY` (an unencrypted minisign secret key, as
/// `minisign -G -W` writes it; the release workflow passes the repository secret). The public half
/// is built into Arke (`update_sig.rs`).
fn signing_key() -> Result<minisign::SecretKey> {
    let text = std::env::var("MINISIGN_SECRET_KEY")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .context("MINISIGN_SECRET_KEY must be set: Arke only installs signed updates")?;
    secret_key_from(&text)
}

/// An unencrypted minisign secret key from its text: the whole file or the key line alone. Read
/// as bytes, not through `SecretKeyBox::into_secret_key`: that checks a checksum the minisign
/// crate leaves empty in the unencrypted keys it makes, so it took the right key for a wrong
/// password. Whether the key is the right one is checked by signing with it ([`check_key`]).
fn secret_key_from(text: &str) -> Result<minisign::SecretKey> {
    use base64::Engine as _;
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .context("MINISIGN_SECRET_KEY has no key line")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(line)
        .map_err(|e| anyhow!("MINISIGN_SECRET_KEY isn't base64: {e}"))?;
    minisign::SecretKey::from_bytes(&bytes).map_err(|e| anyhow!("MINISIGN_SECRET_KEY: {e}"))
}

/// What a signature vouches for besides the bytes: the release asset name and the version, so a
/// signature can't stand for another file or an older version (`update_sig.rs` checks both).
fn trusted_comment(asset: &str, version: &str) -> String {
    format!("file:{asset} version:{version}")
}

/// Signs `file`, published as `asset`, into `dist/<asset>.minisig`; returns that path.
fn sign(file: &Path, asset: &str, version: &str, key: &minisign::SecretKey) -> Result<PathBuf> {
    let data = std::fs::File::open(file).with_context(|| format!("reading {}", file.display()))?;
    let signature = minisign::sign(
        None,
        key,
        data,
        Some(&trusted_comment(asset, version)),
        Some("arke update signature"),
    )
    .map_err(|e| anyhow!("signing {}: {e}", file.display()))?;
    // A key that isn't the one built into Arke would publish a release no Arke can update to.
    let keys = arke_keys()?;
    let checks = keys.iter().any(|key| {
        std::fs::File::open(file)
            .is_ok_and(|data| minisign::verify(key, &signature, data, true, false, false).is_ok())
    });
    ensure!(
        checks,
        "the signing key doesn't match the update keys in {UPDATE_KEYS_FILE}"
    );
    let path = root().join("dist").join(format!("{asset}.minisig"));
    std::fs::write(&path, signature.to_string())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Whether `key` signs what Arke's update keys accept: signs a few bytes in memory and checks
/// them. The release checks every file it signs too ([`sign`]); this answers before a release.
fn check_key(key: &minisign::SecretKey) -> Result<()> {
    const PROBE: &[u8] = b"arke update key check";
    let signature = minisign::sign(
        None,
        key,
        std::io::Cursor::new(PROBE),
        Some("arke key check"),
        None,
    )
    .map_err(|e| anyhow!("signing: {e}"))?;
    let checks = arke_keys()?.iter().any(|public| {
        minisign::verify(
            public,
            &signature,
            std::io::Cursor::new(PROBE),
            true,
            false,
            false,
        )
        .is_ok()
    });
    ensure!(
        checks,
        "the signing key doesn't match the update keys in {UPDATE_KEYS_FILE}"
    );
    Ok(())
}

/// `cargo xtask sign-check`: the CI secret against the keys built into Arke.
fn cmd_sign_check() -> Result<()> {
    check_key(&signing_key()?)?;
    println!("MINISIGN_SECRET_KEY matches the update key built into Arke");
    Ok(())
}

/// Where Arke's update public keys are (`KEYS`).
const UPDATE_KEYS_FILE: &str = "crates/app/src/update_sig.rs";

/// The update public keys built into Arke, read from its source.
fn arke_keys() -> Result<Vec<minisign::PublicKey>> {
    let source = std::fs::read_to_string(root().join(UPDATE_KEYS_FILE))
        .with_context(|| format!("reading {UPDATE_KEYS_FILE}"))?;
    let keys: Vec<minisign::PublicKey> = source
        .split('"')
        .filter(|part| part.starts_with("RW"))
        .filter_map(|part| minisign::PublicKey::from_base64(part).ok())
        .collect();
    ensure!(
        !keys.is_empty(),
        "no update keys found in {UPDATE_KEYS_FILE}"
    );
    Ok(keys)
}

/// Release asset name of the notes in `lang`: the English release notes, or the changelog in
/// another language (Arke shows the new version's part of it before updating).
fn notes_asset(version: &str, lang: &str) -> String {
    if lang == "en" {
        format!("arke-{version}-notes.md")
    } else {
        format!("arke-{version}-changelog.{lang}.md")
    }
}

/// Builds the installer around `exe` with Inno Setup; returns its path.
fn build_setup(iscc: &Path, version: &str, arch: Arch, exe: &Path, dist: &Path) -> Result<PathBuf> {
    let status = Command::new(iscc)
        .arg("/Q")
        .arg(format!("/DAppVersion={version}"))
        .arg(format!("/DArch={}", arch.name))
        .arg(format!("/DSourceExe={}", exe.display()))
        .arg(format!("/O{}", dist.display()))
        .arg(root().join("installer").join("arke.iss"))
        .status()
        .with_context(|| format!("running {}", iscc.display()))?;
    ensure!(status.success(), "Inno Setup failed");
    let setup = dist.join(setup_name(version, arch));
    ensure!(setup.is_file(), "{} was not made", setup.display());
    Ok(setup)
}

/// Packages release builds as dist/arke-<version>[-arm64].exe and, with Inno Setup, the
/// installers, each with a .sha256, plus release notes. Returns (version, file paths). On Linux
/// it builds for this machine's architecture and packages with [`package_linux`] instead.
fn cmd_build(args: &[String]) -> Result<(String, Vec<PathBuf>)> {
    let channel = args.first().map_or_default(String::as_str);
    let version = release_version(channel, args)?;
    // Before compiling: the exe embeds this file.
    cmd_licenses()?;
    let commit = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_default();
    let repo = releases_repo();
    println!("building Arke {version} ({channel})...");
    let linux = cfg!(target_os = "linux");
    let arches = if linux {
        vec![linux_arch(args)?]
    } else {
        arches(args)?
    };
    let target_dir = root().join("target").join("dist");
    // `--fast`: no LTO, incremental (`release-fast` in Cargo.toml), many minutes less
    // than the fat-LTO release. Its exes go to dist-fast/, so `publish --prebuilt` never finds
    // them; release builds, size budgets and performance numbers stay on `release`.
    let fast = args.iter().any(|a| a == "--fast");
    let profile = if fast { "release-fast" } else { "release" };
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(&cargo);
    command.args([
        "build",
        "--profile",
        profile,
        "-p",
        "arke-app",
        "--bin",
        "arke",
    ]);
    // Linux plays Quick Look's videos in a program of its own, which links GStreamer and goes
    // next to `arke` (crates/video-host).
    if linux {
        command.args(["-p", "arke-video-host", "--bin", "arke-video-host"]);
    }
    for arch in &arches {
        command.args(["--target", arch.target]);
    }
    let status = command
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("ARKE_VERSION", &version)
        .env("ARKE_CHANNEL", channel)
        .env("ARKE_COMMIT", &commit)
        .env("ARKE_RELEASES_REPO", &repo)
        .current_dir(root())
        .status()
        .with_context(|| format!("running {cargo} build"))?;
    ensure!(status.success(), "build failed");
    let dist = root().join(if fast { "dist-fast" } else { "dist" });
    std::fs::create_dir_all(&dist).with_context(|| format!("creating {}", dist.display()))?;
    let mut packaged = Vec::new();
    for arch in arches {
        if linux {
            let program = target_dir.join(arch.target).join(profile).join("arke");
            packaged.extend(package_linux(&version, arch, &program, &dist)?);
            continue;
        }
        let file_name = exe_name(&version, arch);
        let exe = dist.join(&file_name);
        let built = target_dir.join(arch.target).join(profile).join("arke.exe");
        std::fs::copy(&built, &exe)
            .with_context(|| format!("copying {} to {}", built.display(), exe.display()))?;
        let (hash, len) = write_sha256(&exe)?;
        println!(
            "done: {} ({:.1} MB, SHA-256 {hash})",
            exe.display(),
            len as f64 / 1_048_576.0
        );
        packaged.push(exe.clone());
        // Its symbols, from the same link: only these match this exe's offsets.
        let pdb = dist.join(pdb_name(&version, arch));
        let built_pdb = built.with_extension("pdb");
        std::fs::copy(&built_pdb, &pdb)
            .with_context(|| format!("copying {} to {}", built_pdb.display(), pdb.display()))?;
        match iscc() {
            Some(iscc) => {
                let setup = build_setup(&iscc, &version, arch, &exe, &dist)?;
                let (hash, len) = write_sha256(&setup)?;
                println!(
                    "done: {} ({:.1} MB, SHA-256 {hash})",
                    setup.display(),
                    len as f64 / 1_048_576.0
                );
                packaged.push(setup);
            }
            None if std::env::var_os("ARKE_REQUIRE_SETUP").is_some() => {
                bail!("Inno Setup not found (install it or set ISCC)")
            }
            None => println!("(Inno Setup not found: no installer)"),
        }
    }
    let notes_path = dist.join(format!("arke-{version}.md"));
    std::fs::write(&notes_path, release_notes(channel, &version))
        .with_context(|| format!("writing {}", notes_path.display()))?;
    std::fs::copy(root().join(LICENSES), dist.join(LICENSES))
        .with_context(|| format!("copying {LICENSES} to {}", dist.display()))?;
    if repo.is_empty() {
        println!("(release.toml has no repo set: this build won't check for updates)");
    }
    Ok((version, packaged))
}

/// What `cargo xtask build` left in dist/ for this version: the exes `--arch` asks for, and the
/// Linux files the Linux build jobs made (`ARKE_REQUIRE_LINUX` makes a missing architecture an
/// error). Lets CI build and test without write access and publish in a separate job.
fn prebuilt(args: &[String]) -> Result<(String, Vec<PathBuf>)> {
    let channel = args.first().map_or_default(String::as_str);
    let version = release_version(channel, args)?;
    let dist = root().join("dist");
    let mut packaged = Vec::new();
    for arch in arches(args)? {
        let exe = dist.join(exe_name(&version, arch));
        ensure!(
            exe.is_file(),
            "{} not found: run cargo xtask build {channel} first",
            exe.display()
        );
        packaged.push(exe);
        let setup = dist.join(setup_name(&version, arch));
        if setup.is_file() {
            packaged.push(setup);
        } else {
            ensure!(
                std::env::var_os("ARKE_REQUIRE_SETUP").is_none(),
                "{} not found",
                setup.display()
            );
        }
    }
    // After the exes: older x64 builds take the first `arke-*.exe` asset.
    packaged.extend(prebuilt_linux(&dist, &version)?);
    ensure!(
        dist.join(LICENSES).is_file(),
        "{LICENSES} not found in {}",
        dist.display()
    );
    Ok((version, packaged))
}

/// The Linux files in `dist` for `version`, and install.sh (the repo's when there are none).
fn prebuilt_linux(dist: &Path, version: &str) -> Result<Vec<PathBuf>> {
    let required = std::env::var_os("ARKE_REQUIRE_LINUX").is_some();
    let mut found = Vec::new();
    for arch in LINUX_ARCHES {
        let names = linux_names(version, arch);
        let tarball = dist.join(&names[0]);
        if !tarball.is_file() {
            ensure!(!required, "{} not found", tarball.display());
            continue;
        }
        for name in names {
            let file = dist.join(name);
            if file.is_file() {
                found.push(file);
            } else {
                ensure!(!required, "{} not found", file.display());
            }
        }
    }
    // In every release, Linux files or not: `releases/latest/download/install.sh` must work while
    // the stable releases are for Windows alone (it then installs the newest RC).
    let script = dist.join(INSTALL_SCRIPT);
    if found.is_empty() {
        let own = root().join("packaging").join("linux").join(INSTALL_SCRIPT);
        std::fs::copy(&own, &script)
            .with_context(|| format!("copying {} to {}", own.display(), script.display()))?;
        write_sha256(&script)?;
    }
    ensure!(script.is_file(), "{} not found", script.display());
    found.push(script);
    Ok(found)
}

/// The files of `uploads` a release doesn't have yet, given the assets it has (GitHub's JSON):
/// what is left when an earlier try stopped halfway. One that is there with other bytes is an
/// error, not replaced: someone may have it already. A signature may differ and still be good.
fn missing_uploads(
    uploads: Vec<(PathBuf, String)>,
    assets: &serde_json::Value,
) -> Result<Vec<(PathBuf, String)>> {
    let there = |name: &str| {
        assets
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == name && a["state"] == "uploaded")
    };
    let mut missing = Vec::new();
    for (file, name) in uploads {
        let Some(asset) = there(&name) else {
            missing.push((file, name));
            continue;
        };
        if name.ends_with(".minisig") {
            continue;
        }
        let bytes = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
        let digest = Sha256::digest(&bytes)
            .iter()
            .fold("sha256:".to_owned(), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            });
        ensure!(
            asset["digest"] == digest.as_str(),
            "the release has another {name} already"
        );
    }
    Ok(missing)
}

/// Publishes to GitHub Releases: creates the v<version> release (RC and nightly marked as
/// pre-release) and uploads each exe with its .sha256 and .minisig, then the license texts. The
/// page opens on the download table ([`download_table`]); a stable release also has the exes and
/// installers under names without a version ([`make_latest_copies`]), each with its own .sha256
/// and .minisig, for the README's links.
///
/// The release is a draft until every file is up, so a step that fails leaves nothing half
/// published (0.13.0 was out without its fixed-name files, and the README's links were dead).
/// Run again, it goes on with the files the release doesn't have.
#[expect(clippy::too_many_lines, reason = "one release, step by step")]
fn cmd_publish(args: &[String]) -> Result<()> {
    let repo = releases_repo();
    ensure!(
        !repo.is_empty(),
        "release.toml has no repo set (the GitHub repo for releases, owner/name)"
    );
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .context("GITHUB_TOKEN must be set (with write access to that repo)")?;
    let channel = args.first().cloned().unwrap_or_default();
    ensure!(
        !args.iter().any(|a| a == "--fast"),
        "--fast builds are for trying on a device; publish builds the release profile"
    );
    // Before creating the release: nothing goes out unsigned.
    let key = signing_key()?;
    let (version, packaged) = if args.iter().any(|a| a == "--prebuilt") {
        prebuilt(args)?
    } else {
        cmd_build(args)?
    };
    // The notes written with the build, so a prebuilt dist/ publishes what it was built with.
    let notes_path = root().join("dist").join(format!("arke-{version}.md"));
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_else(|_| {
        let notes = release_notes(&channel, &version);
        let _ = std::fs::write(&notes_path, &notes);
        notes
    });
    // The README's `latest/download` links: the same files under names without the version. Only
    // a stable release is "latest". Arke itself takes the files with the version in their name;
    // these get a checksum and a signature too, so a download through the links can be verified.
    let fixed = if channel == "stable" {
        make_latest_copies(&packaged, &version)?
    } else {
        Vec::new()
    };
    // Every file Arke downloads, with its name on the release and its signature.
    let mut uploads: Vec<(PathBuf, String)> = Vec::new();
    for file in packaged.iter().chain(&fixed) {
        let name = file
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let sha = file.with_file_name(format!("{name}.sha256"));
        let sig = sign(file, &name, &version, &key)?;
        uploads.push((file.clone(), name.clone()));
        uploads.push((sha, format!("{name}.sha256")));
        uploads.push((sig, format!("{name}.minisig")));
    }
    for lang in LANGS {
        let text = if lang == "en" {
            notes.clone()
        } else {
            let changelog = root().join(notes::changelog_file(lang));
            std::fs::read_to_string(&changelog)
                .with_context(|| format!("reading {}", changelog.display()))?
        };
        let name = notes_asset(&version, lang);
        let file = root().join("dist").join(&name);
        // Without the folds of the web page, which Arke up to 0.14 would show as text.
        std::fs::write(&file, notes::unfolded(&text))
            .with_context(|| format!("writing {}", file.display()))?;
        let sig = sign(&file, &name, &version, &key)?;
        uploads.push((file, name.clone()));
        uploads.push((sig, format!("{name}.minisig")));
    }
    uploads.push((root().join("dist").join(LICENSES), LICENSES.to_owned()));
    // Each Windows exe's symbols, for reading crash logs (#1356). Not signed: Arke never downloads
    // them, and a PDB that doesn't belong to the exe simply matches nothing.
    for arch in arches(args)? {
        let exe = root().join("dist").join(exe_name(&version, arch));
        if !packaged.contains(&exe) {
            continue;
        }
        let name = pdb_name(&version, arch);
        let pdb = root().join("dist").join(&name);
        ensure!(pdb.is_file(), "{} not found", pdb.display());
        uploads.push((pdb, name));
    }
    for (file, name) in &uploads {
        ensure!(file.is_file(), "{} not found for {name}", file.display());
    }
    let api = |method: &str, path: &str, body: Option<&serde_json::Value>| {
        let auth = format!("Authorization: Bearer {token}");
        let url = format!("https://api.github.com/repos/{repo}/{path}");
        let body = body.map(ToString::to_string);
        let mut args = vec![
            "-sS",
            "-X",
            method,
            "-H",
            &auth,
            "-H",
            "Accept: application/vnd.github+json",
            &url,
        ];
        if let Some(body) = &body {
            args.extend(["-d", body]);
        }
        let answer = curl(&args).with_context(|| format!("{method} {path} on {repo}"))?;
        serde_json::from_str::<serde_json::Value>(&answer)
            .with_context(|| format!("parsing the GitHub response: {answer}"))
    };
    let tag = format!("v{version}");
    // A draft isn't found by its tag, only in the list.
    let releases = api("GET", "releases?per_page=30", None)?;
    let before = releases
        .as_array()
        .with_context(|| format!("listing the releases failed: {releases}"))?
        .iter()
        .find(|r| r["tag_name"] == tag.as_str());
    let release = match before {
        Some(release) => {
            println!("{tag} is there already: uploading what it lacks");
            release.clone()
        }
        None => api(
            "POST",
            "releases",
            Some(&serde_json::json!({
                "tag_name": tag,
                "name": format!("Arke {version}"),
                "body": release_page(&repo, &version, &packaged, &notes),
                "prerelease": channel != "stable",
                "draft": true,
            })),
        )?,
    };
    let id = release["id"]
        .as_u64()
        .with_context(|| format!("creating the release failed: {release}"))?;
    for (file, name) in missing_uploads(uploads, &release["assets"])? {
        let answer = curl(&[
            "-sS",
            "-X",
            "POST",
            "-H",
            &format!("Authorization: Bearer {token}"),
            "-H",
            "Content-Type: application/octet-stream",
            "--data-binary",
            &format!("@{}", file.display()),
            &format!("https://uploads.github.com/repos/{repo}/releases/{id}/assets?name={name}"),
        ])
        .with_context(|| format!("uploading {}", file.display()))?;
        // GitHub's refusal is an answer too, not an error of curl's.
        let uploaded = serde_json::from_str::<serde_json::Value>(&answer)
            .is_ok_and(|asset| asset["state"] == "uploaded");
        ensure!(uploaded, "uploading {name} failed: {answer}");
        println!("uploaded {name}");
    }
    let published = api(
        "PATCH",
        &format!("releases/{id}"),
        Some(&serde_json::json!({ "draft": false })),
    )?;
    ensure!(
        published["draft"] == false,
        "publishing the release failed: {published}"
    );
    println!(
        "published: {}",
        published["html_url"].as_str().unwrap_or_default()
    );
    Ok(())
}

fn curl(args: &[&str]) -> Result<String> {
    // Windows ships curl.exe; PowerShell's `curl` is an alias for Invoke-WebRequest.
    let program = if cfg!(windows) { "curl.exe" } else { "curl" };
    let out = Command::new(program).args(args).output().context("curl")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim_end()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("change") => cmd_change(rest),
        Some("status") => cmd_status(),
        Some("version") => cmd_version(),
        Some("release-version") => {
            let channel = rest.first().map_or_default(String::as_str);
            release_version(channel, rest).map(|v| println!("{v}"))
        }
        Some("i18n") => i18n::run(&root(), rest),
        Some("licenses") => cmd_licenses(),
        Some("headers") => headers::cmd_headers(),
        Some("build") => cmd_build(rest).map(|_| ()),
        Some("publish") => cmd_publish(rest),
        Some("sign-check") => cmd_sign_check(),
        Some("gpui-patches") => gpui_patches::run(&root(), rest),
        _ => Err(anyhow!(
            "usage: cargo xtask <change|status|version|release-version|i18n|licenses|headers|build|publish|sign-check|gpui-patches> ..."
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn bumps_follow_cargo_for_zero_versions() {
        assert_eq!(apply(Bump::Patch, (0, 1, 0)), (0, 1, 1));
        assert_eq!(apply(Bump::Minor, (0, 1, 3)), (0, 2, 0));
        assert_eq!(apply(Bump::Major, (0, 1, 3)), (0, 2, 0));
        assert_eq!(apply(Bump::Major, (1, 2, 3)), (2, 0, 0));
        assert_eq!(apply(Bump::Minor, (1, 2, 3)), (1, 3, 0));
    }

    #[test]
    fn parses_version_triples() {
        assert_eq!(parse_triple("0.12.3").unwrap(), (0, 12, 3));
        let err = parse_triple("1.x").unwrap_err();
        assert_eq!(err.to_string(), "unrecognized version: 1.x");
    }

    #[test]
    fn names_an_exe_per_architecture() {
        let args = |a: &[&str]| a.iter().map(ToString::to_string).collect::<Vec<_>>();
        let all = arches(&args(&["nightly"])).unwrap();
        let names: Vec<String> = all.iter().map(|a| exe_name("0.3.0-rc.1", *a)).collect();
        assert_eq!(names, ["arke-0.3.0-rc.1.exe", "arke-0.3.0-rc.1-arm64.exe"]);
        let arm = arches(&args(&["stable", "--arch", "arm64"])).unwrap();
        let targets: Vec<&str> = arm.iter().map(|a| a.target).collect();
        assert_eq!(targets, ["aarch64-pc-windows-msvc"]);
        assert!(arches(&args(&["stable", "--arch", "x86"])).is_err());
    }

    /// The README's `latest/download` links name these files; each is the versioned file of
    /// the release under a name that stays the same.
    #[test]
    fn the_latest_release_has_fixed_names_for_its_downloads() {
        assert_eq!(
            latest_names("0.12.0"),
            [
                (
                    "arke-0.12.0-setup.exe".to_owned(),
                    "arke-setup.exe".to_owned()
                ),
                ("arke-0.12.0.exe".to_owned(), "arke.exe".to_owned()),
                (
                    "arke-0.12.0-arm64-setup.exe".to_owned(),
                    "arke-arm64-setup.exe".to_owned()
                ),
                (
                    "arke-0.12.0-arm64.exe".to_owned(),
                    "arke-arm64.exe".to_owned()
                ),
                (
                    "arke-0.12.0-linux-x86_64.tar.gz".to_owned(),
                    "arke-linux-x86_64.tar.gz".to_owned()
                ),
                (
                    "arke-0.12.0-linux-aarch64.tar.gz".to_owned(),
                    "arke-linux-aarch64.tar.gz".to_owned()
                ),
            ]
        );
    }

    /// A Linux build has a tarball and three packages per architecture, all named after it.
    #[test]
    fn names_the_linux_files_per_architecture() {
        let args = |a: &[&str]| a.iter().map(ToString::to_string).collect::<Vec<_>>();
        let arm = linux_arch(&args(&["stable", "--arch", "aarch64"])).unwrap();
        assert_eq!(arm.target, "aarch64-unknown-linux-gnu");
        assert_eq!(
            linux_names("0.13.0-rc.1", arm),
            [
                "arke-0.13.0-rc.1-linux-aarch64.tar.gz",
                "arke-0.13.0-rc.1-linux-aarch64.deb",
                "arke-0.13.0-rc.1-linux-aarch64.rpm",
                "arke-0.13.0-rc.1-linux-aarch64.pkg.tar.zst",
            ]
        );
        assert!(linux_arch(&args(&["stable", "--arch", "x64"])).is_err());
    }

    /// `publish --prebuilt` takes the Linux files the Linux jobs left in dist/, and install.sh.
    #[test]
    fn prebuilt_linux_files_are_published_with_install_sh() {
        let dir = tempfile::tempdir().unwrap();
        // A release for Windows alone still has install.sh, the repo's.
        assert_eq!(
            prebuilt_linux(dir.path(), "0.13.0").unwrap(),
            [dir.path().join(INSTALL_SCRIPT)]
        );
        // With its checksum, which is uploaded beside it (0.13.0 stopped there).
        assert!(dir.path().join("install.sh.sha256").is_file());
        for name in linux_names("0.13.0", LINUX_ARCHES[0])
            .into_iter()
            .chain([INSTALL_SCRIPT.to_owned()])
        {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let found = prebuilt_linux(dir.path(), "0.13.0").unwrap();
        let names: Vec<String> = found
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "arke-0.13.0-linux-x86_64.tar.gz",
                "arke-0.13.0-linux-x86_64.deb",
                "arke-0.13.0-linux-x86_64.rpm",
                "arke-0.13.0-linux-x86_64.pkg.tar.zst",
                "install.sh",
            ]
        );
    }

    /// A release that stopped halfway gets only the files it lacks, and never other bytes under a
    /// name it has.
    #[test]
    fn publishing_again_uploads_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let uploads: Vec<(PathBuf, String)> = ["a.exe", "a.exe.minisig", "b.exe", "c.exe"]
            .into_iter()
            .map(|name| {
                let file = dir.path().join(name);
                std::fs::write(&file, name).unwrap();
                (file, name.to_owned())
            })
            .collect();
        let (hash, _) = write_sha256(&dir.path().join("a.exe")).unwrap();
        let mut assets = serde_json::json!([
            { "name": "a.exe", "state": "uploaded", "digest": format!("sha256:{hash}") },
            { "name": "a.exe.minisig", "state": "uploaded", "digest": "sha256:other" },
            // An upload that was cut off.
            { "name": "b.exe", "state": "starter", "digest": null },
        ]);
        let names = |assets: &serde_json::Value| -> Result<Vec<String>> {
            Ok(missing_uploads(uploads.clone(), assets)?
                .into_iter()
                .map(|(_, name)| name)
                .collect())
        };
        assert_eq!(names(&assets).unwrap(), ["b.exe", "c.exe"]);
        assert_eq!(names(&serde_json::json!([])).unwrap().len(), 4);
        assets[0]["digest"] = "sha256:other".into();
        assert!(names(&assets).unwrap_err().to_string().contains("a.exe"));
    }

    /// The fixed-name copies are the same bytes as the versioned files, and each has a checksum
    /// file that names the fixed file, in the format of the versioned ones.
    #[test]
    fn fixed_name_copies_get_their_own_checksums() {
        let dir = std::env::temp_dir().join(format!("xtask-latest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let packaged: Vec<PathBuf> = latest_names("0.12.0")
            .into_iter()
            .map(|(versioned, _)| {
                let file = dir.join(&versioned);
                std::fs::write(&file, format!("bytes of {versioned}")).unwrap();
                file
            })
            .collect();
        let copies = make_latest_copies(&packaged, "0.12.0");
        let copies = copies.unwrap();
        assert_eq!(copies.len(), 6);
        for ((versioned, fixed), copy) in latest_names("0.12.0").iter().zip(&copies) {
            assert_eq!(copy, &dir.join(fixed));
            assert_eq!(
                std::fs::read(copy).unwrap(),
                std::fs::read(dir.join(versioned)).unwrap()
            );
            let (hash, _) = write_sha256(&dir.join(versioned)).unwrap();
            let sha = std::fs::read_to_string(dir.join(format!("{fixed}.sha256"))).unwrap();
            assert_eq!(sha, format!("{hash}  {fixed}\n"));
        }
        // An installer that wasn't built (no Inno Setup) has no fixed copy either, nor does a
        // Linux tarball a release doesn't have.
        let exes: Vec<PathBuf> = packaged
            .iter()
            .filter(|f| !f.to_string_lossy().contains("setup"))
            .filter(|f| !f.to_string_lossy().contains("linux"))
            .cloned()
            .collect();
        assert_eq!(make_latest_copies(&exes, "0.12.0").unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_release_page_opens_on_a_download_table() {
        let table = download_table("Koimsurai/Arke", "0.12.0", false);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "| | x64 | ARM64 |");
        let base = "https://github.com/Koimsurai/Arke/releases/download/v0.12.0";
        assert_eq!(
            lines[2],
            format!(
                "| **Installer** | [arke-0.12.0-setup.exe]({base}/arke-0.12.0-setup.exe) | \
                 [arke-0.12.0-arm64-setup.exe]({base}/arke-0.12.0-arm64-setup.exe) |"
            )
        );
        assert!(lines[3].starts_with("| **Portable** | [arke-0.12.0.exe]("));
        assert!(lines[3].contains("[arke-0.12.0-arm64.exe]("));
        // A release with Linux files has a row for them.
        let table = download_table("Koimsurai/Arke", "0.12.0", true);
        let linux = table.lines().nth(4).unwrap();
        assert_eq!(
            linux,
            format!(
                "| **Linux** | [tar.gz]({base}/arke-0.12.0-linux-x86_64.tar.gz) · \
                 [.deb]({base}/arke-0.12.0-linux-x86_64.deb) · \
                 [.rpm]({base}/arke-0.12.0-linux-x86_64.rpm) · \
                 [Arch]({base}/arke-0.12.0-linux-x86_64.pkg.tar.zst) | \
                 [tar.gz]({base}/arke-0.12.0-linux-aarch64.tar.gz) · \
                 [.deb]({base}/arke-0.12.0-linux-aarch64.deb) · \
                 [.rpm]({base}/arke-0.12.0-linux-aarch64.rpm) · \
                 [Arch]({base}/arke-0.12.0-linux-aarch64.pkg.tar.zst) |"
            )
        );
    }

    #[test]
    fn new_versions_go_on_top_of_each_changelog() {
        let entry = "## 0.4.0 (2026-11-20)

### 新功能

- 新的

";
        let old = "# 更新紀錄

說明。

## 0.3.0 (2026-11-13)

- 舊的
";
        assert_eq!(
            with_entry(old, entry, "zh-TW"),
            "# 更新紀錄

說明。

## 0.4.0 (2026-11-20)

### 新功能

- 新的

## 0.3.0 (2026-11-13)

- 舊的
"
        );
        // A missing changelog starts with its header.
        assert!(with_entry("", entry, "zh-CN").starts_with("# 更新日志"));
    }

    /// A checkout in a temporary folder: Cargo.toml at 0.11.2, the three changelogs with 0.11.2,
    /// last version's pictures in the app, and `changesets` (file name, text) with `media`
    /// (file name, size in bytes) waiting in `.changeset/media`.
    fn checkout(changesets: &[(&str, &str)], media: &[(&str, usize)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace.package]\nversion = \"0.11.2\"\n",
        )
        .unwrap();
        for lang in LANGS {
            std::fs::write(
                root.join(notes::changelog_file(lang)),
                format!(
                    "{}## 0.11.2 (2026-12-04)\n\n### {}\n\n- Old\n",
                    notes::changelog_header(lang),
                    Bump::Patch.heading(lang)
                ),
            )
            .unwrap();
        }
        let app = root.join(APP_MEDIA);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("old.webp"), b"old").unwrap();
        std::fs::write(app.join("old-dark.webp"), b"old").unwrap();
        let pending = root.join(CHANGESET_MEDIA);
        std::fs::create_dir_all(&pending).unwrap();
        for (name, text) in changesets {
            std::fs::write(root.join(".changeset").join(name), text).unwrap();
        }
        for (name, size) in media {
            std::fs::write(pending.join(name), vec![7u8; *size]).unwrap();
        }
        dir
    }

    const CARDS: &str = "---\ndefault: minor\narea: settings\nissues: [388]\nhighlight: 1\nmedia: cards\n---\n\n# Cards\nWhat's new has cards\n\n<!-- zh-TW -->\n# 卡片\n新功能頁有卡片\n\n<!-- zh-CN -->\n# 卡片\n新功能页有卡片\n";
    const FIX: &str = "---\ndefault: patch\narea: menu\n---\n\nA fix\n\n<!-- zh-TW -->\n修好了\n\n<!-- zh-CN -->\n修好了\n";

    /// The changesets waiting in this checkout can all go into the notes. Without this, one in
    /// another form would only be noticed at the release.
    #[test]
    fn the_pending_changesets_have_the_form_of_the_notes() {
        let problems = note_problems(&root());
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn a_changeset_that_cannot_go_into_the_notes_is_named() {
        let dir = checkout(
            &[
                ("a.md", CARDS),
                ("b.md", FIX),
                ("c.md", "---\ndefault: patch\n---\n\nA fix (#12)\n"),
                ("d.md", "A fix without its front matter\n"),
                ("README.md", "# How to write one\n"),
            ],
            &[],
        );
        let problems = note_problems(dir.path());
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].starts_with("c.md: area: is missing"));
        assert!(problems[1].starts_with("c.md: ") && problems[1].contains("issue number"));
        assert!(problems[2].starts_with("d.md: no "));
        let refused = check_notes(dir.path()).unwrap_err().to_string();
        assert!(refused.contains("d.md: no "), "{refused}");
    }

    #[test]
    fn change_writes_every_field() {
        let args = |a: &[&str]| a.iter().map(ToString::to_string).collect::<Vec<_>>();
        let written = new_changeset(&args(&[
            "minor",
            "Pin a folder",
            "--area",
            "sidebar",
            "--issues",
            "312,1199",
            "--behavior",
            "--zh-TW",
            "釘選資料夾",
            "--zh-CN",
            "固定文件夹",
        ]))
        .unwrap();
        assert_eq!(
            written,
            "---\ndefault: minor\narea: sidebar\nbehavior: true\nissues: [312, 1199]\n---\n\nPin a folder\n\n<!-- zh-TW -->\n釘選資料夾\n\n<!-- zh-CN -->\n固定文件夹\n"
        );
        let refused = |a: &[&str]| new_changeset(&args(a)).unwrap_err().to_string();
        assert!(refused(&["patch", "A fix"]).contains("--area is required"));
        assert!(refused(&["patch", "A fix", "--area", "side"]).contains("sidebar, tabs"));
        assert!(refused(&["patch", "A fix", "--issues", "x"]).contains("312,1199"));
        assert!(refused(&["patch", "A fix (#1)", "--area", "menu"]).contains("issue number"));
        assert!(refused(&["patch", "One. Two", "--area", "menu"]).contains("one sentence"));
    }

    #[test]
    fn ready_highlights_pass_the_checks() {
        let dir = checkout(
            &[("a.md", CARDS), ("b.md", FIX)],
            &[("cards.webp", 1000), ("cards-dark.webp", 100)],
        );
        let changes = changesets_in(dir.path());
        assert_eq!(changes.len(), 2);
        let (problems, warnings) = highlight_report(dir.path(), &changes, Bump::Minor);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// A highlight in steps has a picture for each, and the version moves them all.
    #[test]
    fn a_highlight_in_steps_has_a_picture_for_each() {
        let block = "# Tags\nFiles can have tags\n\n## One\nFirst.\n\n## Two\nSecond.\n";
        let tags = format!(
            "---\ndefault: minor\narea: files\nhighlight: 1\nmedia: tags\n---\n\n{block}\n<!-- zh-TW -->\n{block}\n<!-- zh-CN -->\n{block}"
        );
        let all = [
            ("tags-1.webp", 10),
            ("tags-1-dark.webp", 10),
            ("tags-2.webp", 10),
            ("tags-2-dark.webp", 10),
        ];
        let dir = checkout(&[("a.md", tags.as_str())], &all[..3]);
        let (problems, _) = highlight_report(dir.path(), &changesets_in(dir.path()), Bump::Minor);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("tags-2-dark.webp not found"),
            "{problems:?}"
        );

        let dir = checkout(&[("a.md", tags.as_str())], &all);
        let root = dir.path();
        let changes = changesets_in(root);
        assert!(highlight_report(root, &changes, Bump::Minor).0.is_empty());
        write_version(root, &changes, "0.11.2", "0.12.0", "20261210").unwrap();
        let en = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
        assert!(
            en.contains("- **Tags**: Files can have tags <!-- media: tags --> <!-- step: One | First. --> <!-- step: Two | Second. -->\n"),
            "{en}"
        );
        for (name, _) in all {
            assert!(root.join(APP_MEDIA).join(name).exists(), "{name}");
        }
        assert!(!root.join(CHANGESET_MEDIA).exists());
    }

    #[test]
    fn highlights_need_titles_pictures_and_room() {
        let untitled = "---\ndefault: minor\nhighlight: 2\nmedia: big\n---\n\n# Big\nBig one\n\n<!-- zh-TW -->\n大的\n";
        let many = |place: u8| {
            format!(
                "---\ndefault: minor\nhighlight: {place}\n---\n\n# T\nX\n<!-- zh-TW -->\n# T\nX\n<!-- zh-CN -->\n# T\nX\n"
            )
        };
        let (three, again, four) = (many(3), many(3), many(4));
        let dir = checkout(
            &[
                ("a.md", CARDS),
                ("b.md", untitled),
                ("c.md", three.as_str()),
                ("d.md", again.as_str()),
                ("e.md", four.as_str()),
            ],
            // cards-dark.webp is missing, big.webp is over 500 KB.
            &[
                ("cards.webp", 10),
                ("big.webp", 600 * 1024),
                ("big-dark.webp", 10),
            ],
        );
        let changes = changesets_in(dir.path());
        let (problems, _) = highlight_report(dir.path(), &changes, Bump::Minor);
        let all = problems.join("\n");
        assert!(
            all.contains("5 highlights; a version has at most 4"),
            "{all}"
        );
        assert!(
            all.contains("b.md: no card title") && all.contains("zh-TW, zh-CN"),
            "{all}"
        );
        assert!(all.contains("cards-dark.webp not found"), "{all}");
        assert!(all.contains("big.webp is 600 KB; at most 500 KB"), "{all}");
        assert!(
            all.contains("d.md: another highlight is at place 3 too"),
            "{all}"
        );
        assert_eq!(problems.len(), 5, "{all}");
    }

    #[test]
    fn a_feature_release_without_highlights_is_only_warned_about() {
        let feature = "---\ndefault: minor\nmedia: lost\n---\nA feature\n";
        let dir = checkout(&[("a.md", feature), ("b.md", FIX)], &[]);
        let changes = changesets_in(dir.path());
        let (problems, warnings) = highlight_report(dir.path(), &changes, Bump::Minor);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("a feature release without highlights"));
        assert!(warnings[1].contains("a.md: media: lost without highlight"));
        // A patch release needs none.
        let dir = checkout(&[("b.md", FIX)], &[]);
        let changes = changesets_in(dir.path());
        assert_eq!(
            highlight_report(dir.path(), &changes, Bump::Patch),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn a_version_writes_its_highlights_and_moves_their_pictures() {
        let dir = checkout(
            &[("a.md", CARDS), ("b.md", FIX)],
            &[("cards.webp", 1000), ("cards-dark.webp", 100)],
        );
        let root = dir.path();
        let changes = changesets_in(root);
        write_version(root, &changes, "0.11.2", "0.12.0", "20261210").unwrap();
        let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
        assert!(read("Cargo.toml").contains("version = \"0.12.0\""));
        let en = read("CHANGELOG.md");
        assert!(
            en.contains("## 0.12.0 (2026-12-10)\n\n### Highlights\n\n- **Cards**: What's new has cards <!-- media: cards -->\n\n### "),
            "{en}"
        );
        assert!(
            en.contains("<b>Context menu</b> 1 fixed</summary>\n\n- `Fixed` A fix\n\n</details>\n\n<details><summary><b>Settings, updates and more</b> 1 new</summary>\n\n- `New` What's new has cards <!-- issues: 388 -->\n\n</details>\n\n## 0.11.2"),
            "{en}"
        );
        assert!(
            read("CHANGELOG.zh-TW.md")
                .contains("### 重點\n\n- **卡片**：新功能頁有卡片 <!-- media: cards -->\n")
        );
        // The app's pictures are this version's alone; the changesets and their folder are gone.
        let app = root.join(APP_MEDIA);
        let mut names: Vec<String> = std::fs::read_dir(&app)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["cards-dark.webp", "cards.webp"]);
        assert_eq!(std::fs::read(app.join("cards.webp")).unwrap().len(), 1000);
        assert!(!root.join(CHANGESET_MEDIA).exists());
        assert!(changesets_in(root).is_empty());
    }

    #[test]
    fn a_version_without_highlights_keeps_the_last_pictures() {
        let dir = checkout(&[("b.md", FIX)], &[]);
        let root = dir.path();
        let changes = changesets_in(root);
        write_version(root, &changes, "0.11.2", "0.11.3", "20261210").unwrap();
        let en = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
        assert!(!en.contains("Highlights"), "{en}");
        // An update past the last feature release to this one still shows its cards.
        let app = root.join(APP_MEDIA);
        let mut names: Vec<String> = std::fs::read_dir(&app)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["old-dark.webp", "old.webp"]);
        assert!(changesets_in(root).is_empty());
    }

    /// A feature release, then a fix release: the fix release keeps the feature release's
    /// pictures; the next feature release replaces them.
    #[test]
    fn pictures_stay_until_the_next_version_with_highlights() {
        let dir = checkout(
            &[("a.md", CARDS)],
            &[("cards.webp", 1000), ("cards-dark.webp", 100)],
        );
        let root = dir.path();
        write_version(root, &changesets_in(root), "0.11.2", "0.12.0", "20261210").unwrap();
        std::fs::write(root.join(".changeset").join("b.md"), FIX).unwrap();
        write_version(root, &changesets_in(root), "0.12.0", "0.12.1", "20261212").unwrap();
        let app = root.join(APP_MEDIA);
        let mut names: Vec<String> = std::fs::read_dir(&app)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["cards-dark.webp", "cards.webp"], "0.12.0's");
        let en = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
        assert!(
            en.contains("## 0.12.1 (2026-12-12)\n\n### Context menu\n\n- `Fixed` A fix\n\n## 0.12.0 (2026-12-10)\n\n### Highlights"),
            "{en}"
        );
    }

    #[test]
    fn media_names_are_plain() {
        assert!(valid_media_name("top-layout2"));
        assert!(!valid_media_name(""));
        assert!(!valid_media_name("Top"));
        assert!(!valid_media_name("a-->b"));
        assert!(!valid_media_name("../x"));
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_402), (2025, 11, 10));
    }

    #[test]
    fn finds_the_update_key_built_into_arke() {
        assert_eq!(arke_keys().unwrap().len(), 1);
    }

    /// A key Arke doesn't know stops the release before anything is uploaded.
    #[test]
    fn signing_with_another_key_stops_the_release() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let file = std::env::temp_dir().join(format!("xtask-sign-{}.txt", std::process::id()));
        std::fs::write(&file, "notes").unwrap();
        let signed = sign(&file, "arke-0.0.1-notes.md", "0.0.1", &pair.sk);
        let _ = std::fs::remove_file(&file);
        let err = signed.unwrap_err().to_string();
        assert!(err.contains("doesn't match"), "{err}");
        assert!(!root().join("dist/arke-0.0.1-notes.md.minisig").exists());
    }

    /// An unencrypted key saved as text and read back (the repository secret) signs what its
    /// public key accepts, whole file or key line alone. Through `into_secret_key` it was
    /// refused as "Wrong password for that key".
    #[test]
    fn an_unencrypted_key_reads_back_from_its_text() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let text = pair.sk.to_box(None).unwrap().to_string();
        let line = text.lines().nth(1).unwrap().to_owned();
        for text in [text, line] {
            let key = secret_key_from(&text).unwrap();
            let signature =
                minisign::sign(None, &key, std::io::Cursor::new(b"x"), None, None).unwrap();
            minisign::verify(
                &pair.pk,
                &signature,
                std::io::Cursor::new(b"x"),
                true,
                false,
                false,
            )
            .unwrap();
        }
    }

    /// The check before a release tells a key Arke doesn't know from one it does.
    #[test]
    fn key_check_needs_the_key_arke_has() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let err = check_key(&pair.sk).unwrap_err().to_string();
        assert!(err.contains("doesn't match"), "{err}");
    }

    #[test]
    fn notes_have_an_asset_per_language() {
        assert_eq!(notes_asset("0.9.0", "en"), "arke-0.9.0-notes.md");
        assert_eq!(
            notes_asset("0.9.0", "zh-TW"),
            "arke-0.9.0-changelog.zh-TW.md"
        );
        assert_eq!(
            trusted_comment("arke-0.9.0.exe", "0.9.0"),
            "file:arke-0.9.0.exe version:0.9.0"
        );
    }
}
