// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux's glue: what is ported so far ([`shell`], [`sys`]), over the stand-ins of
//! `unported.rs` for everything else, under the same names. As more is ported, the stand-ins
//! taken from there give way to modules of Linux's own.

mod admin;
mod clipboard;
mod drag_out;
mod file_ops;
pub(crate) mod http;
mod icons;
mod instance;
pub(crate) mod shell;
pub(crate) mod sys;
pub(crate) mod takeover;
mod trash;
pub(crate) mod tray;
mod video;

pub(crate) use super::unported::VirtualDrop;
pub(crate) use shell::SystemShell;
pub(crate) use video::SharedTexture;
