// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What each frame does besides drawing: the start timing logs (first frame, first listing)
//! and the scroll benchmark's steps.

use std::time::{Duration, Instant};

use gpui::{App, ScrollStrategy, Window};

use super::{Explorer, StartClock};
use crate::bench::BenchStep;

impl Explorer {
    /// Takes the window's start timing: this pane is the one its first frame shows.
    pub(crate) const fn time_start(&mut self, clock: StartClock) {
        if self.metrics.first_frame.is_none() {
            self.metrics.clock = clock;
        }
    }

    pub(super) fn on_frame(&mut self, window: &mut Window, cx: &App) {
        let since_start = self.started_at.elapsed();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        if self.metrics.first_frame.is_none() {
            self.metrics.first_frame = Some(since_start);
            self.metrics.timed_listing = self
                .pending
                .as_ref()
                .map(|p| p.generation)
                .or_else(|| self.model.as_ref().map(|m| m.generation));
            if let StartClock::Cold(at) | StartClock::Request(at) = self.metrics.clock {
                self.metrics.clock_first_frame = Some(at.elapsed());
            }
            if let StartClock::Cold(at) = self.metrics.clock {
                log::info!("cold start: first frame {:.1} ms", ms(at.elapsed()));
            }
        }
        if self.metrics.first_listing.is_none() {
            self.metrics.frames += 1;
        }
        let listing_ready = self.metrics.listing_ready && self.metrics.first_listing.is_none();
        if listing_ready {
            self.metrics.first_listing = Some(since_start);
            self.log_opening();
            match self.metrics.clock {
                StartClock::Cold(at) => log::info!(
                    "cold start: first full listing {:.1} ms ({} items)",
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Request(at) => log::info!(
                    "opened on request: first frame {:.1} ms, first full listing {:.1} ms ({} items)",
                    self.metrics.clock_first_frame.map_or(-1.0, ms),
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Untimed => {}
            }
        }

        // Scroll metrics count rows; a grid row holds several items.
        let count = if self.grid_active() {
            self.entry_count().div_ceil(self.measured.grid_cols.max(1))
        } else {
            self.entry_count()
        };
        let ready = self.metrics.first_listing.is_some();
        let Some(bench) = self.bench.as_mut() else {
            return;
        };
        match bench.on_frame(ready, count) {
            BenchStep::Continue => {}
            BenchStep::ScrollTo(row) => self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top),
            BenchStep::Finish => {
                let header = format!(
                    "{}
media_loaded: {}",
                    self.bench_header(),
                    self.media.read(cx).loaded_count()
                );
                if let Some(bench) = &self.bench {
                    bench.write_report(&header);
                }
                // Close only this window. In background mode the process stays; otherwise closing
                // the last window exits.
                window.remove_window();
            }
        }
        window.request_animation_frame();
    }

    /// One line for a window whose start is timed, as it draws its first full listing: where the
    /// time since it was asked for went, to measure a change by (`RUST_LOG=arke::open=debug`).
    /// Each time but the listing's own three counts from the start.
    fn log_opening(&self) {
        let (StartClock::Cold(start) | StartClock::Request(start)) = self.metrics.clock else {
            return;
        };
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let at = |t: Option<Instant>| t.map_or(-1., |t| ms(t.saturating_duration_since(start)));
        let timing = self.last_timing.unwrap_or_default();
        log::debug!(
            target: "arke::open",
            "opening: window {:.1} ms, first frame {:.1}, listing in {:.1} (took {:.1}: enumerate \
             {:.1}, sort {:.1}), drawn {:.1} in frame {}; {} items",
            at(self.metrics.made),
            self.metrics.clock_first_frame.map_or(-1., ms),
            at(self.metrics.listed),
            ms(timing.total),
            ms(timing.enumerate),
            ms(timing.sort),
            ms(start.elapsed()),
            self.metrics.frames,
            self.entry_count()
        );
    }

    fn bench_header(&self) -> String {
        let ms = |d: Option<Duration>| d.map_or(-1.0, |d| d.as_secs_f64() * 1e3);
        // Wall clock (Unix ms) so external scripts can compare Arke and other file managers on the
        // same scale.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let elapsed = self.started_at.elapsed();
        let unix_ms = |d: Option<Duration>| {
            d.map_or(-1.0, |d| {
                (now_unix.saturating_sub(elapsed.saturating_sub(d))).as_secs_f64() * 1e3
            })
        };
        let timing = self.last_timing.unwrap_or_default();
        format!(
            "== arke bench {}\npath: {}\nentries: {}\nfirst_frame_ms: {:.1}\nfirst_listing_ms: {:.1}\nlist_enumerate_ms: {:.1}\nlist_sort_ms: {:.1}\nlist_total_ms: {:.1}\nfirst_frame_unix_ms: {:.1}\nfirst_listing_unix_ms: {:.1}",
            crate::build_info::VERSION,
            self.current_path()
                .map_or_default(|p| p.display().to_string()),
            self.entry_count(),
            ms(self.metrics.first_frame),
            ms(self.metrics.first_listing),
            timing.enumerate.as_secs_f64() * 1e3,
            timing.sort.as_secs_f64() * 1e3,
            timing.total.as_secs_f64() * 1e3,
            unix_ms(self.metrics.first_frame),
            unix_ms(self.metrics.first_listing),
        )
    }
}
