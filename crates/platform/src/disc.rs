// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What an optical drive holds, decided from a few cheap facts about it.
//!
//! The facts are read by the system's own module (`windows::optical`); the decision is here so it
//! is the same on every system and a test can feed it facts without a drive.

/// What a drive's disc is, as far as Arke can tell without reading it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscMedia {
    /// Not an optical drive (or not a local drive at all).
    #[default]
    NotOptical,
    /// An optical drive with no disc in it.
    NoDisc,
    /// A disc nothing has been written to: Windows burns to it through its staging area, and
    /// listing it finds nothing after a long wait.
    Blank,
    /// A disc with a file system or tracks on it.
    Readable,
}

/// What was found out about one drive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriveFacts {
    /// The drive is a CD, DVD or Blu-ray drive.
    pub optical: bool,
    /// Something is in the drive and it answered.
    pub media_present: bool,
    /// The system recognized a file system on the disc (it could read the volume).
    pub volume_recognized: bool,
    /// Tracks the disc's table of contents lists (0 for blank media or when it can't be read).
    pub tracks: u32,
}

impl DiscMedia {
    /// The decision: blank means a disc is in an optical drive and it has neither a file system
    /// nor any track, so there is nothing to list.
    #[must_use]
    pub const fn from_facts(facts: DriveFacts) -> Self {
        if !facts.optical {
            Self::NotOptical
        } else if !facts.media_present {
            Self::NoDisc
        } else if facts.volume_recognized || facts.tracks > 0 {
            Self::Readable
        } else {
            Self::Blank
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DiscMedia, DriveFacts};

    fn facts(optical: bool, media: bool, volume: bool, tracks: u32) -> DiscMedia {
        DiscMedia::from_facts(DriveFacts {
            optical,
            media_present: media,
            volume_recognized: volume,
            tracks,
        })
    }

    #[test]
    fn only_a_disc_with_nothing_on_it_is_blank() {
        assert_eq!(facts(true, true, false, 0), DiscMedia::Blank);
        // A data disc, an audio disc and a disc in a file system Windows lacks are all read.
        assert_eq!(facts(true, true, true, 1), DiscMedia::Readable);
        assert_eq!(facts(true, true, true, 0), DiscMedia::Readable);
        assert_eq!(facts(true, true, false, 12), DiscMedia::Readable);
        assert_eq!(facts(true, false, false, 0), DiscMedia::NoDisc);
        // Whatever else was found, a drive that isn't optical never is.
        assert_eq!(facts(false, true, false, 0), DiscMedia::NotOptical);
        assert_eq!(facts(false, false, false, 0), DiscMedia::NotOptical);
        assert_eq!(DiscMedia::default(), DiscMedia::NotOptical);
    }
}
