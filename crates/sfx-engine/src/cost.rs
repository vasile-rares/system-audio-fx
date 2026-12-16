//! What the chain costs, measured on the audio thread only while a window looks (D-85).
//!
//! The audio thread times each block and each effect and adds the nanoseconds to atomic
//! counters; the control thread takes them at its own pace and turns them into shares of a
//! core. Nothing is timed while nobody asks, so a closed window costs nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use crate::Graph;

/// Effects past this number are not timed (the graph still runs them).
pub const MAX_STAGES: usize = 16;

#[derive(Debug)]
struct Shared {
    wanted: AtomicBool,
    stage_count: AtomicU32,
    /// The config node of each stage, plus one (0: none).
    stage_node: [AtomicU32; MAX_STAGES],
    stage_latency: [AtomicU32; MAX_STAGES],
    stage_ns: [AtomicU64; MAX_STAGES],
    total_ns: AtomicU64,
    blocks: AtomicU64,
    frames: AtomicU64,
    worst_ns: AtomicU64,
}

/// The audio thread's end.
#[derive(Debug)]
pub struct CostWriter {
    shared: Arc<Shared>,
}

/// The control thread's end.
#[derive(Debug)]
pub struct CostReader {
    shared: Arc<Shared>,
}

pub fn cost_tap() -> (CostWriter, CostReader) {
    let shared = Arc::new(Shared {
        wanted: AtomicBool::new(false),
        stage_count: AtomicU32::new(0),
        stage_node: std::array::from_fn(|_| AtomicU32::new(0)),
        stage_latency: std::array::from_fn(|_| AtomicU32::new(0)),
        stage_ns: std::array::from_fn(|_| AtomicU64::new(0)),
        total_ns: AtomicU64::new(0),
        blocks: AtomicU64::new(0),
        frames: AtomicU64::new(0),
        worst_ns: AtomicU64::new(0),
    });
    (
        CostWriter {
            shared: Arc::clone(&shared),
        },
        CostReader { shared },
    )
}

impl CostWriter {
    pub fn wanted(&self) -> bool {
        self.shared.wanted.load(Relaxed)
    }

    /// Says what the stages are (their config nodes and latencies) and drops what was counted
    /// for the stages that were there before. Called when the graph in use changed.
    pub fn describe(&self, graph: &Graph) {
        let shared = &self.shared;
        let count = graph.len().min(MAX_STAGES);
        shared.stage_count.store(count as u32, Relaxed);
        for index in 0..MAX_STAGES {
            let node = graph.node_of(index).map_or(0, |node| node as u32 + 1);
            let latency = u32::try_from(graph.effect_latency(index)).unwrap_or(u32::MAX);
            shared.stage_node[index].store(if index < count { node } else { 0 }, Relaxed);
            shared.stage_latency[index].store(if index < count { latency } else { 0 }, Relaxed);
            shared.stage_ns[index].store(0, Relaxed);
        }
    }

    pub fn add_stage(&self, index: usize, ns: u64) {
        if let Some(counter) = self.shared.stage_ns.get(index) {
            counter.fetch_add(ns, Relaxed);
        }
    }

    /// One block of `frames` frames that took `ns` in all.
    pub fn add_block(&self, ns: u64, frames: u64) {
        let shared = &self.shared;
        shared.total_ns.fetch_add(ns, Relaxed);
        shared.blocks.fetch_add(1, Relaxed);
        shared.frames.fetch_add(frames, Relaxed);
        shared.worst_ns.fetch_max(ns, Relaxed);
    }
}

/// What one stage cost since the last `take`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageCost {
    /// The node of the config it comes from; `None` for one the compiler added (the headroom).
    pub node: Option<usize>,
    pub ns: u64,
    pub latency_frames: u32,
}

/// Everything counted since the last `take`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CostSample {
    pub blocks: u64,
    /// Frames of audio in those blocks.
    pub frames: u64,
    pub total_ns: u64,
    /// The longest single block.
    pub worst_ns: u64,
    pub stages: Vec<StageCost>,
}

impl CostSample {
    /// The share of one core the effects needed, in parts per million (1_000_000 is a whole
    /// core), for `ns` of work in this sample's frames at `sample_rate`.
    pub fn ppm(&self, ns: u64, sample_rate: u32) -> u32 {
        if self.frames == 0 || sample_rate == 0 {
            return 0;
        }
        let audio_ns = self.frames as f64 * 1e9 / f64::from(sample_rate);
        let ppm = ns as f64 / audio_ns * 1e6;
        ppm.clamp(0.0, f64::from(u32::MAX)) as u32
    }

    /// How long a typical block of this sample lasts, in nanoseconds: the budget one block has.
    pub fn block_ns(&self, sample_rate: u32) -> u64 {
        if self.blocks == 0 || sample_rate == 0 {
            return 0;
        }
        (self.frames as f64 * 1e9 / f64::from(sample_rate) / self.blocks as f64) as u64
    }

    /// The effects' latencies added up, in frames.
    pub fn latency_frames(&self) -> u32 {
        self.stages
            .iter()
            .fold(0, |sum, stage| sum.saturating_add(stage.latency_frames))
    }
}

impl CostReader {
    /// Asks the audio thread to time (or stops asking). Turning it on starts from nothing.
    pub fn set_wanted(&mut self, wanted: bool) {
        if wanted && !self.shared.wanted.load(Relaxed) {
            self.take();
        }
        self.shared.wanted.store(wanted, Relaxed);
    }

    /// Takes what was counted and starts counting again.
    pub fn take(&mut self) -> CostSample {
        let shared = &self.shared;
        let count = (shared.stage_count.load(Relaxed) as usize).min(MAX_STAGES);
        let stages = (0..count)
            .map(|index| StageCost {
                node: shared.stage_node[index]
                    .load(Relaxed)
                    .checked_sub(1)
                    .map(|node| node as usize),
                ns: shared.stage_ns[index].swap(0, Relaxed),
                latency_frames: shared.stage_latency[index].load(Relaxed),
            })
            .collect();
        CostSample {
            blocks: shared.blocks.swap(0, Relaxed),
            frames: shared.frames.swap(0, Relaxed),
            total_ns: shared.total_ns.swap(0, Relaxed),
            worst_ns: shared.worst_ns.swap(0, Relaxed),
            stages,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Effect, Preamp, StreamConfig};

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };

    fn graph() -> Graph {
        let effects: Vec<Box<dyn Effect>> =
            vec![Box::new(Preamp::new(-3.0)), Box::new(Preamp::new(-1.0))];
        Graph::from_effects(effects, STEREO_48K).with_nodes(vec![None, Some(4)])
    }

    #[test]
    fn describe_names_the_stages_and_take_gives_what_was_added() {
        let (writer, mut reader) = cost_tap();
        writer.describe(&graph());
        writer.add_stage(0, 1_000);
        writer.add_stage(1, 3_000);
        writer.add_stage(1, 500);
        writer.add_block(6_000, 480);
        writer.add_block(9_000, 480);

        let sample = reader.take();
        assert_eq!((sample.blocks, sample.frames), (2, 960));
        assert_eq!((sample.total_ns, sample.worst_ns), (15_000, 9_000));
        assert_eq!(sample.stages.len(), 2);
        assert_eq!((sample.stages[0].node, sample.stages[0].ns), (None, 1_000));
        assert_eq!(
            (sample.stages[1].node, sample.stages[1].ns),
            (Some(4), 3_500)
        );

        let again = reader.take();
        assert_eq!((again.blocks, again.total_ns), (0, 0));
        assert!(again.stages.iter().all(|stage| stage.ns == 0));
    }

    #[test]
    fn a_stage_past_the_limit_is_ignored_not_a_panic() {
        let (writer, mut reader) = cost_tap();
        writer.describe(&graph());
        writer.add_stage(MAX_STAGES + 5, 100);
        assert!(reader.take().stages.iter().all(|stage| stage.ns == 0));
    }

    #[test]
    fn describing_a_new_graph_drops_the_old_counts() {
        let (writer, mut reader) = cost_tap();
        writer.describe(&graph());
        writer.add_stage(0, 777);
        writer.describe(&graph());
        assert_eq!(reader.take().stages[0].ns, 0);
    }

    #[test]
    fn the_share_of_a_core_is_work_over_audio_time() {
        let sample = CostSample {
            blocks: 100,
            frames: 48_000,
            ..CostSample::default()
        };
        // 10 ms of work in one second of audio: 1 %.
        assert_eq!(sample.ppm(10_000_000, 48_000), 10_000);
        assert_eq!(sample.block_ns(48_000), 10_000_000);
        assert_eq!(CostSample::default().ppm(5, 48_000), 0);
    }

    #[test]
    fn turning_it_on_starts_from_nothing_and_it_follows_the_flag() {
        let (writer, mut reader) = cost_tap();
        writer.add_block(500, 10);
        assert!(!writer.wanted());
        reader.set_wanted(true);
        assert!(writer.wanted());
        assert_eq!(reader.take().blocks, 0);
        reader.set_wanted(false);
        assert!(!writer.wanted());
    }

    #[test]
    fn latencies_are_added_up() {
        let sample = CostSample {
            stages: vec![
                StageCost {
                    node: None,
                    ns: 0,
                    latency_frames: 32,
                },
                StageCost {
                    node: Some(0),
                    ns: 0,
                    latency_frames: 10,
                },
            ],
            ..CostSample::default()
        };
        assert_eq!(sample.latency_frames(), 42);
    }
}
