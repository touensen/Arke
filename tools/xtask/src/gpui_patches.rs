// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's GPUI changes as patch files: `cargo xtask gpui-patches <export|apply|check>`.
//!
//! `third_party/gpui-pre`, `third_party/gpui-pre-windows`, `third_party/gpui-pre-linux` and
//! `third_party/gpui-pre-wgpu` are crates.io packages with Arke's changes on top
//! (`[patch.crates-io]` in the workspace `Cargo.toml`). Kept only as edited copies, an upgrade
//! meant redoing every change by hand, and nothing showed an edit that no one wrote down. So the changes also live as patches against the pristine package:
//!
//! ```text
//! cargo xtask gpui-patches export [--per-file]   write third_party/patches/<crate>/ from the
//!                                                difference between the pristine package and
//!                                                third_party/<crate>
//! cargo xtask gpui-patches apply <version> [--force]
//!                                                replace third_party/<crate> with the pristine
//!                                                <version> plus the patches
//! cargo xtask gpui-patches check                 fail unless third_party/<crate> is exactly the
//!                                                pristine package plus the patches
//!
//! options: --crate <name>                        only this crate (default: all; see `CRATES`)
//!          --root <dir>                          the folder holding third_party/ (default: the
//!                                                workspace), to work on another copy
//! ```
//!
//! `third_party/patches/<crate>/` holds:
//! - `NNNN-name.patch`, applied in name order with `git apply`. Text before the first
//!   `diff --git` line is the patch's description; git ignores it and export keeps it.
//! - `removed.txt`: paths of the package the copy leaves out (folders end with `/`). They go
//!   before the patches, so the patches never carry the bytes of deleted files.
//! - `version.txt`: the package version the patches were exported against.
//!
//! The pristine package is downloaded once with `curl` from static.crates.io, its SHA-256 checked
//! against the crates.io index, unpacked with `tar` and cached in `target/gpui-upstream/`. Both
//! sides are compared with line endings normalized to LF, leaving out what `cargo package` adds
//! (`Cargo.toml.orig`, `Cargo.lock`, `.cargo_vcs_info.json`). The diffs come from a scratch git
//! repository in the same cache, run with no user or system git config, so a setting such as
//! `diff.algorithm` can't change the patch files.
//!
//! - `export` with no patches yet (or `--per-file`) writes one patch per changed file. With
//!   patches, it keeps them and their order: each is applied in turn to the pristine package of
//!   the copy's version and rewritten as what it changed there (a 3-way merge after an upgrade,
//!   using the blobs of `version.txt`'s package). A patch that no longer applies is dropped, one
//!   with nothing left to change is reported as upstream and dropped, and whatever the copy
//!   differs in beyond the patches goes into a new last patch, `NNNN-unsorted.patch`, to be
//!   moved into the patch it belongs to by hand.
//! - `apply` builds the new copy in the cache, reports each patch as applied, merged (3-way),
//!   already upstream or conflicting, and only then swaps it in, moving the old copy to
//!   `target/gpui-upstream/backup/`. With a conflict it stops and leaves the merge result
//!   there, unless `--force` swaps it in with the conflict markers for fixing in place.
//! - `check` exits non-zero on any difference, naming the files.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context as _, Result, bail, ensure};
use sha2::{Digest, Sha256};

/// The patched crates, in `third_party/<name>`.
const CRATES: [&str; 4] = [
    "gpui-pre",
    "gpui-pre-windows",
    "gpui-pre-linux",
    "gpui-pre-wgpu",
];

/// Files `cargo package` writes into every package; they are not part of the source.
const CARGO_ADDED: [&str; 3] = [".cargo_vcs_info.json", "Cargo.toml.orig", "Cargo.lock"];

const REMOVED: &str = "removed.txt";
const VERSION: &str = "version.txt";

const USAGE: &str = "usage: cargo xtask gpui-patches <export [--per-file] | apply <version> [--force] | check> [--crate <name>] [--root <dir>]";

/// A package's files by path (`/`-separated, relative to the package), text with LF endings.
type Tree = BTreeMap<String, Vec<u8>>;

/// What the subcommands share.
struct Ctx {
    /// The folder holding `third_party/`.
    root: PathBuf,
    /// `target/gpui-upstream` of the workspace: downloads, scratch repositories, backups.
    cache: PathBuf,
}

impl Ctx {
    fn copy_dir(&self, krate: &str) -> PathBuf {
        self.root.join("third_party").join(krate)
    }

    fn patch_dir(&self, krate: &str) -> PathBuf {
        self.root.join("third_party").join("patches").join(krate)
    }
}

pub(crate) fn run(workspace: &Path, args: &[String]) -> Result<()> {
    let mut known = vec!["--crate", "--root"];
    match args.first().map(String::as_str) {
        Some("export") => known.push("--per-file"),
        Some("apply") => known.push("--force"),
        _ => {}
    }
    for arg in args.iter().filter(|a| a.starts_with("--")) {
        ensure!(
            known.contains(&arg.as_str()),
            "unknown option {arg}; {USAGE}"
        );
    }
    for name in ["--crate", "--root"] {
        ensure!(
            !args.iter().any(|a| a == name) || crate::value_of(args, name).is_some(),
            "{name} needs a value"
        );
    }
    let flag = |name: &str| args.iter().any(|a| a == name);
    let crates: Vec<&str> = match crate::value_of(args, "--crate") {
        Some(name) => vec![
            CRATES
                .into_iter()
                .find(|c| *c == name)
                .with_context(|| format!("unknown crate {name} ({})", CRATES.join(", ")))?,
        ],
        None => CRATES.to_vec(),
    };
    let ctx = Ctx {
        root: crate::value_of(args, "--root")
            .map_or_else(|| workspace.to_path_buf(), PathBuf::from),
        cache: workspace.join("target").join("gpui-upstream"),
    };
    ensure!(
        ctx.root.join("third_party").is_dir(),
        "no third_party folder in {}",
        ctx.root.display()
    );

    let mut failed = Vec::new();
    match args.first().map(String::as_str) {
        Some("export") => {
            for krate in crates {
                export(&ctx, krate, flag("--per-file"))?;
            }
        }
        Some("apply") => {
            let version = args
                .get(1)
                .filter(|v| !v.starts_with("--"))
                .context(USAGE)?;
            ensure!(
                !version.is_empty()
                    && version
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c)),
                "not a version: {version}"
            );
            for krate in crates {
                if !apply(&ctx, krate, version, flag("--force"))? {
                    failed.push(krate);
                }
            }
        }
        Some("check") => {
            for krate in crates {
                if !check(&ctx, krate)? {
                    failed.push(krate);
                }
            }
        }
        _ => bail!(USAGE),
    }
    ensure!(failed.is_empty(), "failed for {}", failed.join(", "));
    Ok(())
}

// ─── export

/// A patch to write: file name and content.
type Patch = (String, Vec<u8>);

fn export(ctx: &Ctx, krate: &str, per_file: bool) -> Result<()> {
    let copy_dir = ctx.copy_dir(krate);
    let patch_dir = ctx.patch_dir(krate);
    let version = package_version(&copy_dir)?;
    let copy = load_tree(&copy_dir)?;
    let mut base = load_tree(&pristine(&ctx.cache, krate, &version)?)?;
    let removed = removed_paths(&base, &copy);
    drop_removed(&mut base, &removed);

    let existing = list_patches(&patch_dir)?;
    let repo = Repo::new(&ctx.cache.join("work").join(format!("{krate}-export")))?;
    let mut notes = Vec::new();
    let patches = if existing.is_empty() || per_file {
        if !existing.is_empty() {
            notes.push(format!(
                "replaced the {} patches by one per file",
                existing.len()
            ));
        }
        per_file_patches(&repo, &base, &copy)?
    } else {
        // The blobs the patches were made from, so a patch whose context moved in a newer
        // version can still be merged (`git apply --3way` finds them by the `index` lines).
        if let Some(old) = read_version(&patch_dir)?.filter(|old| *old != version) {
            repo.snapshot(&load_tree(&pristine(&ctx.cache, krate, &old)?)?)?;
        }
        rebased_patches(&repo, &base, &copy, &existing, &version, &mut notes)?
    };

    // Everything is computed: only now touch the patch folder.
    std::fs::create_dir_all(&patch_dir)
        .with_context(|| format!("creating {}", patch_dir.display()))?;
    let keep: BTreeSet<&str> = patches.iter().map(|(n, _)| n.as_str()).collect();
    for path in &existing {
        if !keep.contains(file_name(path).as_str()) {
            std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    let mut written = 0;
    for (name, text) in &patches {
        written += usize::from(write_if_changed(&patch_dir.join(name), text)?);
    }
    let mut list = String::from(
        "# Paths of the package that Arke's copy leaves out (folders end with /).\n\
         # Written by cargo xtask gpui-patches export.\n",
    );
    for path in &removed {
        let _ = writeln!(list, "{path}");
    }
    write_if_changed(&patch_dir.join(REMOVED), list.as_bytes())?;
    write_if_changed(&patch_dir.join(VERSION), format!("{version}\n").as_bytes())?;

    println!(
        "{krate} {version}: {} patches ({written} written), {} removed paths, in {}",
        patches.len(),
        removed.len(),
        patch_dir.display()
    );
    for note in notes {
        println!("  {note}");
    }
    Ok(())
}

/// One patch per changed file, for a first export.
fn per_file_patches(repo: &Repo, base: &Tree, copy: &Tree) -> Result<Vec<Patch>> {
    let from = repo.snapshot(base)?;
    let to = repo.snapshot(copy)?;
    let mut patches = Vec::new();
    for (i, path) in repo.changed(&from, &to)?.iter().enumerate() {
        let mut text = format!(
            "Arke's changes to {path}. (First export: one patch per file. Regroup them by \
             change, see third_party/README.md.)\n\n"
        )
        .into_bytes();
        text.extend(repo.diff(&from, &to, Some(path))?);
        patches.push((format!("{:04}-{}.patch", i + 1, slug(path)), text));
    }
    Ok(patches)
}

/// The existing patches, in order, each rewritten as what it changes in `base` after the ones
/// before it, plus a last patch with whatever else the copy changes.
fn rebased_patches(
    repo: &Repo,
    base: &Tree,
    copy: &Tree,
    existing: &[PathBuf],
    version: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<Patch>> {
    let mut patches = Vec::new();
    let mut tree = repo.snapshot(base)?;
    for path in existing {
        let name = file_name(path);
        match repo.apply(path, true)? {
            Outcome::Applied | Outcome::Merged => {
                let next = repo.write_tree()?;
                let diff = repo.diff(&tree, &next, None)?;
                tree = next;
                if diff.is_empty() {
                    notes.push(format!("{name}: changes nothing, dropped"));
                    continue;
                }
                let old = std::fs::read(path).with_context(|| format!("reading {name}"))?;
                let mut text = description(&old).to_vec();
                text.extend(diff);
                patches.push((name, text));
            }
            Outcome::Upstream => notes.push(format!("{name}: already upstream, dropped")),
            Outcome::Conflict(_) => {
                notes.push(format!(
                    "{name}: doesn't apply to {version}, dropped; its changes are in the \
                     unsorted patch now"
                ));
                repo.reset(&tree)?;
            }
        }
    }
    let to = repo.snapshot(copy)?;
    let rest = repo.diff(&tree, &to, None)?;
    if !rest.is_empty() {
        let last = existing
            .iter()
            .filter_map(|p| file_name(p).get(..4)?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        let name = format!("{:04}-unsorted.patch", last + 1);
        notes.push(format!(
            "{name}: changes no patch had; move them into the patch they belong to"
        ));
        let mut text = b"Changes not in any patch yet: move each into the patch it belongs to \
            (third_party/README.md).\n\n"
            .to_vec();
        text.extend(rest);
        patches.push((name, text));
    }
    Ok(patches)
}

/// The patch's description: everything before its first `diff --git` line.
fn description(patch: &[u8]) -> &[u8] {
    let mut at = 0;
    for line in patch.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") {
            break;
        }
        at += line.len();
    }
    &patch[..at]
}

/// `src/platform/test/window.rs` → `src-platform-test-window-rs`.
fn slug(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The paths of `base` that `copy` lacks, each folder the copy has nothing of as one `dir/`
/// line, so a dropped `examples/` folder is one entry and not a hundred.
fn removed_paths(base: &Tree, copy: &Tree) -> Vec<String> {
    let copy_dirs: BTreeSet<&str> = copy
        .keys()
        .flat_map(|path| path.match_indices('/').map(move |(i, _)| &path[..=i]))
        .collect();
    let mut out = BTreeSet::new();
    for path in base.keys().filter(|p| !copy.contains_key(*p)) {
        let dir = path
            .match_indices('/')
            .map(|(i, _)| &path[..=i])
            .find(|dir| !copy_dirs.contains(dir));
        out.insert(dir.unwrap_or(path).to_owned());
    }
    out.into_iter().collect()
}

// ─── apply

/// Returns false when a patch conflicted and the copy was left alone.
fn apply(ctx: &Ctx, krate: &str, version: &str, force: bool) -> Result<bool> {
    let copy_dir = ctx.copy_dir(krate);
    let patch_dir = ctx.patch_dir(krate);
    // Without a recorded series this would replace the copy with the bare package and lose
    // every change.
    let old = read_version(&patch_dir)?.with_context(|| {
        format!(
            "no {} in {}: run cargo xtask gpui-patches export first",
            VERSION,
            patch_dir.display()
        )
    })?;
    let patches = list_patches(&patch_dir)?;
    let removed = read_removed(&patch_dir)?;
    let repo = Repo::new(&ctx.cache.join("work").join(format!("{krate}-apply")))?;
    if old != version {
        // See `export`: the blobs the patches name, for `--3way`.
        repo.snapshot(&load_tree(&pristine(&ctx.cache, krate, &old)?)?)?;
    }
    let mut tree = load_tree(&pristine(&ctx.cache, krate, version)?)?;
    println!("{krate} {old} -> {version}:");
    for gone in drop_removed(&mut tree, &removed) {
        println!("  {REMOVED}: {gone} is not in {version}");
    }
    repo.snapshot(&tree)?;

    let mut conflicts = 0;
    for path in &patches {
        let name = file_name(path);
        match repo.apply(path, true)? {
            Outcome::Applied => println!("  applied     {name}"),
            Outcome::Merged => println!("  merged      {name} (3-way)"),
            Outcome::Upstream => println!("  upstream    {name} (already in {version})"),
            Outcome::Conflict(why) => {
                conflicts += 1;
                println!("  CONFLICT    {name}: {why}");
            }
        }
    }
    if conflicts > 0 && !force {
        println!(
            "  {conflicts} conflicting; {} is unchanged. The merge result, with conflict \
             markers, is in {} (--force puts it in place)",
            copy_dir.display(),
            repo.work.display()
        );
        return Ok(false);
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backup = ctx.cache.join("backup").join(format!("{krate}-{stamp}"));
    let had_copy = copy_dir.exists();
    if had_copy {
        move_dir(&copy_dir, &backup)?;
    }
    if let Err(e) = move_dir(&repo.work, &copy_dir) {
        // Put the old copy back rather than leave no copy at all.
        if had_copy && !copy_dir.exists() {
            move_dir(&backup, &copy_dir)?;
        }
        return Err(e);
    }
    if had_copy {
        println!(
            "  replaced {} (the old copy is in {})",
            copy_dir.display(),
            backup.display()
        );
    } else {
        println!("  wrote {}", copy_dir.display());
    }
    if conflicts > 0 {
        println!(
            "  fix the conflict markers there, then run cargo xtask gpui-patches export --crate \
             {krate}"
        );
    } else if old != version {
        println!("  run cargo xtask gpui-patches export --crate {krate} to rebase the patches");
    }
    Ok(true)
}

/// Renames `from` to `to`, or copies and deletes when a rename can't (another volume).
fn move_dir(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_dir(from, to)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    std::fs::remove_dir_all(from).with_context(|| {
        format!(
            "removing {} (a full copy is in {})",
            from.display(),
            to.display()
        )
    })
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

// ─── check

/// Returns false on any difference between the copy and the package plus the patches.
fn check(ctx: &Ctx, krate: &str) -> Result<bool> {
    let copy_dir = ctx.copy_dir(krate);
    let patch_dir = ctx.patch_dir(krate);
    let version = package_version(&copy_dir)?;
    let Some(recorded) = read_version(&patch_dir)? else {
        println!(
            "{krate} {version}: no patches in {}; run cargo xtask gpui-patches export",
            patch_dir.display()
        );
        return Ok(false);
    };
    if recorded != version {
        println!(
            "{krate} {version}: the patches are for {recorded}; run cargo xtask gpui-patches \
             export"
        );
        return Ok(false);
    }
    let patches = list_patches(&patch_dir)?;
    let removed = read_removed(&patch_dir)?;
    let mut problems = Vec::new();
    let mut tree = load_tree(&pristine(&ctx.cache, krate, &version)?)?;
    for gone in drop_removed(&mut tree, &removed) {
        problems.push(format!("{REMOVED}: {gone} is not in the package"));
    }
    let repo = Repo::new(&ctx.cache.join("work").join(format!("{krate}-check")))?;
    repo.snapshot(&tree)?;
    for path in &patches {
        // No 3-way merge here: the patches must apply as written.
        match repo.apply(path, false)? {
            Outcome::Applied => {}
            Outcome::Upstream => {
                problems.push(format!("{}: already in the package", file_name(path)));
            }
            Outcome::Merged | Outcome::Conflict(_) => {
                problems.push(format!("{}: doesn't apply", file_name(path)));
            }
        }
    }
    if problems.is_empty() {
        let expected = repo.write_tree()?;
        let actual = repo.snapshot(&load_tree(&copy_dir)?)?;
        for path in repo.changed(&expected, &actual)? {
            problems.push(format!("{path}: differs from the package plus the patches"));
        }
    }
    if problems.is_empty() {
        println!(
            "{krate} {version}: ok ({} patches, {} removed paths)",
            patches.len(),
            removed.len()
        );
        return Ok(true);
    }
    println!("{krate} {version}: does not match the patches");
    for problem in problems {
        println!("  {problem}");
    }
    println!(
        "  record a change with cargo xtask gpui-patches export --crate {krate} (third_party/README.md)"
    );
    Ok(false)
}

// ─── patch folder

/// The `*.patch` files of `dir`, in name order (empty when there is no folder).
fn list_patches(dir: &Path) -> Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "patch") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

fn read_removed(dir: &Path) -> Result<Vec<String>> {
    let path = dir.join(REMOVED);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

fn read_version(dir: &Path) -> Result<Option<String>> {
    let path = dir.join(VERSION);
    if !path.exists() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(text.trim().to_owned()))
}

/// Takes `removed` out of `tree`; returns the entries that matched nothing.
fn drop_removed(tree: &mut Tree, removed: &[String]) -> Vec<String> {
    let mut unmatched = Vec::new();
    for entry in removed {
        let before = tree.len();
        if entry.ends_with('/') {
            tree.retain(|path, _| !path.starts_with(entry.as_str()));
        } else {
            tree.remove(entry);
        }
        if tree.len() == before {
            unmatched.push(entry.clone());
        }
    }
    unmatched
}

/// Writes `bytes` unless the file already holds them; returns whether it wrote.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned())
}

// ─── packages

/// `[package] version` of the crate in `dir`.
fn package_version(dir: &Path) -> Result<String> {
    let path = dir.join("Cargo.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    text.lines()
        .map(str::trim)
        .skip_while(|l| *l != "[package]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| {
            let (key, value) = l.split_once('=')?;
            (key.trim() == "version").then(|| value.trim().trim_matches('"').to_owned())
        })
        .with_context(|| format!("no [package] version in {}", path.display()))
}

/// The pristine package, unpacked in the cache (downloaded and verified on first use).
fn pristine(cache: &Path, krate: &str, version: &str) -> Result<PathBuf> {
    let name = format!("{krate}-{version}");
    let dir = cache.join(&name);
    if dir.join("Cargo.toml").is_file() {
        return Ok(dir);
    }
    std::fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;

    // The sparse index lists one JSON line per version, with the package's SHA-256.
    let index = crate::curl(&[
        "-sSfL",
        &format!(
            "https://index.crates.io/{}/{}/{krate}",
            &krate[..2],
            &krate[2..4]
        ),
    ])
    .with_context(|| format!("reading the crates.io index entry of {krate}"))?;
    let cksum = index
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["vers"] == version)
        .and_then(|v| v["cksum"].as_str().map(str::to_owned))
        .with_context(|| format!("{krate} {version} is not on crates.io"))?;

    let file = format!("{name}.crate");
    let path = cache.join(&file);
    println!("downloading {file}");
    crate::curl(&[
        "-sSfL",
        "-o",
        &path.to_string_lossy(),
        &format!("https://static.crates.io/crates/{krate}/{file}"),
    ])
    .with_context(|| format!("downloading {file}"))?;
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let got = Sha256::digest(&bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
    if got != cksum {
        // A damaged download must not be taken for the package next time.
        let _ = std::fs::remove_file(&path);
        bail!("{file}: SHA-256 {got}, but the crates.io index says {cksum}");
    }

    // Unpacked beside the final folder first, so an interrupted tar never leaves a half
    // package that the check at the top would take as complete. Relative paths, because GNU tar
    // (Git Bash's) reads `C:` in a path as a remote host.
    let scratch = format!("{name}.unpack");
    let scratch_dir = cache.join(&scratch);
    if scratch_dir.exists() {
        std::fs::remove_dir_all(&scratch_dir)
            .with_context(|| format!("removing {}", scratch_dir.display()))?;
    }
    std::fs::create_dir_all(&scratch_dir)?;
    let status = Command::new("tar")
        .args(["-xzf", &file, "-C", &scratch])
        .current_dir(cache)
        .status()
        .context("running tar")?;
    ensure!(status.success(), "tar could not unpack {file}");
    std::fs::rename(scratch_dir.join(&name), &dir)
        .with_context(|| format!("{file} has no {name} folder"))?;
    std::fs::remove_dir_all(&scratch_dir)
        .with_context(|| format!("removing {}", scratch_dir.display()))?;
    Ok(dir)
}

/// Every file under `dir` but what `cargo package` adds, text with LF line endings.
fn load_tree(dir: &Path) -> Result<Tree> {
    let mut tree = Tree::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = stack.pop() {
        let entries =
            std::fs::read_dir(&folder).with_context(|| format!("reading {}", folder.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .with_context(|| format!("non-UTF-8 name in {}", folder.display()))?;
            let rel = format!("{prefix}{name}");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push((entry.path(), format!("{rel}/")));
            } else if kind.is_file() {
                if !CARGO_ADDED.contains(&rel.as_str()) {
                    let bytes = std::fs::read(entry.path())
                        .with_context(|| format!("reading {}", entry.path().display()))?;
                    tree.insert(rel, to_lf(bytes));
                }
            } else {
                bail!(
                    "{} is a link; the patches only hold files",
                    entry.path().display()
                );
            }
        }
    }
    Ok(tree)
}

/// CRLF to LF in text, so a checkout with `core.autocrlf` compares equal to the package. Text
/// is what git takes for text (no NUL in the first 8000 bytes) that is also UTF-8, so an image
/// is never rewritten.
fn to_lf(bytes: Vec<u8>) -> Vec<u8> {
    let has_crlf = bytes.windows(2).any(|w| w == b"\r\n");
    if !has_crlf || bytes.iter().take(8000).any(|&b| b == 0) || std::str::from_utf8(&bytes).is_err()
    {
        return bytes;
    }
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if !(b == b'\r' && bytes.get(i + 1) == Some(&b'\n')) {
            out.push(b);
        }
    }
    out
}

// ─── scratch git repository

/// How a patch went.
enum Outcome {
    Applied,
    /// Applied by a 3-way merge (its context had moved).
    Merged,
    /// Its reverse applies: the package already has the change.
    Upstream,
    /// Didn't apply; why (the files left with conflict markers, or git's message).
    Conflict(String),
}

/// A scratch repository whose work tree holds one state of a package at a time. Snapshots are
/// trees (`write-tree`), never commits, so no identity, signing or hooks come into it.
struct Repo {
    git_dir: PathBuf,
    work: PathBuf,
}

impl Repo {
    /// A new, empty repository in `dir` (anything there before is removed).
    fn new(dir: &Path) -> Result<Self> {
        if dir.exists() {
            std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))?;
        }
        let repo = Self {
            git_dir: dir.join("git"),
            work: dir.join("work"),
        };
        std::fs::create_dir_all(&repo.work)
            .with_context(|| format!("creating {}", repo.work.display()))?;
        repo.run(&["init", "-q"])?;
        // No end-of-line or other conversion: the files are written as loaded.
        let info = repo.git_dir.join("info");
        std::fs::create_dir_all(&info)?;
        std::fs::write(info.join("attributes"), "* -text\n")?;
        Ok(repo)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut git_dir = OsString::from("--git-dir=");
        git_dir.push(&self.git_dir);
        let mut work = OsString::from("--work-tree=");
        work.push(&self.work);
        let mut cmd = Command::new("git");
        // No system or user config: diff.algorithm, diff.noprefix, apply.whitespace and the
        // like would change the patches or how they apply. Paths given to git are relative to
        // the current directory, so it runs in the work tree.
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                self.git_dir.with_file_name("no-config"),
            )
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .args(["-c", "core.autocrlf=false", "-c", "core.filemode=false"])
            .args(["-c", "core.longpaths=true", "-c", "core.quotepath=false"])
            .arg(git_dir)
            .arg(work)
            .args(args)
            .current_dir(&self.work);
        cmd
    }

    fn output(&self, args: &[&str]) -> Result<Output> {
        self.command(args)
            .output()
            .with_context(|| format!("running git {}", args.join(" ")))
    }

    /// Runs git, failing on a non-zero exit; returns its output.
    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.output(args)?;
        ensure!(
            out.status.success(),
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim_end()
        );
        Ok(out.stdout)
    }

    fn succeeds(&self, args: &[&str]) -> Result<bool> {
        Ok(self.output(args)?.status.success())
    }

    /// Replaces the work tree and index with `tree`; returns its tree id.
    fn snapshot(&self, tree: &Tree) -> Result<String> {
        for entry in std::fs::read_dir(&self.work)? {
            let path = entry?.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        }
        for (rel, bytes) in tree {
            let path = self.work.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
        }
        // `-f`: a package's own .gitignore must not hide its files.
        self.run(&["add", "-A", "-f"])?;
        self.write_tree()
    }

    fn write_tree(&self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(&["write-tree"])?)
            .trim()
            .to_owned())
    }

    /// Back to `tree` after a failed apply.
    fn reset(&self, tree: &str) -> Result<()> {
        self.run(&["read-tree", "--reset", "-u", tree])?;
        self.run(&["clean", "-fdxq"])?;
        Ok(())
    }

    /// Paths that differ between two trees.
    fn changed(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let out = self.run(&["diff", "--name-only", "-z", "--no-renames", from, to])?;
        Ok(out
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }

    /// The patch from one tree to another (all files, or one).
    fn diff(&self, from: &str, to: &str, path: Option<&str>) -> Result<Vec<u8>> {
        // Full blob ids, so `git apply --3way` can find the preimage after an upgrade. The
        // format is spelled out although no config is read, so the patch files don't change
        // with git's defaults either.
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--binary",
            "--histogram",
            "-U3",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            from,
            to,
        ];
        if let Some(path) = path {
            args.extend(["--", path]);
        }
        self.run(&args)
    }

    fn unmerged(&self) -> Result<BTreeSet<String>> {
        let out = self.run(&["diff", "--name-only", "-z", "--diff-filter=U"])?;
        Ok(out
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }

    /// Applies `patch` to the work tree and index: as written, else (with `three_way`) by a
    /// 3-way merge. A patch whose reverse applies is left out as already upstream.
    fn apply(&self, patch: &Path, three_way: bool) -> Result<Outcome> {
        let patch = patch.to_string_lossy();
        let ws = "--whitespace=nowarn";
        if self.succeeds(&["apply", "--check", ws, &patch])? {
            // `--index` fails on a file a conflict left unmerged; the work tree alone is
            // enough then, as only `apply` goes on after a conflict.
            if !self.succeeds(&["apply", "--index", ws, &patch])? {
                self.run(&["apply", ws, &patch])?;
            }
            return Ok(Outcome::Applied);
        }
        if self.succeeds(&["apply", "--check", "--reverse", ws, &patch])? {
            return Ok(Outcome::Upstream);
        }
        if !three_way {
            return Ok(Outcome::Conflict("doesn't apply".into()));
        }
        let before = self.unmerged()?;
        let out = self.output(&["apply", "--3way", ws, &patch])?;
        if out.status.success() {
            return Ok(Outcome::Merged);
        }
        let files: Vec<String> = self.unmerged()?.difference(&before).cloned().collect();
        Ok(Outcome::Conflict(if files.is_empty() {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("doesn't apply")
                .to_owned()
        } else {
            format!("conflict markers in {}", files.join(", "))
        }))
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    fn tree(paths: &[&str]) -> Tree {
        paths
            .iter()
            .map(|p| ((*p).to_owned(), Vec::new()))
            .collect()
    }

    #[test]
    fn removed_folders_are_one_entry() {
        let base = tree(&[
            "Cargo.toml",
            "README.md",
            "examples/a.rs",
            "examples/image/b.png",
            "src/lib.rs",
            "src/old.rs",
            "tests/t.rs",
        ]);
        let copy = tree(&["Cargo.toml", "src/lib.rs", "src/new.rs"]);
        assert_eq!(
            removed_paths(&base, &copy),
            ["README.md", "examples/", "src/old.rs", "tests/"]
        );
        let mut again = base;
        let unmatched = drop_removed(
            &mut again,
            &["examples/".into(), "src/old.rs".into(), "gone/".into()],
        );
        assert_eq!(unmatched, ["gone/"]);
        assert_eq!(
            again.keys().collect::<Vec<_>>(),
            ["Cargo.toml", "README.md", "src/lib.rs", "tests/t.rs"]
        );
    }

    #[test]
    fn only_text_gets_lf_endings() {
        assert_eq!(to_lf(b"a\r\nb\n".to_vec()), b"a\nb\n");
        let binary = b"\x89PNG\r\n\x1a\n\0\0".to_vec();
        assert_eq!(to_lf(binary.clone()), binary);
        let not_utf8 = b"\xff\r\n".to_vec();
        assert_eq!(to_lf(not_utf8.clone()), not_utf8);
    }

    #[test]
    fn keeps_a_patch_description() {
        let patch = b"Drag threshold from Windows.\n\ndiff --git a/x b/x\n--- a/x\n";
        assert_eq!(description(patch), b"Drag threshold from Windows.\n\n");
        assert_eq!(description(b"diff --git a/x b/x\n"), b"");
        assert_eq!(
            slug("src/platform/test/window.rs"),
            "src-platform-test-window-rs"
        );
        assert_eq!(slug("Cargo.toml"), "cargo-toml");
    }

    #[test]
    fn reads_the_package_version() {
        let dir = std::env::temp_dir().join(format!("xtask-gpui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"gpui-pre\"\nversion = \"0.3.14\"\n\n[dependencies.x]\nversion = \"1\"\n",
        )
        .unwrap();
        let version = package_version(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(version, "0.3.14");
    }
}
