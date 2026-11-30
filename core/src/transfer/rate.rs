// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Transfer speed as a moving average.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::time::Instant;

/// How far back the average reaches.
pub const RATE_WINDOW: Duration = Duration::from_secs(5);

/// How much data the average needs before it says anything.
pub const RATE_MIN_SPAN: Duration = Duration::from_secs(1);

/// Bytes per second over the last [`RATE_WINDOW`], from samples of the
/// bytes transferred so far.
#[derive(Debug, Default)]
pub struct RateMeter {
    /// `(time, bytes transferred so far)`, oldest first, none older than
    /// the window.
    samples: VecDeque<(Instant, u64)>,
}

impl RateMeter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `bytes` were transferred in total at `at` and return
    /// the speed, `None` while the samples span less than
    /// [`RATE_MIN_SPAN`]. A count lower than the last one (a transfer that
    /// started over) starts the measurement anew, and so does a gap without
    /// samples longer than the window.
    pub fn sample(&mut self, at: Instant, bytes: u64) -> Option<u64> {
        if self.samples.back().is_some_and(|&(_, last)| bytes < last) {
            self.samples.clear();
        }
        self.samples.push_back((at, bytes));
        while self.samples.front().is_some_and(|&(then, _)| at.saturating_duration_since(then) > RATE_WINDOW) {
            self.samples.pop_front();
        }
        let &(first_at, first_bytes) = self.samples.front()?;
        let span = at.saturating_duration_since(first_at);
        if span < RATE_MIN_SPAN {
            return None;
        }
        Some(((bytes - first_bytes) as f64 / span.as_secs_f64()).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `rate` bytes per second in steps of 100 ms from `from` for
    /// `secs` seconds, starting at `bytes`. Returns the last result, the
    /// time and the bytes reached.
    fn feed(meter: &mut RateMeter, from: Instant, bytes: u64, rate: u64, secs: u64) -> (Option<u64>, Instant, u64) {
        let mut last = None;
        let (mut at, mut total) = (from, bytes);
        for _ in 0..secs * 10 {
            at += Duration::from_millis(100);
            total += rate / 10;
            last = meter.sample(at, total);
        }
        (last, at, total)
    }

    #[test]
    fn rate_meter_none_first_second() {
        let mut meter = RateMeter::new();
        let start = Instant::now();
        assert_eq!(meter.sample(start, 0), None);
        for step in 1..10u64 {
            let at = start + Duration::from_millis(step * 100);
            assert_eq!(meter.sample(at, step * 100_000), None, "after {step}00 ms");
        }
        assert_eq!(meter.sample(start + Duration::from_secs(1), 1_000_000), Some(1_000_000));
    }

    #[test]
    fn rate_meter_steady_rate() {
        let mut meter = RateMeter::new();
        let start = Instant::now();
        meter.sample(start, 0);
        let (rate, ..) = feed(&mut meter, start, 0, 1_000_000, 6);
        let rate = rate.expect("a speed after 6 s");
        assert!((950_000..=1_050_000).contains(&rate), "{rate}");
    }

    #[test]
    fn rate_meter_drops_old_samples() {
        let mut meter = RateMeter::new();
        let start = Instant::now();
        meter.sample(start, 0);
        // Fast for 5 s, then slow for 6 s: only the slow part counts.
        let (_, at, bytes) = feed(&mut meter, start, 0, 10_000_000, 5);
        let (rate, ..) = feed(&mut meter, at, bytes, 1_000_000, 6);
        let rate = rate.expect("a speed");
        assert!((950_000..=1_050_000).contains(&rate), "{rate}");
    }

    #[test]
    fn rate_meter_restarts_when_count_drops() {
        let mut meter = RateMeter::new();
        let start = Instant::now();
        meter.sample(start, 0);
        let (_, at, _) = feed(&mut meter, start, 0, 1_000_000, 2);
        // Started over at 0 (e.g. a server refused to resume).
        assert_eq!(meter.sample(at + Duration::from_millis(100), 0), None);
        let (rate, ..) = feed(&mut meter, at + Duration::from_millis(100), 0, 2_000_000, 2);
        let rate = rate.expect("a speed");
        assert!((1_900_000..=2_100_000).contains(&rate), "{rate}");
    }
}
