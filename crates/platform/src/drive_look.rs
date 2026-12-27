// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a drive is drawn as: a disk in the computer, one on a cable, a stick, or a disc drive.
//!
//! The facts are read by the system's own module (`windows::drive_look`); the decision is here so
//! it is the same on every system and a test can feed it facts without a drive.

/// What a local drive is, for its icon (#2421).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveLook {
    /// A disk in the computer, and whatever doesn't say.
    #[default]
    Fixed,
    /// A disk on a cable: Windows calls it fixed, like the ones inside, and only its bus tells.
    External,
    /// A stick or a memory card.
    Stick,
    /// A CD, DVD or Blu-ray drive with a disc in it.
    Disc,
    /// One without.
    EmptyDisc,
}

/// What was found out about a drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    /// The system calls it a fixed disk; whether its bus is one that leaves the computer.
    Fixed {
        /// USB, FireWire or a card slot.
        external_bus: bool,
    },
    /// The system calls it removable.
    Removable,
    /// An optical drive, and whether a disc is in it.
    Optical {
        /// The drive says a disc is in and ready.
        disc: bool,
    },
    /// Anything else (a memory disk, a network drive).
    Other,
}

impl DriveLook {
    /// A disc drive with a disc in it.
    #[must_use]
    pub const fn is_disc(self) -> bool {
        matches!(self, Self::Disc)
    }
}

impl From<DriveKind> for DriveLook {
    fn from(kind: DriveKind) -> Self {
        match kind {
            DriveKind::Fixed { external_bus: true } => Self::External,
            DriveKind::Removable => Self::Stick,
            DriveKind::Optical { disc: true } => Self::Disc,
            DriveKind::Optical { disc: false } => Self::EmptyDisc,
            DriveKind::Fixed {
                external_bus: false,
            }
            | DriveKind::Other => Self::Fixed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DriveKind, DriveLook};

    /// A disk on a cable is told from one inside by its bus alone.
    #[test]
    fn a_drive_is_drawn_as_what_it_is() {
        let look = |kind| DriveLook::from(kind);
        assert_eq!(
            look(DriveKind::Fixed { external_bus: true }),
            DriveLook::External
        );
        assert_eq!(
            look(DriveKind::Fixed {
                external_bus: false
            }),
            DriveLook::Fixed
        );
        assert_eq!(look(DriveKind::Removable), DriveLook::Stick);
        assert_eq!(look(DriveKind::Optical { disc: true }), DriveLook::Disc);
        assert_eq!(
            look(DriveKind::Optical { disc: false }),
            DriveLook::EmptyDisc
        );
        assert_eq!(look(DriveKind::Other), DriveLook::Fixed);
    }
}
