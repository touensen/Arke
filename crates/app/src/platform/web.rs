// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A browser's glue, for the Arke on its website (`web/README.md`): files kept in memory
//! ([`files`]) with places, a clipboard and a Recycle Bin for them ([`shell`]), over the stand-ins
//! of `unported.rs` for everything else, under the same names.

mod files;
pub(crate) mod shell;
pub(crate) mod sys;

pub(crate) use super::unported::{SharedTexture, VirtualDrop, http, takeover, tray};
pub(crate) use shell::SystemShell;
