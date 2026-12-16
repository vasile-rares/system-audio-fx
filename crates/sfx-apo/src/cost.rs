//! The engine's side of the cost figures (D-85): while the tray's request counter moves, read
//! what the audio thread timed and write the shares of a core into the shared memory. Runs on
//! the control thread only.

use std::sync::Arc;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::time::{Duration, Instant};

use sfx_engine::{CostReader, CostSample, CostWriter, cost_tap};
use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    COST_BLOCK_US_WORD, COST_LATENCY_WORD, COST_MAX_STAGES, COST_REQUEST_WORD, COST_SEQUENCE_WORD,
    COST_STAGE_COUNT_WORD, COST_STAGES_WORD, COST_TOTAL_PPM_WORD, COST_VERSION, COST_VERSION_WORD,
    COST_WORDS_PER_STAGE, COST_WORST_US_WORD,
};

/// A request is good for this long; the window asks twice a second.
const WANTED_FOR: Duration = Duration::from_secs(2);
/// New figures this often: an average over this long.
const EVERY: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub struct CostSide {
    shared: Arc<SharedFile>,
    reader: CostReader,
    sample_rate: u32,
    last_request: u32,
    requested_at: Option<Instant>,
    computed_at: Option<Instant>,
    wanted: bool,
}

impl CostSide {
    /// The side for one stream and the writer the audio thread times through.
    pub fn new(shared: Arc<SharedFile>, sample_rate: u32) -> (Self, CostWriter) {
        let (writer, reader) = cost_tap();
        let words = &shared.block().spectrum;
        words[COST_VERSION_WORD].store(COST_VERSION, Release);
        let side = Self {
            last_request: words[COST_REQUEST_WORD].load(Relaxed),
            shared,
            reader,
            sample_rate,
            requested_at: None,
            computed_at: None,
            wanted: false,
        };
        (side, writer)
    }

    pub fn tick(&mut self, now: Instant) {
        let words = &self.shared.block().spectrum;
        let request = words[COST_REQUEST_WORD].load(Relaxed);
        if request != self.last_request {
            self.last_request = request;
            self.requested_at = Some(now);
        }
        let wanted = self
            .requested_at
            .is_some_and(|at| now.saturating_duration_since(at) < WANTED_FOR);
        if wanted != self.wanted {
            self.wanted = wanted;
            self.reader.set_wanted(wanted);
            self.computed_at = Some(now);
        }
        if !wanted {
            return;
        }
        if self
            .computed_at
            .is_some_and(|at| now.saturating_duration_since(at) < EVERY)
        {
            return;
        }
        self.computed_at = Some(now);
        let sample = self.reader.take();
        if sample.blocks == 0 {
            // No audio went through: keep what was said, the sequence does not move.
            return;
        }
        self.write(&sample);
    }

    fn write(&self, sample: &CostSample) {
        let words = &self.shared.block().spectrum;
        let rate = self.sample_rate;
        let micros = |ns: u64| u32::try_from(ns / 1_000).unwrap_or(u32::MAX);
        let shown = sample.stages.len().min(COST_MAX_STAGES);
        words[COST_STAGE_COUNT_WORD].store(shown as u32, Relaxed);
        words[COST_TOTAL_PPM_WORD].store(sample.ppm(sample.total_ns, rate), Relaxed);
        words[COST_WORST_US_WORD].store(micros(sample.worst_ns), Relaxed);
        words[COST_BLOCK_US_WORD].store(micros(sample.block_ns(rate)), Relaxed);
        words[COST_LATENCY_WORD].store(sample.latency_frames(), Relaxed);
        for index in 0..COST_MAX_STAGES {
            let first = COST_STAGES_WORD + index * COST_WORDS_PER_STAGE;
            let (node, ppm, latency) = match sample.stages.get(index) {
                Some(stage) if index < shown => (
                    stage.node.map_or(0, |node| node as u32 + 1),
                    sample.ppm(stage.ns, rate),
                    stage.latency_frames,
                ),
                _ => (0, 0, 0),
            };
            words[first].store(node, Relaxed);
            words[first + 1].store(ppm, Relaxed);
            words[first + 2].store(latency, Relaxed);
        }
        words[COST_SEQUENCE_WORD].fetch_add(1, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{Effect, Graph, Preamp, StreamConfig};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering::Acquire;

    const RATE: u32 = 48_000;

    struct Fixture {
        path: PathBuf,
        shared: Arc<SharedFile>,
        side: CostSide,
        writer: CostWriter,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-apo-cost-tests")
                .join(format!("{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("shared.bin");
            let shared = Arc::new(SharedFile::open_or_create(&path).unwrap());
            let (side, writer) = CostSide::new(Arc::clone(&shared), RATE);
            Self {
                path,
                shared,
                side,
                writer,
            }
        }

        fn word(&self, index: usize) -> u32 {
            self.shared.block().spectrum[index].load(Acquire)
        }

        fn ask(&self) {
            self.shared.block().spectrum[COST_REQUEST_WORD].fetch_add(1, Relaxed);
        }

        /// A second of audio in 100 blocks, 6 ms of work in all, the stage taking 4 ms.
        fn work(&self) {
            let effects: Vec<Box<dyn Effect>> = vec![Box::new(Preamp::new(-3.0))];
            let graph =
                Graph::from_effects(effects, StreamConfig::new(RATE, 2)).with_nodes(vec![Some(2)]);
            self.writer.describe(&graph);
            for _ in 0..100 {
                self.writer.add_stage(0, 40_000);
                self.writer.add_block(60_000, 480);
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
        }
    }

    #[test]
    fn the_version_is_published_and_idle_does_nothing() {
        let mut fixture = Fixture::new("idle");
        assert_eq!(fixture.word(COST_VERSION_WORD), COST_VERSION);
        let start = Instant::now();
        fixture.side.tick(start);
        fixture.side.tick(start + Duration::from_secs(5));
        assert_eq!(fixture.word(COST_SEQUENCE_WORD), 0);
        assert!(!fixture.writer.wanted());
    }

    #[test]
    fn a_request_turns_timing_on_and_the_shares_follow_the_work() {
        let mut fixture = Fixture::new("shares");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        assert!(fixture.writer.wanted());
        fixture.work();
        fixture.side.tick(start + EVERY);

        assert_eq!(fixture.word(COST_SEQUENCE_WORD), 1);
        assert_eq!(fixture.word(COST_STAGE_COUNT_WORD), 1);
        // 6 ms of work for 1.0 s of audio is 0.6 %, the stage 0.4 %.
        assert_eq!(fixture.word(COST_TOTAL_PPM_WORD), 6_000);
        assert_eq!(fixture.word(COST_STAGES_WORD), 3);
        assert_eq!(fixture.word(COST_STAGES_WORD + 1), 4_000);
        assert_eq!(fixture.word(COST_WORST_US_WORD), 60);
        assert_eq!(fixture.word(COST_BLOCK_US_WORD), 10_000);
        assert_eq!(fixture.word(COST_LATENCY_WORD), 0);
        // The stages past the last one are zeroed.
        assert_eq!(fixture.word(COST_STAGES_WORD + COST_WORDS_PER_STAGE), 0);
    }

    #[test]
    fn it_computes_at_most_every_half_second_and_skips_a_stream_without_blocks() {
        let mut fixture = Fixture::new("rate");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        fixture.work();
        fixture.side.tick(start + Duration::from_millis(100));
        assert_eq!(fixture.word(COST_SEQUENCE_WORD), 0, "too soon");
        fixture.side.tick(start + EVERY);
        assert_eq!(fixture.word(COST_SEQUENCE_WORD), 1);
        fixture.ask();
        fixture.side.tick(start + EVERY * 2);
        assert_eq!(
            fixture.word(COST_SEQUENCE_WORD),
            1,
            "no audio, no new figures"
        );
    }

    #[test]
    fn the_request_expires_and_can_be_made_again() {
        let mut fixture = Fixture::new("expiry");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        assert!(fixture.writer.wanted());
        fixture.side.tick(start + Duration::from_secs(3));
        assert!(!fixture.writer.wanted());
        fixture.ask();
        fixture.side.tick(start + Duration::from_secs(4));
        assert!(fixture.writer.wanted());
    }

    #[test]
    fn the_layout_and_the_engine_agree_on_how_many_stages() {
        assert_eq!(COST_MAX_STAGES, sfx_engine::MAX_STAGES);
    }
}
