//! What the cost panel of the header and the rail shows: the engine's figures (shares of one
//! core in parts per million) as text and levels (D-85). The time is passed in, so staleness
//! is tested without waiting.

use std::time::{Duration, Instant};

use sfx_ipc::protocol::CostResult;

/// Above this share of one core a figure turns amber: the project's target for a typical chain.
pub const WARN_PERCENT: f32 = 2.0;
/// Above this it turns red.
pub const HIGH_PERCENT: f32 = 10.0;
/// No new figures for this long: the engine is not processing (no audio, or stopped).
const STALE_AFTER: Duration = Duration::from_millis(3000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Fine,
    Warn,
    High,
}

/// The level of a share of one core, in percent.
pub fn level_of(percent: f32) -> Level {
    if percent > HIGH_PERCENT {
        Level::High
    } else if percent > WARN_PERCENT {
        Level::Warn
    } else {
        Level::Fine
    }
}

/// A share of one core as text: two decimals under 1 %, one under 10 %, none above.
pub fn percent_text(percent: f32) -> String {
    if percent < 0.005 {
        "0 %".to_string()
    } else if percent < 1.0 {
        format!("{percent:.2} %")
    } else if percent < 10.0 {
        format!("{percent:.1} %")
    } else {
        format!("{percent:.0} %")
    }
}

/// Milliseconds as text: two decimals under 1 ms, one under 10, none above.
pub fn millis_text(ms: f32) -> String {
    if ms < 0.005 {
        "0".to_string()
    } else if ms < 1.0 {
        format!("{ms:.2}")
    } else if ms < 10.0 {
        format!("{ms:.1}")
    } else {
        format!("{ms:.0}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Cost {
    version: u32,
    sequence: Option<u32>,
    fresh_at: Option<Instant>,
    latest: Option<CostResult>,
}

impl Cost {
    /// An answer of the tray, taken at `now`. The same sequence as the last one changes nothing.
    pub fn update(&mut self, result: &CostResult, now: Instant) {
        self.version = result.version;
        if result.version == 0 {
            self.clear();
            return;
        }
        if self.sequence == Some(result.sequence) {
            return;
        }
        self.sequence = Some(result.sequence);
        self.fresh_at = Some(now);
        self.latest = Some(result.clone());
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Figures that are recent enough to show.
    fn current(&self, now: Instant) -> Option<&CostResult> {
        let fresh = self
            .fresh_at
            .is_some_and(|at| now.saturating_duration_since(at) <= STALE_AFTER);
        self.latest.as_ref().filter(|_| fresh)
    }

    /// The whole chain, in percent of one core.
    pub fn total_percent(&self, now: Instant) -> Option<f32> {
        self.current(now).map(|r| ppm_percent(r.total_ppm))
    }

    /// The longest block and the time a block may take, in ms.
    pub fn worst_and_budget_ms(&self, now: Instant) -> Option<(f32, f32)> {
        self.current(now)
            .map(|r| (r.worst_us as f32 / 1000.0, r.block_us as f32 / 1000.0))
    }

    /// What the chain adds to the delay, in ms, for a stream at `sample_rate`.
    pub fn latency_ms(&self, now: Instant, sample_rate: u32) -> Option<f32> {
        let result = self.current(now)?;
        (sample_rate > 0).then(|| result.latency_frames as f32 * 1000.0 / sample_rate as f32)
    }

    /// The share of the config node `node`, in percent: the stages that come from it. `None`
    /// when no stage does (a neutral or bypassed node the engine left out).
    pub fn node_percent(&self, node: usize, now: Instant) -> Option<f32> {
        let result = self.current(now)?;
        let mut stages = result
            .stages
            .iter()
            .filter(|stage| stage.node == u32::try_from(node).ok())
            .peekable();
        stages.peek()?;
        Some(ppm_percent(stages.map(|stage| stage.ppm).sum()))
    }
}

fn ppm_percent(ppm: u32) -> f32 {
    ppm as f32 / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_ipc::protocol::StageCostEntry;

    fn result(sequence: u32) -> CostResult {
        CostResult {
            version: 1,
            sequence,
            total_ppm: 6_000,
            worst_us: 90,
            block_us: 10_000,
            latency_frames: 96,
            stages: vec![
                StageCostEntry {
                    node: None,
                    ppm: 500,
                    latency_frames: 0,
                },
                StageCostEntry {
                    node: Some(1),
                    ppm: 4_000,
                    latency_frames: 96,
                },
                StageCostEntry {
                    node: Some(1),
                    ppm: 500,
                    latency_frames: 0,
                },
            ],
        }
    }

    #[test]
    fn figures_become_percent_milliseconds_and_a_share_per_node() {
        let now = Instant::now();
        let mut cost = Cost::default();
        cost.update(&result(1), now);
        assert!((cost.total_percent(now).unwrap() - 0.6).abs() < 1e-6);
        let (worst, budget) = cost.worst_and_budget_ms(now).unwrap();
        assert!((worst - 0.09).abs() < 1e-6 && (budget - 10.0).abs() < 1e-6);
        // 96 frames at 48 kHz are 2 ms.
        assert!((cost.latency_ms(now, 48_000).unwrap() - 2.0).abs() < 1e-5);
        // Node 1 has two stages, added up; node 0 has none; the headroom belongs to no node.
        assert!((cost.node_percent(1, now).unwrap() - 0.45).abs() < 1e-6);
        assert_eq!(cost.node_percent(0, now), None);
    }

    #[test]
    fn old_figures_are_not_shown_and_a_new_sequence_renews_them() {
        let start = Instant::now();
        let mut cost = Cost::default();
        assert_eq!(cost.total_percent(start), None);
        cost.update(&result(1), start);
        let later = start + Duration::from_secs(5);
        assert_eq!(cost.total_percent(later), None);
        cost.update(&result(1), later);
        assert_eq!(
            cost.total_percent(later),
            None,
            "same sequence, same picture"
        );
        cost.update(&result(2), later);
        assert!(cost.total_percent(later).is_some());
    }

    #[test]
    fn an_engine_without_figures_shows_nothing() {
        let now = Instant::now();
        let mut cost = Cost::default();
        cost.update(&result(1), now);
        let old = CostResult {
            version: 0,
            sequence: 0,
            total_ppm: 0,
            worst_us: 0,
            block_us: 0,
            latency_frames: 0,
            stages: Vec::new(),
        };
        cost.update(&old, now);
        assert_eq!(cost.total_percent(now), None);
    }

    #[test]
    fn levels_follow_the_thresholds() {
        assert_eq!(level_of(0.4), Level::Fine);
        assert_eq!(level_of(2.0), Level::Fine);
        assert_eq!(level_of(2.1), Level::Warn);
        assert_eq!(level_of(10.0), Level::Warn);
        assert_eq!(level_of(10.1), Level::High);
    }

    #[test]
    fn numbers_get_the_decimals_that_mean_something() {
        assert_eq!(percent_text(0.0), "0 %");
        assert_eq!(percent_text(0.15), "0.15 %");
        assert_eq!(percent_text(1.44), "1.4 %");
        assert_eq!(percent_text(12.4), "12 %");
        assert_eq!(millis_text(0.0), "0");
        assert_eq!(millis_text(0.09), "0.09");
        assert_eq!(millis_text(2.0), "2.0");
        assert_eq!(millis_text(10.0), "10");
    }
}
