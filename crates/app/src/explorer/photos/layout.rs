// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The photo wall's masonry (#289), without GPUI: where each picture goes, which are on screen,
//! which the marquee reaches and where the arrow keys go. Plain `f32` logical pixels, so it can be
//! tested without a window.
//!
//! The pictures go into the columns from left to right, over and over, each as wide as its column
//! and as tall as its own shape asks: nothing is cropped, and since every height comes from the
//! shape alone, laying out never waits for a picture. A column that is well ahead of the shortest
//! one sits a turn out ([`SLACK`]), so the columns stay about even and the list's order still reads
//! from left to right (#1545). CSS masonry (grid lanes) does the same with its `flow-tolerance`;
//! always taking the shortest column puts the next picture now here, now there. The columns fill
//! the width exactly (their count from the size asked for).

/// How far a column may be ahead of the shortest one and still take its turn, in column widths.
/// An upright picture beside a landscape one is within it; a phone's screenshot isn't.
const SLACK: f32 = 0.75;

/// Shapes past these are drawn letterboxed in a tile of this shape, so a panorama doesn't become a
/// sliver and a tall strip doesn't fill the screen.
pub(crate) const MIN_ASPECT: f32 = 1. / 3.;
pub(crate) const MAX_ASPECT: f32 = 3.;

/// A picture's place, in the wall's own coordinates (the top of the list is 0).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Cell {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

impl Cell {
    pub(crate) fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub(crate) fn right(&self) -> f32 {
        self.x + self.w
    }

    fn center_x(&self) -> f32 {
        self.x + self.w / 2.
    }

    fn center_y(&self) -> f32 {
        self.y + self.h / 2.
    }
}

/// What the wall is laid out in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    /// The list's width.
    pub(crate) width: f32,
    /// The column width asked for; the columns come out this wide or a little wider.
    pub(crate) column: f32,
    /// Space between pictures, across and down.
    pub(crate) gap: f32,
    /// Space before the first picture at the top, and after the last at the bottom.
    pub(crate) top: f32,
    pub(crate) bottom: f32,
    /// Space at the left and right ends.
    pub(crate) side: f32,
}

/// The wall as laid out: each item's cell, in list order, and each column's items top down.
#[derive(Debug, Default)]
pub(crate) struct Wall {
    pub(crate) col_w: f32,
    pub(crate) cells: Vec<Cell>,
    columns: Vec<Vec<u32>>,
    /// Which column each item is in.
    column_of: Vec<u32>,
    /// From the top of the list to below the last picture, the bottom space included.
    pub(crate) height: f32,
}

/// Up or down the wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vertical {
    Up,
    Down,
}

/// The shape a picture is drawn in: its own (width over height), kept between [`MIN_ASPECT`] and
/// [`MAX_ASPECT`]; `fallback` when it isn't known (yet).
pub(crate) fn tile_aspect(aspect: Option<f32>, fallback: f32) -> f32 {
    let aspect = aspect
        .filter(|a| a.is_finite() && *a > 0.)
        .unwrap_or(fallback);
    aspect.clamp(MIN_ASPECT, MAX_ASPECT)
}

/// How many columns `frame` takes, and how wide each is.
fn columns_in(frame: &Frame) -> (usize, f32) {
    let usable = (frame.width - 2. * frame.side).max(1.);
    let column = frame.column.max(1.);
    // As many columns as fit at the width asked for; they then share what is left.
    let cols = (((usable + frame.gap) / (column + frame.gap)).floor() as usize).max(1);
    let col_w = ((usable - frame.gap * (cols - 1) as f32) / cols as f32).max(1.);
    (cols, col_w)
}

/// Where an item of a new list goes when the wall is laid out again in place ([`rearrange`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// It was item `.0` of the last list: it keeps its column and its turn in it.
    Was(usize),
    /// It comes back where it was before it went (an undone delete): in column `column`, under
    /// item `under` of the new list, or at the top.
    Back { column: usize, under: Option<usize> },
    /// It is new.
    New,
}

/// The wall `old` laid out again for a list that changed a little (`places`, one per item of the
/// new list): every picture that stays keeps its column, so only the columns that lost or gained
/// one move, but for the ones at the wall's end, which are laid out again to leave no holes there
/// ([`lift_end`]). A new picture goes to the highest place among the ones before it, in one column
/// ([`place_new`]); from `end` on (past the last picture that stays; what stays after it isn't a
/// picture), they go on from the last one as [`masonry`] does. `None` when `frame` doesn't take the
/// same columns.
pub(crate) fn rearrange(
    old: &Wall,
    places: &[Place],
    aspects: &[f32],
    frame: &Frame,
    end: usize,
) -> Option<Wall> {
    let (cols, col_w) = columns_in(frame);
    if cols != old.columns.len() || places.len() != aspects.len() {
        return None;
    }
    let mut old_to_new = vec![None; old.len()];
    for (n, place) in places.iter().enumerate() {
        if let Place::Was(o) = *place {
            *old_to_new.get_mut(o)? = Some(n as u32);
        }
    }
    let mut columns: Vec<Vec<u32>> = old
        .columns
        .iter()
        .map(|c| c.iter().filter_map(|&o| old_to_new[o as usize]).collect())
        .collect();
    let mut column_of: Vec<Option<u32>> = vec![None; places.len()];
    for (c, column) in columns.iter().enumerate() {
        for &n in column {
            column_of[n as usize] = Some(c as u32);
        }
    }
    let insert = |columns: &mut Vec<Vec<u32>>,
                  column_of: &mut Vec<Option<u32>>,
                  n: usize,
                  c: usize,
                  at: usize| {
        columns[c].insert(at, n as u32);
        column_of[n] = Some(c as u32);
    };
    let height_of = |n: usize| (col_w / aspects[n].max(MIN_ASPECT)).max(1.);
    let rule = (end, frame, &height_of as &dyn Fn(usize) -> f32);
    let mut appended = Vec::new();
    for (n, place) in places.iter().enumerate() {
        match *place {
            Place::Was(_) => {}
            Place::Back { column, under } => {
                let at = match under {
                    None => Some(0),
                    Some(u) => columns
                        .get(column)
                        .and_then(|c| c.iter().position(|&i| i as usize == u))
                        .map(|p| p + 1),
                };
                match at {
                    Some(at) if column < cols => {
                        insert(&mut columns, &mut column_of, n, column, at);
                    }
                    _ => place_new(&mut columns, &mut column_of, n, rule, &mut appended),
                }
            }
            Place::New => place_new(&mut columns, &mut column_of, n, rule, &mut appended),
        }
    }
    // Only where pictures went, or came among the others, can a column end out of line. New ones
    // at the end keep the columns even by themselves, and a header read that gave a picture its
    // shape moves none to another column.
    let stayed = places.iter().filter(|p| matches!(p, Place::Was(_)));
    let went = stayed.count() < old.len();
    let came_among = places.iter().take(end).any(|p| !matches!(p, Place::Was(_)));
    let fill = if went || came_among {
        lift_end(&mut columns, &mut appended, frame, &height_of);
        Fill::Shortest
    } else {
        Fill::InTurn
    };
    Some(stack(columns, &appended, fill, aspects, frame, col_w))
}

/// The wall `old` of the same items, whose shapes are being read, with any more after them: the
/// first `keep` stay in their columns (they have been looked at), the others are laid out as
/// [`masonry`] would go on from there. With nothing kept it is what [`masonry`] gives, so a folder looks the same whether its
/// shapes were known from the start or came in one by one. `None` when `frame` doesn't take the
/// same columns.
pub(crate) fn settle(old: &Wall, keep: usize, aspects: &[f32], frame: &Frame) -> Option<Wall> {
    let (cols, col_w) = columns_in(frame);
    if cols != old.columns.len() || old.len() > aspects.len() {
        return None;
    }
    let keep = keep.min(old.len());
    let columns = old
        .columns
        .iter()
        .map(|c| c.iter().copied().filter(|&n| (n as usize) < keep).collect())
        .collect();
    let rest: Vec<usize> = (keep..aspects.len()).collect();
    Some(stack(columns, &rest, Fill::InTurn, aspects, frame, col_w))
}

/// Takes the items that start below the end of the shortest column off `columns`, into `appended`
/// in list order, for the shortest columns. Where a picture went, its column ends higher than the
/// others, and one that came pushes its column's last down alone: both left holes at the wall's
/// end (#1148).
fn lift_end(
    columns: &mut [Vec<u32>],
    appended: &mut Vec<usize>,
    frame: &Frame,
    height_of: &dyn Fn(usize) -> f32,
) {
    let next_top = |column: &[u32]| {
        column
            .iter()
            .fold(frame.top, |y, &n| y + height_of(n as usize) + frame.gap)
    };
    let shortest = columns
        .iter()
        .map(|c| next_top(c))
        .fold(f32::INFINITY, f32::min);
    for column in columns {
        let mut y = next_top(column);
        while let Some(&last) = column.last() {
            y -= height_of(last as usize) + frame.gap;
            // Half a pixel for the sums' rounding.
            if y + 0.5 < shortest {
                break;
            }
            column.pop();
            appended.push(last as usize);
        }
    }
    appended.sort_unstable();
}

/// A new item `n` among the others: in each column, the place after the last item there that comes
/// before `n` in the list; it goes into the column where that place is highest, under that item,
/// and only that column moves down. Many new ones in a row spread over the columns. From `end` on,
/// they are saved in `appended`.
fn place_new(
    columns: &mut [Vec<u32>],
    column_of: &mut [Option<u32>],
    n: usize,
    (end, frame, height_of): (usize, &Frame, &dyn Fn(usize) -> f32),
    appended: &mut Vec<usize>,
) {
    if n >= end {
        appended.push(n);
        return;
    }
    let mut best: Option<(f32, usize, usize)> = None;
    for (c, column) in columns.iter().enumerate() {
        let (mut y, mut at, mut acc) = (frame.top, 0, frame.top);
        for (i, &k) in column.iter().enumerate() {
            acc += height_of(k as usize) + frame.gap;
            if (k as usize) < n {
                (y, at) = (acc, i + 1);
            }
        }
        if best.is_none_or(|(b, ..)| y < b) {
            best = Some((y, c, at));
        }
    }
    let Some((_, c, at)) = best else {
        appended.push(n);
        return;
    };
    columns[c].insert(at, n as u32);
    column_of[n] = Some(c as u32);
}

/// Which column the items at the wall's end go into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fill {
    /// The next one to the right, as [`masonry`] goes on from the item before them.
    InTurn,
    /// The shortest one, the leftmost of equal ones: evens out columns that pictures went from or
    /// came into.
    Shortest,
}

/// The column after `last` (from the first one when there is none) that isn't more than `slack`
/// ahead of the shortest.
fn next_column(heights: &[f32], last: Option<usize>, slack: f32) -> usize {
    let cols = heights.len();
    let most = heights.iter().copied().fold(f32::INFINITY, f32::min) + slack;
    let first = last.map_or(0, |c| c + 1);
    (0..cols)
        .map(|i| (first + i) % cols)
        .find(|&c| heights[c] <= most)
        .unwrap_or(0)
}

/// The wall for items in `columns` (top down), then `appended` (in list order) as `fill` says.
fn stack(
    mut columns: Vec<Vec<u32>>,
    appended: &[usize],
    fill: Fill,
    aspects: &[f32],
    frame: &Frame,
    col_w: f32,
) -> Wall {
    let height_of = |n: usize| (col_w / aspects[n].max(MIN_ASPECT)).max(1.);
    let mut heights: Vec<f32> = columns
        .iter()
        .map(|c| {
            c.iter()
                .fold(frame.top, |y, &n| y + height_of(n as usize) + frame.gap)
        })
        .collect();
    // The column of the item right before them.
    let mut last = appended.first().and_then(|&first| {
        let before = |c: &Vec<u32>| c.iter().copied().filter(|&n| (n as usize) < first).max();
        (0..columns.len())
            .filter_map(|c| Some((before(&columns[c])?, c)))
            .max()
            .map(|(_, c)| c)
    });
    for &n in appended {
        let c = match fill {
            Fill::InTurn => next_column(&heights, last, SLACK * col_w),
            Fill::Shortest => heights
                .iter()
                .enumerate()
                .fold(0, |best, (c, h)| if *h < heights[best] { c } else { best }),
        };
        last = Some(c);
        columns[c].push(n as u32);
        heights[c] += height_of(n) + frame.gap;
    }
    let mut cells = vec![Cell::default(); aspects.len()];
    let mut column_of = vec![0; aspects.len()];
    for (c, column) in columns.iter().enumerate() {
        let mut y = frame.top;
        for &n in column {
            let h = height_of(n as usize);
            cells[n as usize] = Cell {
                x: frame.side + c as f32 * (col_w + frame.gap),
                y,
                w: col_w,
                h,
            };
            column_of[n as usize] = c as u32;
            y += h + frame.gap;
        }
    }
    let tallest = heights.iter().copied().fold(frame.top, f32::max);
    let height = if aspects.is_empty() {
        frame.top + frame.bottom
    } else {
        tallest - frame.gap + frame.bottom
    };
    Wall {
        col_w,
        cells,
        columns,
        column_of,
        height,
    }
}

/// Lays out items of these shapes (width over height, each already a [`tile_aspect`]).
pub(crate) fn masonry(aspects: &[f32], frame: &Frame) -> Wall {
    let (cols, col_w) = columns_in(frame);
    let all: Vec<usize> = (0..aspects.len()).collect();
    let columns = vec![Vec::new(); cols];
    stack(columns, &all, Fill::InTurn, aspects, frame, col_w)
}

impl Wall {
    #[cfg(test)]
    pub(crate) fn cols(&self) -> usize {
        self.columns.len()
    }

    pub(crate) fn len(&self) -> usize {
        self.cells.len()
    }

    /// Item `ix`'s column, and the item over it there (`None` at the top).
    pub(crate) fn slot(&self, ix: usize) -> Option<(usize, Option<usize>)> {
        let c = *self.column_of.get(ix)? as usize;
        let column = &self.columns[c];
        let at = column.iter().position(|&i| i as usize == ix)?;
        Some((c, at.checked_sub(1).map(|a| column[a] as usize)))
    }

    /// The items with any part between `top` and `bottom`, in list order.
    pub(crate) fn visible(&self, top: f32, bottom: f32) -> Vec<usize> {
        let mut out = Vec::new();
        for column in &self.columns {
            let start = column.partition_point(|&i| self.cells[i as usize].bottom() < top);
            out.extend(
                column[start..]
                    .iter()
                    .map(|&i| i as usize)
                    .take_while(|&i| self.cells[i].y <= bottom),
            );
        }
        out.sort_unstable();
        out
    }

    /// The items a marquee from `(x0, y0)` to `(x1, y1)` reaches into, in list order.
    pub(crate) fn in_box(&self, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) -> Vec<usize> {
        let (left, right) = (x0.min(x1), x0.max(x1));
        let mut hits = self.visible(y0.min(y1), y0.max(y1));
        hits.retain(|&i| {
            let cell = self.cells[i];
            cell.x <= right && cell.right() >= left
        });
        hits
    }

    /// The first item (in list order) of those crossing the line `y`, or the first below it: what
    /// the top of the screen shows.
    pub(crate) fn first_at(&self, y: f32) -> Option<usize> {
        self.columns
            .iter()
            .filter_map(|column| {
                let at = column.partition_point(|&i| self.cells[i as usize].bottom() < y);
                column.get(at).map(|&i| i as usize)
            })
            .min()
    }

    /// Up or Down from `from`: the next picture in its column, or where its column has none, the
    /// nearest one that way, by distance with the sideways part counted double (so a picture
    /// straight under wins over one diagonally closer). `None` at the top or the bottom.
    pub(crate) fn step(&self, from: usize, way: Vertical) -> Option<usize> {
        let here = *self.cells.get(from)?;
        let column = &self.columns[*self.column_of.get(from)? as usize];
        let at = column.iter().position(|&i| i as usize == from)?;
        let next = match way {
            Vertical::Up => at.checked_sub(1).and_then(|a| column.get(a)),
            Vertical::Down => column.get(at + 1),
        };
        if let Some(&next) = next {
            return Some(next as usize);
        }
        let slack = 0.5;
        self.cells
            .iter()
            .enumerate()
            .filter(|&(i, cell)| {
                i != from
                    && match way {
                        Vertical::Up => cell.bottom() <= here.y + slack,
                        Vertical::Down => cell.y >= here.bottom() - slack,
                    }
            })
            .map(|(i, cell)| {
                let dy = match way {
                    Vertical::Up => here.y - cell.bottom(),
                    Vertical::Down => cell.y - here.bottom(),
                };
                let dx = (cell.center_x() - here.center_x()).abs();
                (dy.max(0.) + 2. * dx, i)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, i)| i)
    }

    /// Page Up or Down from `from`, `by` down (negative: up): the picture in the same column at
    /// that height, or the column's last or first one past its end.
    pub(crate) fn page(&self, from: usize, by: f32) -> usize {
        let (Some(here), Some(&c)) = (self.cells.get(from), self.column_of.get(from)) else {
            return from;
        };
        let column = &self.columns[c as usize];
        let target = here.center_y() + by;
        let at = column.partition_point(|&i| self.cells[i as usize].bottom() < target);
        column
            .get(at.min(column.len().saturating_sub(1)))
            .map_or(from, |&i| i as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`rearrange`] with the end after the last item that stays.
    fn rearranged(old: &Wall, places: &[Place], aspects: &[f32], frame: &Frame) -> Option<Wall> {
        let end = places
            .iter()
            .rposition(|p| matches!(p, Place::Was(_)))
            .map_or(0, |k| k + 1);
        rearrange(old, places, aspects, frame, end)
    }

    fn frame(width: f32, column: f32) -> Frame {
        Frame {
            width,
            column,
            gap: 4.,
            top: 0.,
            bottom: 0.,
            side: 0.,
        }
    }

    /// The pictures go into the columns from left to right, over and over; only a column well ahead
    /// of the shortest is passed over (#1545).
    #[test]
    fn pictures_run_from_left_to_right() {
        let f = frame(412., 100.);
        // Landscape and portrait by turns: the shortest column would be another one each time.
        let shapes: Vec<f32> = (0..40).map(|i| [1.5, 0.75, 1.4, 0.5, 0.8][i % 5]).collect();
        let wall = masonry(&shapes, &f);
        let mut passed = 0;
        for pair in wall.column_of.windows(2) {
            let step = (pair[1] + 4 - pair[0]) % 4;
            assert!((1..4).contains(&step), "{:?}", wall.column_of);
            passed += step - 1;
        }
        assert!(passed > 0 && passed < 10, "{:?}", wall.column_of);
        // And the columns stay about even.
        let ends: Vec<f32> = wall
            .columns
            .iter()
            .map(|c| wall.cells[*c.last().unwrap() as usize].bottom())
            .collect();
        let most = ends.iter().copied().fold(0., f32::max);
        let least = ends.iter().copied().fold(f32::INFINITY, f32::min);
        assert!(most - least < 2.2 * wall.col_w, "{ends:?}");
    }

    /// A folder opened before its shapes are read ends up as one whose shapes were known, however
    /// the shapes come in; what was looked at meanwhile keeps its column.
    #[test]
    fn shapes_read_later_give_the_same_wall() {
        let f = frame(412., 100.);
        let shapes: Vec<f32> = (0..40).map(|i| [0.5, 1.5, 0.75, 2., 1.][i % 5]).collect();
        let fresh = masonry(&shapes, &f);
        let mut known = [4. / 3.; 40];
        let start = masonry(&known, &f);
        let mut wall = masonry(&known, &f);
        for batch in 0..4 {
            known[batch * 10..][..10].copy_from_slice(&shapes[batch * 10..][..10]);
            wall = settle(&wall, 0, &known, &f).expect("same columns");
        }
        assert_eq!(cells_of(&wall), cells_of(&fresh));
        assert_ne!(cells_of(&wall), cells_of(&start));

        let seen = settle(&start, 12, &shapes, &f).expect("same columns");
        assert_eq!(seen.column_of[..12], start.column_of[..12]);
        assert!(settle(&start, 0, &shapes, &frame(308., 100.)).is_none());
    }

    /// Each picture keeps its shape, and the columns fill the width: 4 columns of 100 at 412 wide
    /// with 4 px gaps.
    #[test]
    fn pictures_keep_their_own_shape() {
        // Portrait, landscape, square, landscape, then one more.
        let wall = masonry(&[0.5, 2., 1., 2., 1.], &frame(412., 100.));
        assert_eq!(wall.cols(), 4);
        assert!((wall.col_w - 100.).abs() < 0.01);
        let at = |i: usize| (wall.cells[i].x, wall.cells[i].y, wall.cells[i].h);
        assert_eq!(at(0), (0., 0., 200.));
        assert_eq!(at(1), (104., 0., 50.));
        assert_eq!(at(2), (208., 0., 100.));
        assert_eq!(at(3), (312., 0., 50.));
        // The first column is well ahead: the second takes the next one.
        assert_eq!(at(4), (104., 54., 100.));
        assert_eq!(wall.height, 200.);
    }

    /// A narrow list still gets one column, as wide as it is; columns get wider rather than leave
    /// a gap at the end.
    #[test]
    fn the_columns_fill_the_width() {
        let one = masonry(&[1.], &frame(80., 200.));
        assert_eq!((one.cols(), one.col_w), (1, 80.));
        let wide = masonry(&[1.; 3], &frame(500., 160.));
        assert_eq!(wide.cols(), 3);
        let used = wide.col_w * 3. + 4. * 2.;
        assert!((used - 500.).abs() < 0.01);
        assert!(wide.col_w >= 160.);
        let empty = masonry(&[], &frame(500., 160.));
        assert_eq!((empty.len(), empty.height), (0, 0.));
    }

    #[test]
    fn shapes_are_kept_within_bounds() {
        assert_eq!(tile_aspect(Some(10.), 1.), MAX_ASPECT);
        assert_eq!(tile_aspect(Some(0.01), 1.), MIN_ASPECT);
        assert_eq!(tile_aspect(None, 4. / 3.), 4. / 3.);
        assert_eq!(tile_aspect(Some(f32::NAN), 1.5), 1.5);
        assert_eq!(tile_aspect(Some(1.5), 1.), 1.5);
    }

    /// Only the pictures crossing the band are drawn; the marquee takes those it reaches.
    #[test]
    fn visible_pictures_and_the_marquee() {
        let wall = masonry(&[1.; 12], &frame(308., 100.));
        // 3 columns of 100 at 0, 104 and 208; 4 rows of 100 with 4 px gaps: at 0, 104, 208, 312.
        assert_eq!(wall.visible(110., 200.), vec![3, 4, 5]);
        assert_eq!(wall.visible(0., 1000.).len(), 12);
        assert_eq!(wall.visible(500., 600.), Vec::<usize>::new());
        // A box from the middle of the first picture to the gap after the second row's second.
        assert_eq!(wall.in_box((50., 50.), (205., 150.)), vec![0, 1, 3, 4]);
        assert_eq!(wall.first_at(150.), Some(3));
        assert_eq!(wall.first_at(102.), Some(3), "in the gap: the row below");
    }

    /// Shapes for the in-place tests: mixed, so the columns end at different heights.
    const MIXED: [f32; 12] = [1., 0.75, 1.5, 1., 2., 0.75, 1., 1.5, 0.75, 1., 2., 1.];

    /// The columns (as lists of items, top down) and every cell, for comparing walls.
    fn cells_of(wall: &Wall) -> Vec<(usize, f32, f32)> {
        wall.cells
            .iter()
            .enumerate()
            .map(|(i, c)| (wall.column_of[i] as usize, c.x, c.y))
            .collect()
    }

    /// A picture gone: the ones under it in its column move up, every other column stays put, but
    /// for the wall's last pictures, which take the places left at the end (#1148).
    #[test]
    fn a_picture_gone_moves_only_its_column() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let gone = 4;
        let (column, _) = old.slot(gone).expect("laid out");
        let places: Vec<Place> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(Place::Was)
            .collect();
        let aspects: Vec<f32> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(|o| MIXED[o])
            .collect();
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        for (n, place) in places.iter().enumerate() {
            let Place::Was(o) = *place else {
                unreachable!()
            };
            let (was, now) = (old.cells[o], new.cells[n]);
            // The last one of each other column: the first of them goes where one went.
            if o == 9 || o == 11 {
                if o == 9 {
                    assert_eq!(new.column_of[n] as usize, column, "where one went");
                }
                assert!(now.bottom() < was.bottom(), "the wall ends higher");
                continue;
            }
            assert_eq!(new.column_of[n], old.column_of[o], "{o} keeps its column");
            if old.column_of[o] as usize != column || was.y < old.cells[gone].y {
                assert_eq!(was, now, "{o} doesn't move");
            } else {
                assert!(now.y < was.y, "{o} under it moves up");
            }
        }
        // A full layout of the same list would have moved pictures in other columns.
        let fresh = masonry(&aspects, &f);
        assert_ne!(cells_of(&fresh), cells_of(&new));
    }

    /// #1148: pictures of one shape deleted in the middle, then one added, leave no holes at the
    /// wall's end: its last row fills from the left, and every row above is full.
    #[test]
    fn the_last_row_has_no_holes_after_pictures_go_and_come() {
        let f = frame(620., 100.);
        let row_ends = |wall: &Wall| {
            let cols = wall.cols();
            for (c, column) in wall.columns.iter().enumerate() {
                let full = wall.len() / cols + usize::from(c < wall.len() % cols);
                assert_eq!(column.len(), full, "column {c} of {:?}", wall.columns);
            }
        };
        let old = masonry(&[1.6; 18], &f);
        assert_eq!(old.cols(), 6);
        let gone = [4, 5, 6, 13];
        let kept: Vec<Place> = (0..18)
            .filter(|o| !gone.contains(o))
            .map(Place::Was)
            .collect();
        let fewer = rearranged(&old, &kept, &[1.6; 14], &f).expect("same columns");
        row_ends(&fewer);
        let mut places: Vec<Place> = (0..14).map(Place::Was).collect();
        places.insert(3, Place::New);
        let more = rearranged(&fewer, &places, &[1.6; 15], &f).expect("same columns");
        row_ends(&more);
        // Nothing above the end moved to another column.
        for (o, column) in fewer.column_of.iter().enumerate().take(6) {
            let n = if o < 3 { o } else { o + 1 };
            assert_eq!(*column, more.column_of[n]);
        }
    }

    /// New pictures past the end go where a fresh layout would put them; one in the middle goes to
    /// the highest place under the ones before it. Nothing else moves.
    #[test]
    fn new_pictures_go_under_the_one_before_or_at_the_end() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        // Two more at the end.
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        places.extend([Place::New, Place::New]);
        let mut aspects = MIXED.to_vec();
        aspects.extend([1., 1.]);
        let appended = rearranged(&old, &places, &aspects, &f).expect("same columns");
        assert_eq!(cells_of(&appended), cells_of(&masonry(&aspects, &f)));

        // One between 5 and 6.
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        places.insert(6, Place::New);
        let mut aspects = MIXED.to_vec();
        aspects.insert(6, 1.);
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        // Of 3, 4 and 5, 4 ends highest: it goes there, where 7 was, which is now right under it.
        let (column, over) = new.slot(6).expect("placed");
        assert_eq!(over, Some(4));
        assert_eq!(
            (new.cells[6].x, new.cells[6].y),
            (old.cells[7].x, old.cells[7].y)
        );
        assert_eq!(new.slot(8), Some((column, Some(6))), "the old 7 under it");
        for (n, place) in places.iter().enumerate() {
            if let Place::Was(o) = *place
                && old.column_of[o] as usize != column
            {
                assert_eq!(old.cells[o], new.cells[n], "{o} in another column stays");
            }
        }
    }

    /// Many new pictures in the middle at once (a big copy) spread over the columns, as a fresh
    /// layout of what is before them would place them, instead of piling up in one column.
    #[test]
    fn many_new_pictures_in_the_middle_spread_over_the_columns() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let mut places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        let mut aspects = MIXED.to_vec();
        for _ in 0..9 {
            places.insert(3, Place::New);
            aspects.insert(3, 1.);
        }
        let new = rearranged(&old, &places, &aspects, &f).expect("same columns");
        let columns: std::collections::HashSet<u32> = (3..12).map(|n| new.column_of[n]).collect();
        assert_eq!(columns.len(), 3, "in every column");
        // The first three stay where they were.
        for n in 0..3 {
            assert_eq!(old.cells[n], new.cells[n]);
        }
    }

    /// A delete undone when the wall from before it is no longer kept: the picture comes back to
    /// its own place, and all but the wall's last ones are where they were.
    #[test]
    fn a_picture_put_back_returns_to_its_place() {
        let f = frame(308., 100.);
        let old = masonry(&MIXED, &f);
        let gone = 7;
        let (column, over) = old.slot(gone).expect("laid out");
        let without: Vec<Place> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(Place::Was)
            .collect();
        let aspects: Vec<f32> = (0..MIXED.len())
            .filter(|&o| o != gone)
            .map(|o| MIXED[o])
            .collect();
        let mid = rearranged(&old, &without, &aspects, &f).expect("same columns");
        // Back: the new list is the old one again; `over` keeps its index (it is before 7).
        let places: Vec<Place> = (0..MIXED.len())
            .map(|n| match n.cmp(&gone) {
                std::cmp::Ordering::Less => Place::Was(n),
                std::cmp::Ordering::Equal => Place::Back {
                    column,
                    under: over,
                },
                std::cmp::Ordering::Greater => Place::Was(n - 1),
            })
            .collect();
        let back = rearranged(&mid, &places, &MIXED, &f).expect("same columns");
        assert_eq!(cells_of(&back)[..9], cells_of(&old)[..9]);
    }

    /// Another width takes other columns: no laying out in place.
    #[test]
    fn another_width_is_laid_out_anew() {
        let old = masonry(&MIXED, &frame(308., 100.));
        let places: Vec<Place> = (0..MIXED.len()).map(Place::Was).collect();
        assert!(rearranged(&old, &places, &MIXED, &frame(412., 100.)).is_none());
        // The same width and shapes that changed (a header read): columns kept, heights new.
        let mut aspects = MIXED.to_vec();
        aspects[0] = 0.5;
        let new = rearranged(&old, &places, &aspects, &frame(308., 100.)).expect("same");
        assert_eq!(new.column_of, old.column_of);
        assert!(new.cells[0].h > old.cells[0].h);
    }

    /// Up and Down stay in the column; past its end they go to the nearest picture that way.
    #[test]
    fn up_and_down_go_to_the_nearest_picture_that_way() {
        // Column 0: a tall one (0); column 1: two short ones (1, 2) stacked.
        let wall = masonry(&[0.5, 2., 2.], &frame(204., 100.));
        assert_eq!(wall.cols(), 2);
        assert_eq!(wall.step(1, Vertical::Down), Some(2));
        assert_eq!(wall.step(2, Vertical::Up), Some(1));
        assert_eq!(wall.step(1, Vertical::Up), None, "the top");
        // Below the short ones' column end there's nothing; from the tall one neither.
        assert_eq!(wall.step(0, Vertical::Down), None);
        // 0 in column 0 (125 tall); 1 in column 1 (33 tall), 2 under it in column 1 (which ends at
        // 141 then); 3 under 0 in column 0, at 129.
        let wall = masonry(&[0.8, 3., 1., 1.], &frame(204., 100.));
        assert_eq!((wall.cells[3].x, wall.cells[3].y), (0., 129.));
        assert_eq!(wall.step(0, Vertical::Down), Some(3));
        assert_eq!(wall.step(3, Vertical::Up), Some(0));
        // Down from 2 (column 1's last): nothing lies wholly below it.
        assert_eq!(wall.step(2, Vertical::Down), None);
        // Page Down moves a screen within the column.
        let tall = masonry(&[1.; 30], &frame(308., 100.));
        assert_eq!(tall.page(0, 312.), 9, "three rows down, same column");
        assert_eq!(tall.page(9, -1000.), 0, "past the top: the column's first");
        assert_eq!(tall.page(27, 1000.), 27, "past the end: the column's last");
    }
}
