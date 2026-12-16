//! A level meter that rises at once and falls slowly, like the ones on a mixing desk. The time
//! is passed in, so the fall is tested without waiting.

use std::time::{Duration, Instant};

/// The meter shows this range, in dB below full scale.
pub const FLOOR_DB: f32 = -60.0;
/// How fast a bar falls, in dB per second.
const FALL_DB_PER_SECOND: f32 = 24.0;
/// How long the peak mark stays before it falls.
const HOLD: Duration = Duration::from_millis(900);

/// Where a level (0..=1, linear) sits on the bar, 0..=1, on a dB scale from `FLOOR_DB`.
pub fn fraction(level: f32) -> f32 {
    if !level.is_finite() || level <= 0.0 {
        return 0.0;
    }
    ((20.0 * level.log10() - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Bar {
    db: f32,
    at: Instant,
    peak_db: f32,
    peak_at: Instant,
}

/// The bars of one meter (a channel each).
#[derive(Debug, Clone, Default)]
pub struct Meter {
    bars: Vec<Bar>,
}

impl Meter {
    /// New readings, linear peaks per channel, taken at `now`.
    pub fn update(&mut self, peaks: &[f32], now: Instant) {
        self.bars.truncate(peaks.len());
        for (i, peak) in peaks.iter().enumerate() {
            let db = to_db(*peak);
            match self.bars.get_mut(i) {
                Some(bar) => {
                    // The bar keeps whatever is higher: the new reading or its own fall.
                    if db >= fall(bar.db, bar.at, now) {
                        bar.db = db;
                        bar.at = now;
                    }
                    if db >= fall_peak(bar, now) {
                        bar.peak_db = db;
                        bar.peak_at = now;
                    }
                }
                None => self.bars.push(Bar {
                    db,
                    at: now,
                    peak_db: db,
                    peak_at: now,
                }),
            }
        }
    }

    /// The level of each channel at `now`, as a fraction of the bar.
    pub fn levels(&self, now: Instant) -> Vec<f32> {
        self.bars
            .iter()
            .map(|bar| db_fraction(fall(bar.db, bar.at, now)))
            .collect()
    }

    /// The peak mark of each channel at `now`, as a fraction of the bar.
    pub fn peaks(&self, now: Instant) -> Vec<f32> {
        self.bars
            .iter()
            .map(|bar| db_fraction(fall_peak(bar, now)))
            .collect()
    }

    pub fn clear(&mut self) {
        self.bars.clear();
    }
}

fn to_db(level: f32) -> f32 {
    if level.is_finite() && level > 0.0 {
        (20.0 * level.log10()).max(FLOOR_DB)
    } else {
        FLOOR_DB
    }
}

fn db_fraction(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

fn fall(db: f32, since: Instant, now: Instant) -> f32 {
    let seconds = now.saturating_duration_since(since).as_secs_f32();
    (db - FALL_DB_PER_SECOND * seconds).max(FLOOR_DB)
}

fn fall_peak(bar: &Bar, now: Instant) -> f32 {
    let held = now.saturating_duration_since(bar.peak_at);
    match held.checked_sub(HOLD) {
        None => bar.peak_db,
        Some(extra) => (bar.peak_db - FALL_DB_PER_SECOND * extra.as_secs_f32()).max(FLOOR_DB),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn the_scale_is_in_decibels() {
        assert_eq!(fraction(0.0), 0.0);
        assert_eq!(fraction(f32::NAN), 0.0);
        assert!((fraction(1.0) - 1.0).abs() < 1e-6);
        assert!((fraction(0.5) - (54.0 / 60.0)).abs() < 0.01, "-6 dB");
        assert!((fraction(0.01) - (1.0 / 3.0)).abs() < 0.01, "-40 dB");
        assert!(fraction(0.001) < 0.01, "-60 dB is the floor");
    }

    #[test]
    fn a_bar_rises_at_once_and_falls_slowly() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.update(&[0.5, 0.1], start);
        let now = meter.levels(start);
        assert_eq!(now.len(), 2);
        assert!(now[0] > now[1]);

        // A second later it has fallen by about 24 dB, not to zero.
        let later = meter.levels(at(start, 1_000));
        assert!(later[0] < now[0] && later[0] > 0.0);
        assert!((now[0] - later[0] - 24.0 / 60.0).abs() < 0.02);

        // A louder reading lifts it again at once.
        meter.update(&[0.9, 0.1], at(start, 1_000));
        assert!(meter.levels(at(start, 1_000))[0] > now[0]);
    }

    #[test]
    fn a_quieter_reading_does_not_pull_a_falling_bar_down_faster() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.update(&[0.9], start);
        meter.update(&[0.0], at(start, 100));
        let level = meter.levels(at(start, 100))[0];
        assert!(level > 0.8, "{level}");
    }

    #[test]
    fn the_peak_mark_is_held_and_then_falls() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.update(&[0.9], start);
        let held = meter.peaks(at(start, 800))[0];
        assert!((held - fraction(0.9)).abs() < 1e-6);
        assert!(meter.peaks(at(start, 3_000))[0] < held);
    }

    #[test]
    fn fewer_channels_drop_the_extra_bars_and_clear_empties() {
        let start = Instant::now();
        let mut meter = Meter::default();
        meter.update(&[0.5, 0.5], start);
        meter.update(&[0.5], at(start, 10));
        assert_eq!(meter.levels(start).len(), 1);
        meter.clear();
        assert!(meter.levels(start).is_empty());
    }
}
