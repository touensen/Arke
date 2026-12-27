// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Delay-loads the optional system DLLs in this crate's own test binary.
//!
//! `windows/dll.rs` turns a feature off when its DLL is missing, and its tests check that the gated
//! code never loads the DLL. That only means something when the DLL is delay-loaded, as it is in
//! `arke.exe` (`crates/app/build.rs`, whose list this is part of). Link arguments apply to the
//! package that sets them, so the app's don't reach this crate's tests; nothing else of this crate
//! is linked here.

/// The DLLs `windows/dll.rs::system_dll` checks for; keep them in the app's list too.
const DELAY_LOADED: &[&str] = &[
    "cldapi.dll",
    "winhttp.dll",
    "rstrtmgr.dll",
    "netapi32.dll",
    "mpr.dll",
];

fn main() {
    // Only this file decides the output; without the line Cargo reruns the script whenever any
    // file of the crate changes.
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg=delayimp.lib");
}
