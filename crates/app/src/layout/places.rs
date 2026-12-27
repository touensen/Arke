// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The order of the drives and folders under This PC and Network (#1262, #1258), arranged in the
//! layout editor (`workspace/edit_layout/places.rs`) and kept in `Settings::place_order`.
//!
//! It follows the rules of the other orders (`layout.rs`): a place it doesn't name (a drive just
//! plugged in) comes after the one before it in the built-in order, one it names that isn't there
//! now keeps its place for when it is back, and an empty list is the built-in order. Everything
//! that lists the drives follows it: the sidebar, open or collapsed, Home and the path bar's menu.

use std::path::{Path, PathBuf};

use arke_core::path::same;

use super::resolve_by;
use crate::settings::Settings;
use crate::shell::Place;

/// `places` in the order arranged.
pub(crate) fn arranged<'a>(places: &'a [Place], s: &Settings) -> Vec<&'a Place> {
    if s.place_order.is_empty() {
        return places.iter().collect();
    }
    let builtin: Vec<usize> = (0..places.len()).collect();
    let named = s
        .place_order
        .iter()
        .filter_map(|path| places.iter().position(|p| same(&p.path, path)));
    resolve_by(&builtin, named)
        .into_iter()
        .map(|ix| &places[ix])
        .collect()
}

/// Moves the place at `path` just before the one at `passed`, or just after it (`after`), whatever
/// else is between them (a place of the other section, one that isn't there now). `places`: the
/// ones there are, in the built-in order. Whether it moved.
pub(crate) fn move_beside(
    s: &mut Settings,
    places: &[Place],
    path: &Path,
    passed: &Path,
    after: bool,
) -> bool {
    let builtin: Vec<&Path> = places.iter().map(|p| p.path.as_path()).collect();
    // The names as they are now, so a path stored in another spelling is still the same place.
    let named = s.place_order.iter().map(|stored| {
        builtin
            .iter()
            .copied()
            .find(|p| same(p, stored))
            .unwrap_or(stored.as_path())
    });
    let was = resolve_by(&builtin, named);
    let Some(at) = was.iter().position(|p| same(p, path)) else {
        return false;
    };
    let mut order = was.clone();
    let moved = order.remove(at);
    let Some(beside) = order.iter().position(|p| same(p, passed)) else {
        return false;
    };
    order.insert(beside + usize::from(after), moved);
    if order == was {
        return false;
    }
    let order: Vec<PathBuf> = if order == builtin {
        Vec::new()
    } else {
        order.into_iter().map(Path::to_path_buf).collect()
    };
    s.place_order = order;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::PlaceKind;

    fn drives(names: &[&str]) -> Vec<Place> {
        names
            .iter()
            .map(|name| Place {
                label: (*name).to_owned(),
                path: PathBuf::from(*name),
                kind: PlaceKind::Drive {
                    remote: false,
                    space: None,
                },
            })
            .collect()
    }

    fn shown(places: &[Place], s: &Settings) -> String {
        arranged(places, s)
            .iter()
            .map(|p| p.label.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn places_are_drawn_as_arranged_and_new_ones_where_they_belong() {
        let mut s = Settings::default();
        let four = drives(&["c", "d", "e", "f"]);
        assert_eq!(shown(&four, &s), "c d e f");
        assert!(move_beside(
            &mut s,
            &four,
            Path::new("e"),
            Path::new("c"),
            false
        ));
        assert_eq!(shown(&four, &s), "e c d f");
        assert!(move_beside(
            &mut s,
            &four,
            Path::new("c"),
            Path::new("f"),
            true
        ));
        assert_eq!(shown(&four, &s), "e d f c");

        // E: is unplugged and something moves meanwhile: it comes back to where it was.
        let three = drives(&["c", "d", "f"]);
        assert_eq!(shown(&three, &s), "d f c");
        assert!(move_beside(
            &mut s,
            &three,
            Path::new("f"),
            Path::new("d"),
            false
        ));
        assert_eq!(shown(&four, &s), "e f d c");
        // A drive never arranged comes after the one before it as built.
        assert_eq!(shown(&drives(&["c", "d", "e", "f", "g"]), &s), "e f g d c");
    }

    #[test]
    fn put_back_as_built_nothing_is_kept() {
        let mut s = Settings::default();
        let two = drives(&["c", "d"]);
        let (c, d) = (Path::new("c"), Path::new("d"));
        assert!(!move_beside(&mut s, &two, c, d, false), "already before it");
        assert!(move_beside(&mut s, &two, c, d, true));
        assert!(!s.place_order.is_empty());
        assert!(move_beside(&mut s, &two, c, d, false));
        assert!(s.place_order.is_empty());
        assert!(!move_beside(&mut s, &two, Path::new("x"), d, false));
    }
}
