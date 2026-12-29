// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Build info and Windows resources.
//!
//! - Version, channel, commit and update source come from env vars set by `cargo xtask build`;
//!   unset means a dev build. `build_info.rs` reads them with `env!`.
//!   - `ARKE_VERSION`: full version (`0.2.0`, `0.2.0-rc.1`, `0.2.0-nightly.20261110`), defaults to
//!     the Cargo version
//!   - `ARKE_CHANNEL`: `stable`, `rc`, `nightly`; defaults to `dev`
//!   - `ARKE_COMMIT`: short commit hash; defaults to asking git
//!   - `ARKE_RELEASES_REPO`: GitHub repo with releases (`owner/name`); empty disables update checks
//! - Icon and file version info (`arke.rc` template). The icon is generated from SVG by
//!   `cargo run -p genicon`.

#![expect(
    clippy::panic,
    reason = "A failing build script should panic; cargo shows the message and stops"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn env_or(name: &str, default: impl FnOnce() -> String) -> String {
    println!("cargo:rerun-if-env-changed={name}");
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(default)
}

fn git_commit() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// What's new in an RC or nightly build: its changes aren't in the changelogs yet, so the
/// pending changesets go into `OUT_DIR/pending_changesets.txt` (separated by a U+001E line) for
/// `whats_new.rs`. Stable and dev builds get an empty file.
fn pending_changesets(manifest: &std::path::Path, channel: &str) {
    let dir = manifest.join("../../.changeset");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut texts: Vec<(PathBuf, String)> = Vec::new();
    if matches!(channel, "rc" | "nightly")
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        for path in entries.flatten().map(|e| e.path()) {
            let changeset = path.extension().is_some_and(|e| e == "md")
                && path.file_name().is_some_and(|n| n != "README.md");
            if changeset && let Ok(text) = std::fs::read_to_string(&path) {
                texts.push((path, text));
            }
        }
    }
    texts.sort();
    let joined: Vec<String> = texts.into_iter().map(|(_, t)| t).collect();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = std::fs::write(
        out.join("pending_changesets.txt"),
        joined.join("\n\u{1e}\n"),
    ) {
        panic!("writing pending_changesets.txt: {e}");
    }
}

/// Writes `text`, compressed, to `OUT_DIR/name` for `texts.rs` to unpack.
fn pack(name: &str, text: &str) {
    use std::io::Write as _;
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join(name);
    let packed = std::fs::File::create(&out).and_then(|file| {
        let mut encoder = flate2::write::ZlibEncoder::new(file, flate2::Compression::best());
        encoder.write_all(text.as_bytes())?;
        encoder.finish()
    });
    if let Err(e) = packed {
        panic!("writing {}: {e}", out.display());
    }
}

/// The changelogs and license texts, each compressed as its file name with `.z`.
fn pack_documents(root: &Path) {
    for name in [
        "CHANGELOG.md",
        "CHANGELOG.zh-TW.md",
        "CHANGELOG.zh-CN.md",
        "LICENSE",
        "THIRD_PARTY_LICENSES.md",
    ] {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
        pack(&format!("{name}.z"), &text);
    }
}

/// The interface texts of `locales/*.yml` for `texts.rs`: `keys.z` with every key, and for each
/// language a file with its texts in the same order (U+0001 for one it doesn't have), listed in
/// `languages.rs`. NUL separates them.
fn pack_interface_texts(manifest: &Path) {
    let dir = manifest.join("locales");
    println!("cargo:rerun-if-changed={}", dir.display());
    let languages = rust_i18n_support::load_locales(&dir.display().to_string(), |_| false);
    let keys: std::collections::BTreeSet<&str> = languages
        .values()
        .flat_map(|texts| texts.keys().map(String::as_str))
        .collect();
    assert!(!keys.is_empty(), "no texts in {}", dir.display());
    let joined = |texts: &mut dyn Iterator<Item = &str>| {
        let texts: Vec<&str> = texts.collect();
        assert!(
            texts.iter().all(|text| !text.contains('\0')),
            "a text in {} has a NUL in it",
            dir.display()
        );
        texts.join("\0")
    };
    pack("keys.z", &joined(&mut keys.iter().copied()));
    let mut code = String::from("&[\n");
    for (language, texts) in &languages {
        let name = format!("{language}.z");
        let mut texts = keys
            .iter()
            .map(|key| texts.get(*key).map_or("\u{1}", String::as_str));
        pack(&name, &joined(&mut texts));
        let _ = writeln!(
            code,
            "    ({language:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}\")) as &[u8]),"
        );
    }
    code.push_str("]\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = std::fs::write(out.join("languages.rs"), code) {
        panic!("writing languages.rs: {e}");
    }
}

/// A folder's pictures by name: the light theme's and the dark one's (`name.webp`,
/// `name-dark.webp`).
type Pictures = std::collections::BTreeMap<String, [Option<PathBuf>; 2]>;

/// Adds the pictures in `dir` to `media`, over those of the same name.
fn read_pictures(dir: &Path, media: &mut Pictures) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        let Some(stem) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".webp"))
        else {
            continue;
        };
        let (name, slot) = stem.strip_suffix("-dark").map_or((stem, 0), |n| (n, 1));
        media.entry(name.to_owned()).or_default()[slot] = Some(path.clone());
    }
}

/// The pictures built into the exe, as `OUT_DIR/pictures.rs` for `whats_new.rs`: `MEDIA`, the
/// highlights' of What's new, and `TOUR`, the welcome page's in `assets/tour`; both list
/// `(name, light WebP, dark WebP)`. One that is in both is in the exe once.
///
/// The highlights' are the last released version's with highlights in `assets/whats_new`
/// (`cargo xtask version` puts them there), and for an RC or nightly build also its pending ones'
/// in `.changeset/media`.
fn pictures(manifest: &Path, channel: &str) {
    let (released, tour) = (
        manifest.join("assets/whats_new"),
        manifest.join("assets/tour"),
    );
    for dir in [&released, &tour] {
        // A folder that doesn't exist would rerun the script on every build: then watch its
        // parent.
        let watched = if dir.is_dir() {
            dir.clone()
        } else {
            manifest.join("assets")
        };
        println!("cargo:rerun-if-changed={}", watched.display());
    }
    let mut highlights = Pictures::new();
    // The web build shows neither What's new nor the tour, and every byte is a download there.
    let on_web = std::env::var("CARGO_CFG_TARGET_FAMILY").is_ok_and(|family| family == "wasm");
    let [released, tour] = [released, tour].map(|dir| if on_web { PathBuf::new() } else { dir });
    read_pictures(&released, &mut highlights);
    if matches!(channel, "rc" | "nightly") {
        // Watched with the changesets (`pending_changesets`).
        read_pictures(&manifest.join("../../.changeset/media"), &mut highlights);
    }
    let mut steps = Pictures::new();
    read_pictures(&tour, &mut steps);

    // Each picture's bytes, and the static that has them.
    let mut kept: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    let mut code = String::new();
    let mut tables = String::new();
    for (table, media) in [("MEDIA", highlights), ("TOUR", steps)] {
        let _ = writeln!(tables, "static {table}: &[BuiltMedia] = &[");
        for (name, paths) in media {
            let [light, dark] = paths.map(|path| {
                let Some(path) = path else {
                    return "None".to_owned();
                };
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
                let (many, size) = (kept.len(), bytes.len());
                let at = *kept.entry(bytes).or_insert_with(|| {
                    let path = path.display().to_string();
                    let _ = writeln!(
                        code,
                        "static P{many}: [u8; {size}] = *include_bytes!({path:?});"
                    );
                    many
                });
                format!("Some(&P{at})")
            });
            let _ = writeln!(tables, "    ({name:?}, {light}, {dark}),");
        }
        tables.push_str("];\n");
    }
    code.push_str(&tables);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = std::fs::write(out.join("pictures.rs"), code) {
        panic!("writing pictures.rs: {e}");
    }
}

/// DLLs that only the window (graphics, text, accessibility, networking, devices) needs are
/// loaded on first use instead of at start. A short-lived `arke.exe` that only hands a folder to
/// the running Arke (Win+E, opening a folder from another program, `--api`) then skips them.
/// A delayed load that fails is an exception that ends the process, so what is here must be
/// there or never called:
/// - Core DLLs every Windows has (graphics, text, window manager, common controls, crypto,
///   devices, shell properties, process and version info, multimedia): Windows can't run
///   without them.
///
/// Not `ws2_32.dll`: without LTO (dev and `release-fast` builds) the linker left the sockets
/// functions only the standard library imports (`select`, `getaddrinfo`, `freeaddrinfo`) out of
/// the delay-load name table, so their first call crashed (opening a mapped network drive).
/// - Optional ones that a stripped install can lack: `uiautomationcore.dll` (checked where GPUI
///   sets up accessibility, `third_party/gpui-pre-windows`), `winhttp.dll`, `mpr.dll`,
///   `netapi32.dll`, `cldapi.dll` and `rstrtmgr.dll`. Their callers ask
///   `win_dll::system_dll` first and turn the feature off when it is missing.
const DELAY_LOADED: &[&str] = &[
    "d3d11.dll",
    "dxgi.dll",
    "dcomp.dll",
    "dwrite.dll",
    "dwmapi.dll",
    "uiautomationcore.dll",
    "winhttp.dll",
    "winmm.dll",
    "setupapi.dll",
    "cfgmgr32.dll",
    "rstrtmgr.dll",
    "netapi32.dll",
    "mpr.dll",
    "cldapi.dll",
    "crypt32.dll",
    "secur32.dll",
    "comctl32.dll",
    "propsys.dll",
    "psapi.dll",
    "userenv.dll",
    "version.dll",
];

fn delay_load() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bin=arke=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bin=arke=delayimp.lib");
}

/// The checkout's git directory: `.git` itself, or in a linked worktree the folder its `.git` file
/// names (`gitdir: ...`), which holds that worktree's own HEAD. `None` outside a checkout (a source
/// archive).
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let dir = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
    Some(if dir.is_absolute() {
        dir
    } else {
        root.join(dir)
    })
}

/// Where the branches are: the git directory itself, or for a linked worktree the main checkout's,
/// named by its `commondir` file.
fn common_dir(git: &Path) -> PathBuf {
    std::fs::read_to_string(git.join("commondir")).map_or_else(
        |_| git.to_path_buf(),
        |common| {
            let common = PathBuf::from(common.trim());
            if common.is_absolute() {
                common
            } else {
                git.join(common)
            }
        },
    )
}

fn main() {
    // Arke runs on Windows only for now: say so up front. On other systems the platform layer is
    // stand-ins that answer "unsupported" (`platform/unported.rs`), enough for CI to check that
    // shared code builds there, not for an app that works. `ARKE_UNPORTED=1` builds it anyway.
    println!("cargo:rerun-if-env-changed=ARKE_UNPORTED");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        && std::env::var_os("ARKE_UNPORTED").is_none()
    {
        println!(
            "cargo::error=Arke builds for Windows only for now. See \"Will there be a Linux or \
             macOS version?\" in the README: https://github.com/Koimsurai/Arke#faq"
        );
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let version = env_or("ARKE_VERSION", || {
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    });
    let channel = env_or("ARKE_CHANNEL", || "dev".into());
    let commit = env_or("ARKE_COMMIT", git_commit);
    let repo = env_or("ARKE_RELEASES_REPO", String::new);
    println!("cargo:rustc-env=ARKE_VERSION={version}");
    println!("cargo:rustc-env=ARKE_CHANNEL={channel}");
    println!("cargo:rustc-env=ARKE_COMMIT={commit}");
    println!("cargo:rustc-env=ARKE_RELEASES_REPO={repo}");
    // Rerun on a new commit so dev builds don't show a stale hash. A path that doesn't exist would
    // rerun the script on every build, so outside a checkout nothing is watched.
    if let Some(git) = git_dir(&manifest.join("../..")) {
        println!("cargo:rerun-if-changed={}", git.join("HEAD").display());
        // On a branch a commit moves only that branch's ref. Watching every branch would rerun the
        // script whenever another worktree of the same repository commits.
        if let Some(branch) = std::fs::read_to_string(git.join("HEAD"))
            .ok()
            .and_then(|head| head.strip_prefix("ref:").map(|r| r.trim().to_owned()))
        {
            let common = common_dir(&git);
            let loose = common.join(&branch);
            let packed = common.join("packed-refs");
            if loose.exists() {
                println!("cargo:rerun-if-changed={}", loose.display());
            } else if packed.exists() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }

    pending_changesets(&manifest, &channel);
    pictures(&manifest, &channel);
    pack_documents(&manifest.join("../.."));
    pack_interface_texts(&manifest);
    delay_load();

    println!("cargo:rerun-if-changed=arke.rc");
    println!("cargo:rerun-if-changed=assets/brand/arke.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // File versions are four numbers only: 0.2.0-rc.1 -> 0,2,0,0
    let numbers: Vec<u32> = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|n| n.parse().unwrap_or(0))
        .chain(std::iter::repeat(0))
        .take(4)
        .collect();
    let file_version = numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let icon = manifest.join("assets/brand/arke.ico");
    let template = std::fs::read_to_string(manifest.join("arke.rc"))
        .unwrap_or_else(|err| panic!("cannot read arke.rc: {err}"));
    let rc = template
        .replace("@ICON@", &icon.display().to_string().replace('\\', "/"))
        .replace("@FILEVERSION@", &file_version)
        .replace("@VERSION@", &version);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("arke.rc");
    std::fs::write(&out, rc).unwrap_or_else(|err| panic!("cannot write {}: {err}", out.display()));
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_optional()
        .unwrap_or_else(|err| panic!("cannot compile Windows resource arke.rc: {err}"));
}
