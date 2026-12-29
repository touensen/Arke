// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folders that follow each other in an open folder of the tree, drawn as one item of the
//! sidebar's list: only the rows in view are made, so a folder can have any number of subfolders.
//! The rows something looks for (the current folder's, the one under the keyboard, an open
//! folder's) are items of their own between two such runs (`Sidebar::pinned_children`).

use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Pixels, SharedString, Window, div, point, prelude::*,
    relative, size,
};

use super::tree::{child_name, parse_tree_key, tree_key};
use crate::theme;
use crate::workspace::sidebar_keys::Part;

/// From the top of one row to the top of the next: a row and the gap between the list's items.
pub(super) fn pitch() -> Pixels {
    theme::h_row_side() + theme::s_2()
}

/// Where `path` is among the subfolders `list` of a folder. They are in the order of their names
/// on a disk; a server or a phone may show others than it sorts by, so there each is looked at.
pub(super) fn child_index(list: &[PathBuf], path: &Path) -> Option<usize> {
    let name = child_name(path);
    let at = list.partition_point(|dir| arke_core::sort::text_cmp(&child_name(dir), &name).is_lt());
    if list.get(at).is_some_and(|dir| dir == path) {
        return Some(at);
    }
    list.iter().position(|dir| dir == path)
}

/// Folders following each other in the tree, none of them open.
pub(in crate::workspace) struct Run {
    /// The subfolders of the folder they are in, and which of them these are.
    pub(super) list: Rc<[PathBuf]>,
    pub(super) range: Range<usize>,
    /// How far in they are drawn, and how deep they are for the keyboard: one more in a group.
    pub(super) depth: usize,
    pub(super) level: usize,
    /// In the tree under the favorites, not under This PC or Network.
    pub(super) favorite: bool,
    pub(super) part: Part,
    /// Where the run was drawn, set as it is laid out.
    pub(super) at: Cell<Option<Bounds<Pixels>>>,
}

impl Run {
    pub(in crate::workspace) const fn part(&self) -> Part {
        self.part
    }

    /// How deep the rows are for the keyboard, as `NavRow::depth` counts it.
    pub(in crate::workspace) const fn nav_depth(&self) -> usize {
        self.level + 1
    }

    /// The key of the row `ix`, counted in the whole folder.
    pub(in crate::workspace) fn key(&self, ix: usize) -> SharedString {
        tree_key(self.favorite, self.depth, &self.list[ix])
    }

    /// The row `key` stands for, if it is one of these.
    pub(in crate::workspace) fn find(&self, key: &str) -> Option<usize> {
        let (favorite, depth, path) = parse_tree_key(key)?;
        if (favorite, depth) != (self.favorite, self.depth)
            || path.parent() != self.list.first()?.parent()
        {
            return None;
        }
        child_index(&self.list, &path).filter(|ix| self.range.contains(ix))
    }

    /// Where the row `ix` is, drawn or not.
    pub(in crate::workspace) fn bounds(&self, ix: usize) -> Option<Bounds<Pixels>> {
        let run = self.at.get()?;
        let below = pitch() * (ix - self.range.start) as f32;
        Some(Bounds::new(
            point(run.left(), run.top() + below),
            size(run.size.width, theme::h_row_side()),
        ))
    }

    /// The rows a key can go to from outside the run or from its row `cursor`: the first and the
    /// last, and the ones beside the cursor.
    pub(in crate::workspace) fn reachable(&self, cursor: Option<usize>) -> Vec<usize> {
        let Range { start, end } = self.range;
        let beside = cursor.map_or(start..start, |ix| {
            ix.saturating_sub(1).max(start)..(ix + 2).min(end)
        });
        let mut rows: Vec<usize> = beside.chain([start, end - 1]).collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }
}

/// Which of `len` rows, each `pitch` from the next and the first at `top`, are in view between
/// `above` and `below`, some of them only in part.
fn in_view(top: f32, pitch: f32, len: usize, above: f32, below: f32) -> Range<usize> {
    if below <= above {
        return 0..0;
    }
    let end = (((below - top) / pitch).ceil().max(0.) as usize).min(len);
    let start = (((above - top) / pitch).floor().max(0.) as usize).min(end);
    start..end
}

/// Makes the rows of a run in this range, counted from its first.
type MakeRows = Box<dyn Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement>>;

/// A [`Run`] as an item of the list: as high as all its rows, with the ones in view in it.
pub(super) struct RunRows {
    run: Rc<Run>,
    /// Rows cut off by the list's edge are dimmed, as the list dims its other rows.
    fade: bool,
    make: MakeRows,
}

impl RunRows {
    pub(super) fn new(
        run: Rc<Run>,
        fade: bool,
        make: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
    ) -> Self {
        Self {
            run,
            fade,
            make: Box::new(make),
        }
    }
}

impl gpui::Element for RunRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        let height = pitch() * self.run.range.len() as f32 - theme::s_2();
        let style = gpui::Style {
            size: size(relative(1.).into(), height.into()),
            flex_shrink: 0.,
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        self.run.at.set(Some(bounds));
        let view = window.content_mask().bounds;
        let rows = in_view(
            f32::from(bounds.top()),
            f32::from(pitch()),
            self.run.range.len(),
            f32::from(view.top()),
            f32::from(view.bottom()),
        );
        if rows.is_empty() {
            return Vec::new();
        }
        let first = rows.start;
        let row = size(bounds.size.width, theme::h_row_side());
        let room = row.map(AvailableSpace::Definite);
        (self.make)(rows, window, cx)
            .into_iter()
            .enumerate()
            .map(|(ix, item)| {
                let top = bounds.top() + pitch() * (first + ix) as f32;
                let cut = self
                    .fade
                    .then(|| {
                        super::layout::cut_opacity((top, row.height), (view.top(), view.bottom()))
                    })
                    .flatten();
                let mut item = div()
                    .flex()
                    .flex_col()
                    .w(row.width)
                    .when_some(cut, gpui::Styled::opacity)
                    .child(item)
                    .into_any_element();
                item.prepaint_as_root(point(bounds.left(), top), room, window, cx);
                item
            })
            .collect()
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        (): &mut (),
        rows: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn only_rows_in_view_are_made() {
        // Rows of 10 from 100 on; the view is from 0 to 50, 95 to 125 and so on.
        let rows = |above: f32, below: f32| in_view(100., 10., 1_000, above, below);
        assert_eq!(rows(0., 50.), 0..0);
        assert_eq!(rows(95., 125.), 0..3);
        assert_eq!(rows(100., 120.), 0..2);
        assert_eq!(rows(5_105., 5_131.), 500..504);
        assert_eq!(rows(10_085., 20_000.), 998..1_000);
        assert_eq!(rows(20_000., 20_100.), 1_000..1_000);
        assert_eq!(rows(50., 50.), 0..0);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_run_knows_its_rows() {
        let list: Rc<[PathBuf]> = (0..9)
            .map(|n| PathBuf::from(format!(r"C:\w\f{n}")))
            .collect();
        let run = Run {
            list,
            range: 2..7,
            depth: 1,
            level: 2,
            favorite: false,
            part: Part::Above,
            at: Cell::new(None),
        };
        assert_eq!(run.find(&run.key(4)), Some(4));
        for other in [
            tree_key(false, 1, Path::new(r"C:\w\f8")),
            tree_key(false, 2, Path::new(r"C:\w\f4")),
            tree_key(true, 1, Path::new(r"C:\w\f4")),
            tree_key(false, 1, Path::new(r"C:\x\f4")),
            "sidebar-home".into(),
        ] {
            assert_eq!(run.find(&other), None, "{other}");
        }
        assert_eq!(run.reachable(None), [2, 6]);
        assert_eq!(run.reachable(Some(2)), [2, 3, 6]);
        assert_eq!(run.reachable(Some(4)), [2, 3, 4, 5, 6]);
        assert_eq!(run.reachable(Some(6)), [2, 5, 6]);

        assert_eq!(run.bounds(3), None);
        run.at.set(Some(Bounds::new(
            point(px(8.), px(50.)),
            size(px(200.), px(400.)),
        )));
        let row = run.bounds(3).expect("drawn");
        assert_eq!(row.top(), px(50.) + pitch());
        assert_eq!(row.size.height, theme::h_row_side());
    }

    /// Where names aren't in the order they are shown in, a folder is still found.
    #[test]
    fn a_folder_is_found_in_any_order() {
        let list = ["b", "a", "c"].map(PathBuf::from);
        for (ix, dir) in list.iter().enumerate() {
            assert_eq!(child_index(&list, dir), Some(ix));
        }
        assert_eq!(child_index(&list, Path::new("d")), None);
    }
}
