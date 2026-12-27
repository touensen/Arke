// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The weights an installed font comes in.

use arke_core::wide;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_NONE, DWRITE_FONT_STYLE_NORMAL,
    DWriteCreateFactory, IDWriteFactory, IDWriteFont, IDWriteLocalizedStrings,
};
use windows::core::{BOOL, PCWSTR};

/// The upright weights `family` has, lightest first, each with the font's own name for it in
/// `locale` ("Semibold"). Weights Windows would only imitate aren't listed. Empty for a font that
/// isn't installed. Background thread: the first call may read the font files.
pub fn weights(family: &str, locale: &str) -> Vec<(u16, String)> {
    match read(family, locale) {
        Ok(found) => found,
        Err(err) => {
            log::warn!("reading a font's weights failed: {err}");
            Vec::new()
        }
    }
}

fn read(family: &str, locale: &str) -> windows::core::Result<Vec<(u16, String)>> {
    let name = wide(family);
    let mut found: Vec<(u16, String)> = Vec::new();
    // SAFETY: a plain creation call.
    let factory = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }?;
    let mut fonts = None;
    // SAFETY: `fonts` is a live out param.
    unsafe { factory.GetSystemFontCollection(&raw mut fonts, false) }?;
    let Some(fonts) = fonts else {
        return Ok(found);
    };
    let (mut at, mut exists) = (0, BOOL::default());
    // SAFETY: `name` is NUL-terminated and the out params are live.
    unsafe { fonts.FindFamilyName(PCWSTR(name.as_ptr()), &raw mut at, &raw mut exists) }?;
    if !exists.as_bool() {
        return Ok(found);
    }
    // SAFETY: `at` is the family just found.
    let faces = unsafe { fonts.GetFontFamily(at) }?;
    // SAFETY: a plain query.
    let count = unsafe { faces.GetFontCount() };
    for ix in 0..count {
        // SAFETY: `ix` is within the family's fonts.
        let face = unsafe { faces.GetFont(ix) }?;
        // SAFETY: a plain query.
        let style = unsafe { face.GetStyle() };
        // SAFETY: a plain query.
        let imitated = unsafe { face.GetSimulations() } != DWRITE_FONT_SIMULATIONS_NONE;
        // SAFETY: a plain query.
        let weight = unsafe { face.GetWeight() };
        if style != DWRITE_FONT_STYLE_NORMAL || imitated {
            continue;
        }
        let Ok(weight) = u16::try_from(weight.0) else {
            continue;
        };
        // A family with condensed faces has each weight more than once.
        if found.iter().all(|(have, _)| *have != weight) {
            found.push((weight, face_name(&face, locale)));
        }
    }
    found.sort_by_key(|(weight, _)| *weight);
    Ok(found)
}

/// The face's name in `locale`, else in English, else the first it has; empty when it has none.
fn face_name(face: &IDWriteFont, locale: &str) -> String {
    // SAFETY: a plain call on a live font.
    let Ok(names) = (unsafe { face.GetFaceNames() }) else {
        return String::new();
    };
    let at = [locale, "en-us"]
        .into_iter()
        .find_map(|locale| index_of(&names, locale))
        .unwrap_or(0);
    // SAFETY: a plain query.
    let Ok(length) = (unsafe { names.GetStringLength(at) }) else {
        return String::new();
    };
    let length = length as usize;
    let mut buffer = vec![0; length + 1];
    // SAFETY: the buffer has room for the string and its NUL.
    if unsafe { names.GetString(at, &mut buffer) }.is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length])
}

fn index_of(names: &IDWriteLocalizedStrings, locale: &str) -> Option<u32> {
    let locale = wide(locale.to_ascii_lowercase());
    let (mut at, mut exists) = (0, BOOL::default());
    // SAFETY: `locale` is NUL-terminated and the out params are live.
    unsafe { names.FindLocaleName(PCWSTR(locale.as_ptr()), &raw mut at, &raw mut exists) }.ok()?;
    exists.as_bool().then_some(at)
}

#[cfg(test)]
mod tests {
    use super::weights;

    /// Segoe UI is on every Windows, in more than one weight.
    #[test]
    fn a_font_lists_its_own_weights() {
        let found = weights("Segoe UI", "en-US");
        let of = |weight: u16| {
            found
                .iter()
                .find(|(have, _)| *have == weight)
                .map(|(_, name)| name.as_str())
        };
        assert_eq!(of(400), Some("Regular"), "{found:?}");
        assert_eq!(of(700), Some("Bold"), "{found:?}");
        assert!(found.is_sorted_by_key(|(weight, _)| *weight));
        assert!(weights("Not A Font Anyone Has", "en-US").is_empty());
    }
}
