// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A made-up phone for screenshots and recordings, in builds with the `demo-devices` feature only
//! (never a release): `ARKE_DEMO_PHONE=Name=C:\folder` shows a device called Name whose storages
//! are the folder's subfolders, read into memory at start. What is written to it stays in memory.
//! Without the variable, Windows' own devices are used as always.

use std::path::Path;
use std::sync::Arc;

use arke_remote::mtp::Portable;
use arke_remote::testing_mtp::{FakeDevices, Node};

/// The devices Arke sees: the made-up phone when `ARKE_DEMO_PHONE` names one, else `system`.
pub(crate) fn portable(system: Arc<dyn Portable>) -> Arc<dyn Portable> {
    let Some(spec) = std::env::var_os("ARKE_DEMO_PHONE") else {
        return system;
    };
    let spec = spec.to_string_lossy().into_owned();
    let Some((name, dir)) = spec.split_once('=') else {
        log::warn!("demo phone: ARKE_DEMO_PHONE is Name=folder, not {spec}");
        return system;
    };
    let devices = FakeDevices::default();
    devices.plug("demo-phone", name, read_folder(Path::new(dir)));
    log::info!("demo phone: {name} from {dir}");
    Arc::new(devices)
}

/// `dir` and everything in it, as a folder of the made-up phone.
fn read_folder(dir: &Path) -> Node {
    let mut items = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let node = if path.is_dir() {
            read_folder(&path)
        } else {
            Node::File(std::fs::read(&path).unwrap_or_default())
        };
        items.insert(name, node);
    }
    Node::Folder(items)
}
