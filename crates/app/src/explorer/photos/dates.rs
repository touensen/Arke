// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The photo wall's timeline (#289): the months (or days, when there are few pictures) the
//! pictures were taken in, in the list's order, for the bar over the wall and its jump list.
//!
//! A picture's day is EXIF's `DateTimeOriginal` when it has one, else the day its file was last
//! modified (local time). The timeline only makes sense when the list runs through time (sorted
//! by a date): sorted by name, the months come back again and again, and there is no timeline.

use std::time::SystemTime;

use rust_i18n::t;

/// A day of the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[expect(
    clippy::struct_field_names,
    reason = "a date's parts: year, month and day"
)]
pub(crate) struct Day {
    pub(crate) year: u16,
    pub(crate) month: u8,
    pub(crate) day: u8,
}

impl Day {
    /// The local day of `time`, `offset` seconds from UTC.
    pub(crate) fn of(time: SystemTime, offset: i64) -> Option<Self> {
        let secs = match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok()?,
            Err(e) => -i64::try_from(e.duration().as_secs()).ok()?,
        };
        let (y, m, d) = arke_core::time::civil_from_days((secs + offset).div_euclid(86_400));
        Some(Self {
            year: u16::try_from(y).ok()?,
            month: u8::try_from(m).ok()?,
            day: u8::try_from(d).ok()?,
        })
    }
}

/// What a list item brings to the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Not a picture (a folder, a document): left out.
    Skip,
    /// A picture without a date.
    Undated,
    /// A picture taken (or last modified) that day.
    On(Day),
}

/// A stretch of the timeline: a month, a day, or the pictures without a date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Period {
    Month { year: u16, month: u8 },
    Day(Day),
    Undated,
}

impl Period {
    pub(crate) const fn year(self) -> Option<u16> {
        match self {
            Self::Month { year, .. } => Some(year),
            Self::Day(day) => Some(day.year),
            Self::Undated => None,
        }
    }

    pub(crate) const fn month(self) -> Option<(u16, u8)> {
        match self {
            Self::Month { year, month } => Some((year, month)),
            Self::Day(day) => Some((day.year, day.month)),
            Self::Undated => None,
        }
    }

    /// "December 2026", "24 December 2026", "No date", in the language shown.
    pub(crate) fn label(self) -> String {
        let text = match self {
            Self::Month { year, month } => t!(
                "photos.month_year",
                month = month_name(month, "photos.months"),
                year = year
            ),
            Self::Day(d) => t!(
                "photos.day_month_year",
                month = month_name(d.month, "photos.months_of"),
                day = d.day,
                year = d.year
            ),
            Self::Undated => t!("photos.undated"),
        };
        capitalized(&text)
    }
}

/// The name of `month` (1 to 12) from the comma-separated list under `key`.
fn month_name(month: u8, key: &str) -> String {
    let names = match key {
        "photos.months_of" => t!("photos.months_of"),
        "photos.months_short" => t!("photos.months_short"),
        _ => t!("photos.months"),
    };
    names
        .split(',')
        .nth(usize::from(month.saturating_sub(1)))
        .map_or_else(|| month.to_string(), |name| name.trim().to_owned())
}

/// A month's short name for the jump list ("Dec").
pub(crate) fn short_month(month: u8) -> String {
    month_name(month, "photos.months_short")
}

/// `text` with its first letter capitalized: month names are lowercase in some languages
/// ("diciembre de 2026"), and a heading starts with a capital.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A run of pictures of one period, from list item `first` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) first: usize,
    pub(crate) period: Period,
}

/// The timeline of a list that runs through time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Timeline {
    pub(crate) runs: Vec<Run>,
}

/// At most this many pictures go by day rather than by month.
const FEW: usize = 48;

impl Timeline {
    /// The timeline of a list whose items bring `marks`; `None` when it has no dated picture or
    /// doesn't run through time (the same periods come back: sorted by name, say).
    pub(crate) fn of(marks: &[Mark]) -> Option<Self> {
        let dated: Vec<Day> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::On(day) => Some(*day),
                _ => None,
            })
            .collect();
        let first = *dated.first()?;
        let pictures = marks.iter().filter(|m| **m != Mark::Skip).count();
        // By day when there are few pictures, or they are all of one month.
        let one_month = dated
            .iter()
            .all(|d| (d.year, d.month) == (first.year, first.month));
        let by_day = pictures <= FEW || one_month;
        let period = |mark: Mark| match mark {
            Mark::On(day) if by_day => Some(Period::Day(day)),
            Mark::On(day) => Some(Period::Month {
                year: day.year,
                month: day.month,
            }),
            Mark::Undated => Some(Period::Undated),
            Mark::Skip => None,
        };
        let mut runs: Vec<Run> = Vec::new();
        for (ix, mark) in marks.iter().enumerate() {
            let Some(period) = period(*mark) else {
                continue;
            };
            if runs.last().is_none_or(|run| run.period != period) {
                runs.push(Run { first: ix, period });
            }
        }
        let mut distinct: Vec<Period> = runs.iter().map(|r| r.period).collect();
        distinct.sort_unstable_by_key(|p| match p {
            Period::Month { year, month } => (0, *year, *month, 0),
            Period::Day(d) => (0, d.year, d.month, d.day),
            Period::Undated => (1, 0, 0, 0),
        });
        distinct.dedup();
        // A few periods may come back (a photo edited later sorts by its new date but keeps the
        // day it was taken); more than that, and the list isn't in time order.
        let slack = (distinct.len() / 8).max(2);
        (runs.len() <= distinct.len() + slack).then_some(Self { runs })
    }

    /// The run list item `ix` is in (items before the first picture: the first run).
    pub(crate) fn run_at(&self, ix: usize) -> usize {
        self.runs
            .partition_point(|r| r.first <= ix)
            .saturating_sub(1)
    }

    /// Each year, where it first comes up in the list, in the list's order.
    pub(crate) fn years(&self) -> Vec<(u16, usize)> {
        let mut out: Vec<(u16, usize)> = Vec::new();
        for run in &self.runs {
            if let Some(year) = run.period.year()
                && !out.iter().any(|(y, _)| *y == year)
            {
                out.push((year, run.first));
            }
        }
        out
    }

    /// Each year with where each of its months first comes up (`None`: no picture that month), in
    /// the list's order: the jump list's rows.
    pub(crate) fn months(&self) -> Vec<(u16, [Option<usize>; 12])> {
        let mut out: Vec<(u16, [Option<usize>; 12])> = Vec::new();
        for run in &self.runs {
            let Some((year, month)) = run.period.month() else {
                continue;
            };
            let slot = usize::from(month.clamp(1, 12) - 1);
            if let Some((_, months)) = out.iter_mut().find(|(y, _)| *y == year) {
                months[slot].get_or_insert(run.first);
            } else {
                let mut months = [None; 12];
                months[slot] = Some(run.first);
                out.push((year, months));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(year: u16, month: u8, day: u8) -> Mark {
        Mark::On(Day { year, month, day })
    }

    /// Many pictures over several months, newest first: one run per month, folders left out.
    #[test]
    fn pictures_are_grouped_by_month_in_list_order() {
        let mut marks = vec![Mark::Skip, Mark::Skip];
        marks.extend((0..30).map(|i| on(2026, 12, 30 - i)));
        marks.extend((0..20).map(|i| on(2026, 11, 20 - i)));
        marks.extend((0..10).map(|i| on(2025, 1, 10 - i)));
        marks.push(Mark::Undated);
        let timeline = Timeline::of(&marks).unwrap();
        let periods: Vec<Period> = timeline.runs.iter().map(|r| r.period).collect();
        assert_eq!(
            periods,
            [
                Period::Month {
                    year: 2026,
                    month: 12
                },
                Period::Month {
                    year: 2026,
                    month: 11
                },
                Period::Month {
                    year: 2025,
                    month: 1
                },
                Period::Undated,
            ]
        );
        assert_eq!(timeline.runs[0].first, 2);
        assert_eq!(timeline.runs[1].first, 32);
        assert_eq!(timeline.run_at(0), 0, "a folder before the pictures");
        assert_eq!(timeline.run_at(40), 1);
        assert_eq!(timeline.years(), vec![(2026, 2), (2025, 52)]);
        let months = timeline.months();
        assert_eq!(months[0].0, 2026);
        assert_eq!(months[0].1[11], Some(2));
        assert_eq!(months[0].1[10], Some(32));
        assert_eq!(months[0].1[0], None);
        assert_eq!(months[1].1[0], Some(52));
    }

    /// A few pictures, or all of one month: by day.
    #[test]
    fn few_pictures_go_by_day() {
        let marks = [on(2026, 12, 24), on(2026, 12, 24), on(2026, 12, 25)];
        let timeline = Timeline::of(&marks).unwrap();
        assert_eq!(timeline.runs.len(), 2);
        assert!(matches!(timeline.runs[1].period, Period::Day(d) if d.day == 25));
    }

    /// Sorted by name, the months come back again and again: no timeline. Without dates, none.
    #[test]
    fn a_list_not_in_time_order_has_no_timeline() {
        let marks: Vec<Mark> = (0..100)
            .map(|i| on(2020 + (i % 5) as u16, 1 + (i % 12) as u8, 1))
            .collect();
        assert_eq!(Timeline::of(&marks), None);
        assert_eq!(Timeline::of(&[Mark::Skip, Mark::Undated]), None);
        assert_eq!(Timeline::of(&[]), None);
    }

    #[test]
    fn labels_and_local_days() {
        rust_i18n::set_locale("en");
        let december = Period::Month {
            year: 2026,
            month: 12,
        };
        assert_eq!(december.label(), "December 2026");
        assert_eq!(short_month(1), "Jan");
        assert_eq!(capitalized("diciembre de 2026"), "Diciembre de 2026");
        // 2026-12-06 23:30 UTC is the 7th at UTC+8.
        let t = SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(
                u64::try_from(arke_core::time::days_from_civil(2026, 12, 6)).unwrap() * 86_400
                    + 23 * 3600
                    + 1800,
            );
        assert_eq!(
            Day::of(t, 8 * 3600),
            Some(Day {
                year: 2026,
                month: 12,
                day: 7
            })
        );
        assert_eq!(Day::of(t, 0).map(|d| d.day), Some(6));
    }
}
