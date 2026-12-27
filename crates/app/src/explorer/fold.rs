// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How the pane row gives way (#388, #474, #528), kept free of gpui state so it can be tested
//! over generated widths.
//!
//! The row holds Up, the path bar, the folder's buttons or the selection's, and the view tools.
//! The item count and the selection's summary aren't in it: they are in the status row along the
//! paper's bottom (`explorer/status_chip.rs`). The path bar keeps a share of the row that only
//! the pane's width sets ([`path_bar_width`]), never the folder shown: what folds depends on the
//! width alone, so at a given width the row shows the same buttons in a deep folder as in a
//! shallow one, and they don't come and go as you navigate. The path bar also takes whatever
//! room the rest leaves over. A path too long for its box collapses levels into "…" inside it
//! (the drive and the current folder stay, the middle levels go first; see
//! `layout::collapse_crumbs`); a click on the bar's blank end shows the whole path as text.
//!
//! In the room beside that share, the rest gives way one step at a time, the way File
//! Explorer's and Finder's toolbars do:
//!
//! 1. everything: the view switcher, Sort, synchronized browsing and compare (split view), every
//!    button;
//! 2. the view switcher (Details, Icons, Columns, Photos and its chevron) gives way to the view
//!    options button alone, which shows the current view and opens the same flyout, as in split
//!    panes;
//! 3. Sort moves into "⋯" (its menu has "Sort by", the current column and direction checked);
//! 4. synchronized browsing and compare move into "⋯", checked while on;
//! 5. Copy to/Move to the other side drop their labels, then the selection's buttons move into
//!    "⋯" one at a time, the least used first and Delete last;
//! 6. with all of that folded, the path bar gives up its share and takes what is left
//!    ([`RowLayout::squeezed`]).
//!
//! "⋯" is one per row: the selection's, or with nothing selected one among the view tools. With a
//! selection, new folder is the first of its buttons to fold (#2385). The view options button,
//! the preview and split toggles, and with nothing selected new folder and paste, never fold: the
//! flyout holds settings found nowhere else in the row's menus, and a toggle that changes the
//! pane's width would fold away under the pointer that pressed it (and is the way out of a narrow
//! pane).
//!
//! Text is measured by the caller; this only adds widths up.

/// The path bar's share of the pane row, before [`PATH_BAR_MIN`] and [`PATH_BAR_MAX`] (#528).
pub(super) const PATH_BAR_SHARE: f32 = 0.4;
/// The narrowest the path bar's share gets, at 100 % (it scales with the UI): about
/// "C: › … › a folder" and the blank end to click.
pub(super) const PATH_BAR_MIN: f32 = 240.;
/// The widest the path bar's share gets, at 100 %: past it, a wide pane's room goes to the
/// buttons first (and to the path bar again once they all show).
pub(super) const PATH_BAR_MAX: f32 = 520.;

/// The width the path bar keeps in a pane row `pane` wide, whatever folder it shows (#528):
/// [`PATH_BAR_SHARE`] of the row, kept between [`PATH_BAR_MIN`] and [`PATH_BAR_MAX`] (`scale`:
/// the UI scale, 1 at 100 %). The one place the policy lives: a fixed width is both limits the
/// same, a plain proportion a minimum of zero and no maximum. Whatever it is, it must not grow
/// faster than the pane (here 0.4 px a pixel), or a wider pane could fold more.
pub(super) fn path_bar_width(pane: f32, scale: f32) -> f32 {
    (pane * PATH_BAR_SHARE).clamp(PATH_BAR_MIN * scale, PATH_BAR_MAX * scale)
}

/// The widths the selection's layouts are made of, as drawn.
#[derive(Clone, Debug)]
pub(super) struct SelectionParts {
    /// The buttons in the order they move into "⋯", the least used first.
    pub(super) buttons: Vec<f32>,
    /// What Copy to/Move to's labels add to the buttons (zero: they have none).
    pub(super) labels: f32,
    /// "⋯".
    pub(super) more: f32,
    /// The gap between the row's pieces.
    pub(super) gap: f32,
}

/// How the selection is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SelectionLayout {
    /// Copy to/Move to show their labels.
    pub(super) labels: bool,
    /// How many of the buttons, from the least used, are in "⋯".
    pub(super) hidden: usize,
    /// How many buttons there are.
    pub(super) buttons: usize,
    /// Some of the view tools (Sort, the dual pane toggles) are in the selection's "⋯" too,
    /// which shows even with every button drawn.
    pub(super) tools: bool,
}

impl SelectionLayout {
    /// Whether button `ix` (in the order of [`SelectionParts::buttons`]) is drawn.
    pub(super) const fn shows(&self, ix: usize) -> bool {
        ix >= self.hidden && ix < self.buttons
    }

    /// "⋯" is drawn: some button, or some view tool, is in it.
    pub(super) const fn more(&self) -> bool {
        self.hidden > 0 || self.tools
    }

    /// Every button is in "⋯": only "⋯" is drawn.
    pub(super) const fn folded(&self) -> bool {
        self.hidden >= self.buttons
    }
}

impl SelectionParts {
    /// How wide `layout` is drawn.
    pub(super) fn width(&self, layout: &SelectionLayout) -> f32 {
        if layout.folded() {
            return self.more;
        }
        let shown = &self.buttons[layout.hidden.min(self.buttons.len())..];
        let labels = if layout.labels { self.labels } else { 0. };
        let more = if layout.more() { self.more } else { 0. };
        // The buttons and "⋯", a gap apart.
        let pieces = shown.len() + usize::from(layout.more());
        let buttons: f32 = shown.iter().sum();
        let gaps = self.gap * pieces.saturating_sub(1) as f32;
        buttons + labels + more + gaps
    }

    /// The selection's layouts from the roomiest to the narrowest, each one step shorter than the
    /// one before: the labels go, then the buttons one by one. `tools`: some view tools are in
    /// "⋯".
    fn steps(&self, tools: bool) -> impl Iterator<Item = SelectionLayout> + use<> {
        let buttons = self.buttons.len();
        let labels = self.labels > 0.;
        let layout = move |labels, hidden| SelectionLayout {
            labels,
            hidden,
            buttons,
            tools,
        };
        [layout(labels, 0), layout(false, 0)]
            .into_iter()
            .chain((1..=buttons).map(move |hidden| layout(false, hidden)))
    }

    /// Everything drawn.
    const fn everything(&self, tools: bool) -> SelectionLayout {
        SelectionLayout {
            labels: self.labels > 0.,
            hidden: 0,
            buttons: self.buttons.len(),
            tools,
        }
    }

    /// Just "⋯".
    const fn folded(&self, tools: bool) -> SelectionLayout {
        SelectionLayout {
            labels: false,
            hidden: self.buttons.len(),
            buttons: self.buttons.len(),
            tools,
        }
    }
}

/// What the row shows between the path bar and the view tools.
#[derive(Clone, Debug)]
pub(super) enum Info {
    /// Nothing selected: paste, new folder and the comparison's chip, as wide as they were
    /// drawn, which don't fold.
    Folder { rest: f32 },
    /// The selection's buttons, which give way in steps.
    Selection(SelectionParts),
}

/// The widths the pane row's layouts are made of, as drawn, the path bar's aside.
#[derive(Clone, Debug)]
pub(super) struct RowParts {
    /// The view switcher.
    pub(super) switcher: f32,
    /// The view options button that stands in for it (as wide as the switcher: there is none,
    /// in split panes).
    pub(super) view: f32,
    /// Sort, with the gap after it (zero: there is none, while searching).
    pub(super) sort: f32,
    /// Synchronized browsing and compare, with the gap before them (zero: there are none, but in
    /// a split tab's last pane).
    pub(super) toggles: f32,
    /// "⋯" among the view tools, with the gap after it, where nothing is selected to hold it.
    pub(super) more: f32,
    pub(super) info: Info,
}

/// How far the view tools have given way, in the order they do: each step keeps the ones
/// before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Tools {
    /// Everything drawn.
    All,
    /// The view switcher gave way to the view options button.
    ViewButton,
    /// Sort is in "⋯" too.
    SortFolded,
    /// Synchronized browsing and compare are in "⋯" too.
    TogglesFolded,
}

impl Tools {
    /// Every step, roomiest first.
    const ALL: [Self; 4] = [
        Self::All,
        Self::ViewButton,
        Self::SortFolded,
        Self::TogglesFolded,
    ];

    /// The view switcher is drawn (where there is one).
    pub(super) const fn switcher(self) -> bool {
        matches!(self, Self::All)
    }

    /// Sort is in "⋯" (where there is a Sort).
    pub(super) const fn sort_folded(self) -> bool {
        matches!(self, Self::SortFolded | Self::TogglesFolded)
    }

    /// Synchronized browsing and compare are in "⋯" (where there are any).
    pub(super) const fn toggles_folded(self) -> bool {
        matches!(self, Self::TogglesFolded)
    }
}

/// How the pane row is drawn, and whether the path bar has to make do with less than its share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RowLayout {
    /// How far the view tools have given way.
    pub(super) tools: Tools,
    /// Some of the view tools the row has (Sort, the dual pane toggles) are in "⋯".
    pub(super) in_more: bool,
    /// The selection's layout; `None` with nothing selected.
    pub(super) selection: Option<SelectionLayout>,
    /// Even everything folded leaves the path bar short of its share (a very narrow pane): it
    /// takes what is left, down to just the current folder.
    pub(super) squeezed: bool,
}

impl RowLayout {
    /// The view switcher is drawn (where there is one).
    pub(super) const fn switcher(&self) -> bool {
        self.tools.switcher()
    }

    /// Sort is in "⋯" (where there is a Sort).
    pub(super) const fn sort_folded(&self) -> bool {
        self.tools.sort_folded()
    }

    /// Synchronized browsing and compare are in "⋯" (where there are any).
    pub(super) const fn toggles_folded(&self) -> bool {
        self.tools.toggles_folded()
    }

    /// Some of the view tools are in "⋯".
    #[cfg(test)]
    pub(super) const fn tools_folded(&self) -> bool {
        self.in_more
    }

    /// "⋯" among the view tools: some of them are in it, and no selection's "⋯" holds them.
    pub(super) const fn tools_more(&self) -> bool {
        self.in_more && self.selection.is_none()
    }
}

impl RowParts {
    /// How wide the row's info (the folder's buttons or the selection's) and its foldable view
    /// tools ("⋯", Sort, the view switcher or button, the dual pane toggles) are drawn in
    /// `layout`.
    pub(super) fn widths(&self, layout: &RowLayout) -> (f32, f32) {
        let info = match (&self.info, &layout.selection) {
            (Info::Folder { rest }, _) => *rest,
            (Info::Selection(parts), Some(selection)) => parts.width(selection),
            (Info::Selection(_), None) => 0.,
        };
        let view = if layout.switcher() {
            self.switcher
        } else {
            self.view
        };
        let sort = if layout.sort_folded() { 0. } else { self.sort };
        let toggles = if layout.toggles_folded() {
            0.
        } else {
            self.toggles
        };
        let more = if layout.tools_more() { self.more } else { 0. };
        (info, view + sort + toggles + more)
    }

    /// Whether `layout` leaves the path bar its share `path_bar` (see [`path_bar_width`]) out of
    /// `room`, as the row is laid out: in whole pixels, so the info and the view tools may each
    /// take up to their width rounded up. The share isn't rounded: it is a minimum, not text, and
    /// rounding it would let a fraction of a pixel more room fold something.
    pub(super) fn fits(&self, layout: &RowLayout, path_bar: f32, room: f32) -> bool {
        let (info, tools) = self.widths(layout);
        info.ceil() + tools.ceil() + path_bar <= room
    }

    /// The row with its view tools given way as far as `tools`, and the selection, if any, all
    /// drawn.
    pub(super) const fn at(&self, tools: Tools) -> RowLayout {
        let in_more = (tools.sort_folded() && self.sort > 0.)
            || (tools.toggles_folded() && self.toggles > 0.);
        RowLayout {
            tools,
            in_more,
            selection: match &self.info {
                Info::Folder { .. } => None,
                Info::Selection(parts) => Some(parts.everything(in_more)),
            },
            squeezed: false,
        }
    }

    /// Everything drawn.
    #[cfg(test)]
    pub(super) const fn everything(&self) -> RowLayout {
        self.at(Tools::All)
    }

    /// Everything that folds, folded.
    pub(super) const fn folded(&self) -> RowLayout {
        let row = self.at(Tools::TogglesFolded);
        RowLayout {
            selection: match &self.info {
                Info::Folder { .. } => None,
                Info::Selection(parts) => Some(parts.folded(row.in_more)),
            },
            ..row
        }
    }
}

/// How the pane row fits: the roomiest layout that leaves the path bar its share `path_bar`
/// ([`path_bar_width`]) out of the `room` the path bar, the info and the foldable view tools
/// share, or everything folded with the path bar squeezed when not even that does. The path
/// shown isn't an input: the layout is the same in every folder. A step that folds something the
/// row doesn't have is as wide as the one before it, so it is never the one taken.
pub(super) fn row_layout(room: f32, path_bar: f32, parts: &RowParts) -> RowLayout {
    let last = parts.at(Tools::TogglesFolded);
    let selection = match &parts.info {
        Info::Folder { .. } => None,
        Info::Selection(selection) => Some(selection.steps(last.in_more).skip(1)),
    };
    let selection = selection.into_iter().flatten().map(|selection| RowLayout {
        selection: Some(selection),
        ..last
    });
    Tools::ALL
        .into_iter()
        .map(|tools| parts.at(tools))
        .chain(selection)
        .find(|layout| parts.fits(layout, path_bar, room))
        .unwrap_or_else(|| RowLayout {
            squeezed: true,
            ..parts.folded()
        })
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use proptest::prelude::*;

    use super::*;

    /// One selected file in a pane as measured on the machine at 100 %: Open, Rename, Cut, Copy
    /// and Delete come to 156 px.
    fn measured() -> SelectionParts {
        SelectionParts {
            buttons: vec![28.; 5],
            labels: 0.,
            more: 26.,
            gap: 4.,
        }
    }

    /// The path bar's share in most tests below: a pane row 1230 px wide.
    const SHARE: f32 = 492.;

    /// A row with nothing to fold but the selection (no Sort, no view switcher).
    fn selection_only(parts: &SelectionParts) -> RowParts {
        RowParts {
            switcher: 30.,
            view: 30.,
            sort: 0.,
            toggles: 0.,
            more: 0.,
            info: Info::Selection(parts.clone()),
        }
    }

    /// The selection's layout in [`selection_only`]'s row, and whether the path bar is squeezed.
    fn selection_at(room: f32, share: f32, parts: &SelectionParts) -> (SelectionLayout, bool) {
        // The view button's 30 px come off the room first.
        let row = row_layout(room + 30., share, &selection_only(parts));
        (row.selection.expect("a selection"), row.squeezed)
    }

    const fn layout(hidden: usize) -> (SelectionLayout, bool) {
        let selection = SelectionLayout {
            labels: false,
            hidden,
            buttons: 5,
            tools: false,
        };
        (selection, false)
    }

    #[test]
    fn the_measured_selection_gives_way_in_steps() {
        let parts = measured();
        let at = |room: f32| selection_at(room, SHARE, &parts);
        assert!((parts.width(&layout(0).0) - 156.).abs() < 0.01);
        // Everything, down to 156 + the share.
        assert_eq!(at(1200.), layout(0));
        assert_eq!(at(648.), layout(0));
        // Then the buttons, one by one: Open, Rename, Cut, Copy, Delete. The first one only
        // trades for "⋯".
        assert_eq!(at(647.), layout(1));
        assert_eq!(at(646.), layout(1));
        assert_eq!(at(645.), layout(2));
        assert_eq!(at(614.), layout(2));
        assert_eq!(at(613.), layout(3));
        assert_eq!(at(582.), layout(3));
        assert_eq!(at(581.), layout(4));
        assert_eq!(at(550.), layout(4));
        // Only "⋯": the path bar still has its share.
        assert_eq!(at(549.), layout(5));
        assert_eq!(at(518.), layout(5));
        // Not even that: the path bar is squeezed.
        let squeezed = (layout(5).0, true);
        assert_eq!(at(517.), squeezed);
        assert_eq!(at(0.), squeezed);
    }

    /// #528: 0.10.1 folded every button anywhere between "● 1 ⋯" and everything fitting. Now
    /// most of the range keeps buttons, and with the summary out of the row more of them.
    #[test]
    fn a_moderately_narrow_pane_keeps_its_buttons() {
        let parts = measured();
        let at = |room: f32| selection_at(room, SHARE, &parts).0;
        assert_eq!(at(650.), layout(0).0);
        // Delete, Copy and Cut still there.
        let mid = at(620.);
        assert_eq!(mid, layout(2).0);
        assert!((2..5).all(|ix| mid.shows(ix)) && !mid.shows(0) && !mid.shows(1));
        assert!(mid.more());
    }

    /// Widths as the machine measured them are fractional, the row's slots whole pixels: every
    /// button (157.5, laid out as 158) next to a share of 492.107 needs a room of 651; at 650 the
    /// first button goes into "⋯" instead of leaving the path bar a hair short of its share.
    #[test]
    fn fractional_widths_leave_the_path_bar_its_share() {
        let parts = SelectionParts {
            buttons: vec![28.3; 5],
            ..measured()
        };
        let share = 492.107;
        let at = |room: f32| selection_at(room, share, &parts);
        assert!((parts.width(&layout(0).0) - 157.5).abs() < 0.001);
        assert_eq!(at(651.), layout(0));
        assert_eq!(at(650.), layout(1));
    }

    /// Split view: Copy to/Move to the other side lose their labels before any button goes.
    #[test]
    fn the_peer_labels_go_before_the_buttons() {
        let parts = SelectionParts {
            // Move to, Copy to (with the divider after the pair), Delete.
            buttons: vec![34., 47., 28.],
            labels: 120.,
            more: 26.,
            gap: 4.,
        };
        let at = |room: f32| selection_at(room, 200., &parts).0;
        // 109 + 120 + 2 gaps.
        let wide = at(200. + 237.);
        assert_eq!((wide.labels, wide.hidden), (true, 0));
        let icons = at(200. + 236.);
        assert_eq!((icons.labels, icons.hidden), (false, 0));
        assert_eq!(at(200. + 117.), icons);
        let one = at(200. + 116.);
        assert_eq!((one.hidden, one.more()), (1, true), "Move to goes first");
    }

    /// #474: the measured selection in a row with the view switcher (114 px, the view options
    /// button alone 42) and Sort (42 and its 4 px gap). The switcher gives way first, then Sort
    /// moves into the selection's "⋯", then the selection's own buttons.
    #[test]
    fn the_view_tools_give_way_before_the_selection() {
        let parts = RowParts {
            switcher: 114.,
            view: 42.,
            sort: 46.,
            toggles: 0.,
            more: 30.,
            info: Info::Selection(measured()),
        };
        let at = |room: f32| row_layout(room, SHARE, &parts);
        // 156 + 114 + 46 + 492.
        let all = at(808.);
        assert_eq!(all, parts.everything());
        assert!(all.switcher() && !all.sort_folded());
        // The switcher goes: 156 + 42 + 46 + 492.
        let compact = at(807.);
        assert!(!compact.switcher() && !compact.sort_folded());
        assert_eq!(compact.selection, Some(layout(0).0));
        assert_eq!(at(736.), compact);
        // Sort goes into the selection's "⋯" (26 and a gap): 186 + 42 + 492.
        let sort = at(735.);
        assert!(!sort.switcher() && sort.sort_folded() && !sort.tools_more());
        let selection = sort.selection.expect("a selection");
        assert_eq!(selection.hidden, 0);
        assert!(selection.more());
        assert_eq!(at(720.), sort);
        // Then the selection's buttons.
        let buttons = at(719.).selection.expect("a selection");
        assert_eq!(buttons.hidden, 1);
        // The path bar's share goes last, with everything folded.
        let last = at(100.);
        assert_eq!(
            last,
            RowLayout {
                squeezed: true,
                ..parts.folded()
            }
        );
    }

    /// #474: with nothing selected, the folder's buttons stay as they are; the switcher, then
    /// Sort give way, Sort into a "⋯" of the view tools' own.
    #[test]
    fn nothing_selected_folds_the_view_tools() {
        let parts = RowParts {
            switcher: 114.,
            view: 42.,
            sort: 46.,
            toggles: 0.,
            more: 30.,
            info: Info::Folder { rest: 150. },
        };
        let at = |room: f32| row_layout(room, SHARE, &parts);
        // 150 + 114 + 46 + 492.
        assert_eq!(at(802.), parts.everything());
        let compact = at(801.);
        assert!(!compact.switcher() && !compact.sort_folded() && compact.selection.is_none());
        // 150 + 42 + 46 + 492 = 730; with "⋯" for Sort: 150 + 42 + 30 + 492 = 714.
        assert_eq!(at(730.), compact);
        let sort = at(729.);
        assert!(sort.sort_folded() && sort.tools_more() && !sort.squeezed);
        assert_eq!(at(714.), sort);
        assert!(at(713.).squeezed);
        // While searching there is no Sort, and nothing to fold after the switcher.
        let searching = RowParts { sort: 0., ..parts };
        let at = |room: f32| row_layout(room, SHARE, &searching);
        assert!(!at(684.).squeezed && !at(684.).tools_more());
        assert!(at(683.).squeezed && !at(683.).tools_more());
    }

    /// #474: a row from the machine's log, with the share as wide as the path was then (532.6).
    /// A room of exactly the share, the info (in whole pixels) and the view tools fits.
    #[test]
    fn a_room_that_fits_exactly_keeps_the_share() {
        let tools = |info| RowParts {
            switcher: 114.,
            view: 42.,
            sort: 46.,
            toggles: 0.,
            more: 30.,
            info,
        };
        // 1251 px, nothing selected: 532.6 + 165 + 114 + 46.
        let parts = tools(Info::Folder { rest: 165. });
        let row = row_layout(858., 532.6, &parts);
        assert_eq!(row, parts.everything());
        assert!(!row.squeezed);
        assert!(!row_layout(857., 532.6, &parts).switcher());
        // Wider buttons selected: Sort in "⋯", the selection 396.08 wide (397 laid out), the view
        // button 42.
        let parts = tools(Info::Selection(SelectionParts {
            buttons: vec![70.08, 70., 70., 70., 70.],
            ..measured()
        }));
        let row = row_layout(972., 532.6, &parts);
        assert!(
            !row.squeezed && !row.switcher() && row.sort_folded(),
            "{row:?}"
        );
        let selection = row.selection.expect("a selection");
        assert_eq!(selection.hidden, 0);
        assert!((parts.widths(&row).0.ceil() - 397.).abs() < 0.01);
        let narrower = row_layout(971., 532.6, &parts).selection;
        assert_eq!(narrower.map(|s| s.hidden), Some(1));
    }

    /// #474: a split tab's last pane at about 1500 px, nothing selected, a share of 532.6. Token
    /// widths: the view options button 42, Sort 42 and a gap, "⋯" 26 and a gap, synchronized
    /// browsing and compare 28 each, 4 apart, and a gap; new folder 28. Sort goes first, then the
    /// toggles, and only then the share.
    #[test]
    fn a_split_pane_folds_its_toggles_before_the_share() {
        let parts = RowParts {
            switcher: 42.,
            view: 42.,
            sort: 46.,
            toggles: 64.,
            more: 30.,
            info: Info::Folder { rest: 28. },
        };
        let at = |room: f32| row_layout(room, 532.6, &parts);
        // 28 + 42 + 46 + 64 + 532.6 (no switcher in a split pane: the view button all along).
        assert_eq!(at(713.), parts.at(Tools::All));
        // Sort into "⋯": 28 + 42 + 64 + 30 + 532.6.
        assert_eq!(at(712.), parts.at(Tools::SortFolded));
        assert_eq!(at(697.), parts.at(Tools::SortFolded));
        // The toggles into "⋯": 28 + 42 + 30 + 532.6.
        assert_eq!(at(696.), parts.at(Tools::TogglesFolded));
        assert_eq!(at(633.), parts.at(Tools::TogglesFolded));
        assert!(at(633.).tools_more() && at(633.).selection.is_none());
        // Only now the share.
        let last = at(632.);
        assert!(last.squeezed && last.toggles_folded());
    }

    /// The path bar's share: 40 % of the pane row, between 240 and 520 px at 100 %, scaled with
    /// the UI.
    #[test]
    fn the_path_bar_takes_its_share_of_the_pane() {
        for (pane, scale, share) in [
            (1000., 1., 400.),
            (712., 1., 284.8),
            (400., 1., 240.),
            (2400., 1., 520.),
            (400., 1.5, 360.),
            (2400., 1.5, 780.),
        ] {
            let got = path_bar_width(pane, scale);
            assert!((got - share).abs() < 0.01, "{pane} at {scale}: {got}");
        }
    }

    /// #528, as reported at 100 % in a window about 960 px wide, the sidebar at its 248 px: the
    /// pane 712 px wide, of which the path bar, the info and the view tools share about 563 (Up,
    /// the padding, the divider and the preview and split toggles take the rest). One file
    /// selected in `D:\Transfer\Programs\Word\Macros`, whose path takes about 441 px whole.
    ///
    /// Before, the row had to leave the path all of that, and with the selection's summary in it
    /// every button went into "⋯". Now the path bar keeps its share of the pane (284.8), and with
    /// the summary in the status row every button fits beside it, Sort too.
    #[test]
    fn a_960_px_window_keeps_the_buttons_in_a_deep_folder() {
        let parts = RowParts {
            switcher: 114.,
            view: 42.,
            sort: 46.,
            toggles: 0.,
            more: 30.,
            info: Info::Selection(measured()),
        };
        let share = path_bar_width(712., 1.);
        let row = row_layout(563., share, &parts);
        assert!(
            !row.squeezed && !row.switcher() && !row.sort_folded(),
            "{row:?}"
        );
        let selection = row.selection.expect("a selection");
        assert_eq!(selection.hidden, 0, "every button: {selection:?}");
        // The rule before: the whole path's 441 px in place of the share leaves Delete alone.
        let before = row_layout(563., 441., &parts);
        assert!(
            !before.squeezed && before.selection.is_some_and(|s| s.hidden >= 4),
            "{before:?}"
        );
        // Nothing selected: everything shows (new folder, 28 px).
        let folder = RowParts {
            info: Info::Folder { rest: 28. },
            ..parts
        };
        assert_eq!(row_layout(563., share, &folder), folder.everything());
    }

    prop_compose! {
        /// Widths like the pane row's selection: buttons a few tokens wide.
        fn parts()(
            buttons in prop::collection::vec(16_f32..120., 1..=6),
            labels in prop_oneof![Just(0_f32), 20_f32..240.],
            more in 20_f32..32.,
            gap in 0_f32..8.,
        ) -> SelectionParts {
            SelectionParts { buttons, labels, more, gap }
        }
    }

    prop_compose! {
        /// Widths like the pane row's: a view switcher or none (split view), Sort or none
        /// (searching), the dual pane toggles or none, and the folder's buttons or a selection.
        /// Folding into "⋯" always saves room, as on screen (Sort is 46 px with its gap, the
        /// toggles 64, "⋯" 30).
        fn row()(
            view in 30_f32..50.,
            switcher in prop_oneof![Just(0_f32), 40_f32..120.],
            sort in prop_oneof![Just(0_f32), 40_f32..60.],
            toggles in prop_oneof![Just(0_f32), 40_f32..70.],
            more in 20_f32..34.,
            info in prop_oneof![
                (0_f32..200.).prop_map(|rest| Info::Folder { rest }),
                parts().prop_map(Info::Selection),
            ],
        ) -> RowParts {
            RowParts { switcher: view + switcher, view, sort, toggles, more, info }
        }
    }

    /// One step roomier than a selection's `layout`, if there is one.
    const fn roomier_selection(
        parts: &SelectionParts,
        layout: SelectionLayout,
    ) -> Option<SelectionLayout> {
        if layout.hidden > 0 {
            return Some(SelectionLayout {
                hidden: layout.hidden - 1,
                ..layout
            });
        }
        if parts.labels > 0. && !layout.labels {
            return Some(SelectionLayout {
                labels: true,
                ..layout
            });
        }
        None
    }

    /// The row's layout one step roomier than `layout`, if there is one.
    fn roomier(parts: &RowParts, layout: RowLayout) -> Option<RowLayout> {
        let base = RowLayout {
            squeezed: false,
            ..layout
        };
        if let (Info::Selection(selection), Some(at)) = (&parts.info, base.selection)
            && let Some(roomier) = roomier_selection(selection, at)
        {
            return Some(RowLayout {
                selection: Some(roomier),
                ..base
            });
        }
        // The view tools a step back, the selection all drawn.
        let at = Tools::ALL.iter().position(|t| *t == base.tools)?;
        at.checked_sub(1).map(|before| parts.at(Tools::ALL[before]))
    }

    /// Whether the selection in `layout` has given anything up.
    const fn selection_gave_way(parts: &RowParts, layout: &RowLayout) -> bool {
        match (&parts.info, layout.selection) {
            (Info::Selection(selection), Some(at)) => {
                at.hidden > 0 || (selection.labels > 0. && !at.labels)
            }
            _ => false,
        }
    }

    /// The path bar's room outside its crumbs, at 100 %: its line and padding, the leading and
    /// trailing › and the blank end (`Explorer::path_chrome`).
    const CHROME: f32 = 90.;
    /// The collapsed "…" with its ›.
    const MORE: f32 = 42.;

    /// The widths of a path's crumbs, each with the › before it, `depth` levels deep.
    fn crumbs(depth: Range<usize>) -> impl Strategy<Value = Vec<f32>> {
        prop::collection::vec(24_f32..200., depth)
    }

    /// The pane row as `Explorer::row_layout` and the path bar draw it for `room` in a pane row
    /// `pane` wide, with a path whose crumbs are `levels` wide: the layout, the path bar's box
    /// beside the rest, and the levels that collapse into "…" in that box.
    fn drawn(
        room: f32,
        pane: f32,
        parts: &RowParts,
        levels: &[f32],
    ) -> (RowLayout, f32, Option<Range<usize>>) {
        let layout = row_layout(room, path_bar_width(pane, 1.), parts);
        let (info, tools) = parts.widths(&layout);
        let slot = room - info.ceil() - tools.ceil();
        let widths: Vec<gpui::Pixels> = levels.iter().map(|w| gpui::px(*w)).collect();
        let hidden =
            super::super::layout::collapse_crumbs(&widths, gpui::px(slot - CHROME), gpui::px(MORE));
        (layout, slot, hidden)
    }

    proptest! {
        /// Room for the share and every button: nothing folds.
        #[test]
        fn everything_fits_untouched(
            parts in row(),
            share in 40_f32..900.,
            spare in 0_f32..400.,
        ) {
            let all = parts.everything();
            let (info, tools) = parts.widths(&all);
            let room = info.ceil() + tools.ceil() + share + spare;
            prop_assert_eq!(row_layout(room, share, &parts), all);
        }

        /// More room never folds anything more, drops the labels or squeezes the path bar.
        #[test]
        fn more_room_never_gives_way_more(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
            more_room in 0_f32..800.,
        ) {
            let narrow = row_layout(room, share, &parts);
            let wide = row_layout(room + more_room, share, &parts);
            prop_assert!(wide.tools <= narrow.tools, "{:?} vs {:?}", wide, narrow);
            prop_assert!(wide.squeezed <= narrow.squeezed, "{:?} vs {:?}", wide, narrow);
            if let (Some(w), Some(n)) = (wide.selection, narrow.selection) {
                prop_assert!(w.hidden <= n.hidden, "{:?} vs {:?}", wide, narrow);
                prop_assert!(w.labels >= n.labels, "{:?} vs {:?}", wide, narrow);
            }
        }

        /// #528: a wider pane never folds more either. Its room grows with it pixel for pixel
        /// (Up, the padding and the toggles that never fold stay as wide), the path bar's share by
        /// at most 0.4 px a pixel.
        #[test]
        fn a_wider_pane_never_folds_more(
            parts in row(),
            pane in 0_u16..2400,
            wider in 0_u16..800,
            fixed in 0_u16..300,
            scale in 1_f32..2.,
        ) {
            let at = |pane: u16| {
                let room = f32::from(pane.saturating_sub(fixed));
                row_layout(room, path_bar_width(f32::from(pane), scale), &parts)
            };
            let narrow = at(pane);
            let wide = at(pane + wider);
            prop_assert!(wide.tools <= narrow.tools, "{:?} vs {:?}", wide, narrow);
            prop_assert!(wide.squeezed <= narrow.squeezed, "{:?} vs {:?}", wide, narrow);
            if let (Some(w), Some(n)) = (wide.selection, narrow.selection) {
                prop_assert!(w.hidden <= n.hidden, "{:?} vs {:?}", wide, narrow);
                prop_assert!(w.labels >= n.labels, "{:?} vs {:?}", wide, narrow);
            }
        }

        /// #528: at a given width the row is the same in every folder, a deep one or a shallow
        /// one: the path only collapses levels in the box it gets beside the rest, which is never
        /// less than the share while anything is drawn there. The levels it keeps fit the box,
        /// unless not even "… › the current folder" does (that one is cut short instead).
        #[test]
        fn the_row_is_the_same_in_every_folder(
            parts in row(),
            pane in 200_f32..2400.,
            room in 0_u16..1600,
            shallow in crumbs(1..3),
            deep in crumbs(3..16),
        ) {
            let room = f32::from(room);
            let (layout, slot, kept_whole) = drawn(room, pane, &parts, &shallow);
            let (deep_layout, deep_slot, hidden) = drawn(room, pane, &parts, &deep);
            prop_assert_eq!(layout, deep_layout);
            prop_assert_eq!(slot.to_bits(), deep_slot.to_bits());
            let shallow_fits = shallow.iter().sum::<f32>() <= slot - CHROME;
            prop_assert!(
                kept_whole.is_none() || (shallow.len() == 2 && !shallow_fits),
                "a path that fits shows whole: {:?}", kept_whole
            );
            if !layout.squeezed {
                let share = path_bar_width(pane, 1.);
                // A hair under it from adding fractions up.
                prop_assert!(slot >= share - 0.001, "box {} for {}: {:?}", slot, share, layout);
            }
            let avail = slot - CHROME;
            let total: f32 = deep.iter().sum();
            match hidden {
                None => {
                    prop_assert!(total <= avail, "{} levels: {} in {}", deep.len(), total, avail);
                }
                Some(hidden) => {
                    let kept = total - deep[hidden.clone()].iter().sum::<f32>() + MORE;
                    let last_only = hidden == (0..deep.len() - 1);
                    prop_assert!(
                        kept <= avail + 0.01 || last_only,
                        "{:?} of {} levels: {} in {}", hidden, deep.len(), kept, avail
                    );
                }
            }
        }

        /// While anything that folds is still drawn, the path bar keeps its share: squeezed, the
        /// switcher is gone, Sort and the toggles are in "⋯", and the selection is "⋯" alone.
        #[test]
        fn the_share_goes_last(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
        ) {
            let layout = row_layout(room, share, &parts);
            if layout.squeezed {
                prop_assert_eq!(layout.tools, Tools::TogglesFolded);
                prop_assert_eq!(layout.tools_folded(), parts.sort > 0. || parts.toggles > 0.);
                if let Some(selection) = layout.selection {
                    prop_assert!(selection.folded(), "{:?}", layout);
                    prop_assert!(!selection.labels);
                }
            }
        }

        /// Folding follows the order strictly: the switcher, Sort, the toggles, then the
        /// selection's labels and buttons.
        #[test]
        fn folding_follows_the_order(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
        ) {
            let layout = row_layout(room, share, &parts);
            // The view tools' own order is the order of [`Tools`]: a step keeps the ones before
            // it. What "⋯" holds of them is what the row has of the steps taken.
            let held = (layout.sort_folded() && parts.sort > 0.)
                || (layout.toggles_folded() && parts.toggles > 0.);
            prop_assert_eq!(layout.tools_folded(), held);
            if selection_gave_way(&parts, &layout) {
                prop_assert_eq!(layout.tools, Tools::TogglesFolded);
            }
            if let Some(selection) = layout.selection {
                prop_assert_eq!(selection.tools, layout.tools_folded());
                let n = selection.buttons;
                for hidden in (0..n).filter(|&ix| !selection.shows(ix)) {
                    prop_assert!((0..hidden).all(|less| !selection.shows(less)), "{:?}", layout);
                }
            }
        }

        /// "⋯" shows exactly when something is in it: Sort, the toggles, or some of the
        /// selection's buttons; once, with the selection's if there is one. The labels go before
        /// any button.
        #[test]
        fn more_shows_with_what_is_in_it(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
        ) {
            let layout = row_layout(room, share, &parts);
            if let Some(selection) = layout.selection {
                let hidden = (0..selection.buttons).filter(|&ix| !selection.shows(ix)).count();
                prop_assert_eq!(selection.more(), hidden > 0 || layout.tools_folded());
                prop_assert!(!layout.tools_more());
                prop_assert_eq!(!selection.folded(), hidden < selection.buttons);
                if hidden > 0 {
                    prop_assert!(!selection.labels);
                }
            } else {
                prop_assert_eq!(layout.tools_more(), layout.tools_folded());
            }
        }

        /// Nothing overflows: the layout fits whenever one does (everything folded is the
        /// narrowest); when none does it is everything folded with the path bar squeezed.
        #[test]
        fn the_layout_fits_the_room(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
        ) {
            let layout = row_layout(room, share, &parts);
            // Folding adds the "more" button, so with no sort or toggles to fold it isn't the
            // narrowest: what is chosen may fit where everything folded doesn't.
            if parts.fits(&parts.folded(), share, room) || parts.fits(&layout, share, room) {
                prop_assert!(!layout.squeezed, "{:?}", layout);
                prop_assert!(parts.fits(&layout, share, room), "{:?}", layout);
            } else {
                prop_assert_eq!(layout, RowLayout { squeezed: true, ..parts.folded() });
            }
        }

        /// The path bar is squeezed exactly when the row can't leave it its share even with
        /// everything else folded, and a room that holds the layout exactly isn't squeezed.
        #[test]
        fn squeezed_exactly_when_nothing_fits(
            parts in row(),
            share in 40_f32..900.,
            room in 0_u16..1600,
        ) {
            let room = f32::from(room);
            let layout = row_layout(room, share, &parts);
            prop_assert_eq!(layout.squeezed, !parts.fits(&parts.folded(), share, room));
            if !layout.squeezed {
                let (info, tools) = parts.widths(&layout);
                let exact = info.ceil() + tools.ceil() + share;
                prop_assert!(!row_layout(exact, share, &parts).squeezed);
            }
        }

        /// Laid out in whole pixels, the info and the view tools take up to their widths rounded
        /// up out of a whole-pixel room, and whatever is left holds the share unless squeezed.
        #[test]
        fn the_path_bar_keeps_its_share_in_whole_pixels(
            parts in row(),
            share in 40_f32..900.,
            room in 0_u16..1600,
        ) {
            let room = f32::from(room);
            let layout = row_layout(room, share, &parts);
            if !layout.squeezed {
                let (info, tools) = parts.widths(&layout);
                let slot = room - info.ceil() - tools.ceil();
                // A hair under it from adding fractions up.
                prop_assert!(slot >= share - 0.001, "slot {} for {}: {:?}", slot, share, layout);
            }
        }

        /// Nothing gives way that doesn't have to: one step roomier wouldn't fit.
        #[test]
        fn nothing_gives_way_needlessly(
            parts in row(),
            share in 40_f32..900.,
            room in 0_f32..1600.,
        ) {
            let layout = row_layout(room, share, &parts);
            if let Some(roomier) = roomier(&parts, layout) {
                prop_assert!(!parts.fits(&roomier, share, room), "{:?} fits", roomier);
            }
        }
    }
}
