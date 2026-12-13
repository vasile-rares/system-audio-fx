//! How much time `APOProcess` takes, for the summary in the log (D-40).
//!
//! The audio thread only adds to a few atomic counters; the summary is computed and logged
//! when the stream stops.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct Timing {
    /// Ticks of the performance counter spent in all timed blocks.
    busy_ticks: AtomicU64,
    max_ticks: AtomicU64,
    blocks: AtomicU64,
    /// Frames of audio in the timed blocks.
    frames: AtomicU64,
}

impl Timing {
    /// One block that took `ticks` and held `frames` frames. Audio-thread safe.
    pub fn record(&self, ticks: u64, frames: u64) {
        self.busy_ticks.fetch_add(ticks, Ordering::Relaxed);
        self.max_ticks.fetch_max(ticks, Ordering::Relaxed);
        self.blocks.fetch_add(1, Ordering::Relaxed);
        self.frames.fetch_add(frames, Ordering::Relaxed);
    }

    /// Takes the counters and starts again from zero.
    pub fn take_summary(&self, ticks_per_second: u64, sample_rate: u32) -> String {
        let busy = self.busy_ticks.swap(0, Ordering::Relaxed);
        let max = self.max_ticks.swap(0, Ordering::Relaxed);
        let blocks = self.blocks.swap(0, Ordering::Relaxed);
        let frames = self.frames.swap(0, Ordering::Relaxed);
        summary(busy, max, blocks, frames, ticks_per_second, sample_rate)
    }
}

fn summary(
    busy: u64,
    max: u64,
    blocks: u64,
    frames: u64,
    ticks_per_second: u64,
    sample_rate: u32,
) -> String {
    if blocks == 0 || ticks_per_second == 0 || sample_rate == 0 {
        return "no processed blocks to time".to_string();
    }
    let seconds = |ticks: f64| ticks / ticks_per_second as f64;
    let average_us = seconds(busy as f64 / blocks as f64) * 1e6;
    let max_us = seconds(max as f64) * 1e6;
    let audio_seconds = frames as f64 / f64::from(sample_rate);
    let core_percent = if audio_seconds > 0.0 {
        seconds(busy as f64) / audio_seconds * 100.0
    } else {
        0.0
    };
    format!(
        "{blocks} blocks processed: average {average_us:.1} us, longest {max_us:.1} us, \
         {core_percent:.3} % of one core"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_gives_the_average_the_longest_block_and_the_core_share() {
        let timing = Timing::default();
        // 10 MHz counter, 480-frame blocks at 48 kHz (10 ms each): 200 and 400 ticks are
        // 20 and 40 us.
        timing.record(200, 480);
        timing.record(400, 480);
        let text = timing.take_summary(10_000_000, 48_000);
        assert!(
            text.starts_with("2 blocks processed: average 30.0 us, longest 40.0 us"),
            "{text}"
        );
        // 60 us of work in 20 ms of audio = 0.3 %.
        assert!(text.contains("0.300 % of one core"), "{text}");
    }

    #[test]
    fn taking_the_summary_starts_a_new_count() {
        let timing = Timing::default();
        timing.record(100, 480);
        timing.take_summary(10_000_000, 48_000);
        assert_eq!(
            timing.take_summary(10_000_000, 48_000),
            "no processed blocks to time"
        );
    }

    #[test]
    fn nothing_to_divide_by_is_reported_not_computed() {
        let timing = Timing::default();
        timing.record(100, 480);
        assert_eq!(
            timing.take_summary(0, 48_000),
            "no processed blocks to time"
        );
    }
}
