//! The engine's side of the shared memory (D-46, D-47): it tells the tray how the stream is
//! doing and notices the live values the tray writes.
//!
//! Everything here runs on the control thread (the watcher), never on the audio thread.

use std::path::Path;

use std::sync::Arc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::time::Instant;

use sfx_engine::{CostWriter, Levels, RunnerStats, StreamConfig, TapWriter};
use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    LiveCursor, METER_CHANNELS, MODE_ACTIVE, MODE_BYPASS, MODE_FAULTED, MODE_STOPPED,
};

use crate::cost::CostSide;
use crate::log;
use crate::spectrum::SpectrumSide;

/// An open shared file for one locked stream.
#[derive(Debug)]
pub struct LiveLink {
    shared: Arc<SharedFile>,
    cursor: LiveCursor,
    /// The tray's `generation` as last seen (D-47): a different value means "drop the live
    /// values".
    generation: u32,
    /// Computes the bands while a window asks (D-83).
    spectrum: SpectrumSide,
    /// The audio thread's end of the spectrum; taken once, by the runner.
    tap: Option<TapWriter>,
    /// Reads the timings while a window asks (D-85).
    cost: CostSide,
    /// The audio thread's end of the timings; taken once, by the runner.
    cost_tap: Option<CostWriter>,
}

/// The audio thread's way into the shared memory: atomic stores only, no allocation, no lock.
#[derive(Debug, Clone)]
pub struct Publisher {
    shared: Arc<SharedFile>,
}

impl Publisher {
    /// The effect panicked: say so (the tray shows "Faulted"). Atomic store only.
    pub fn mark_faulted(&self) {
        self.shared.block().status.mode.store(MODE_FAULTED, Release);
    }

    /// Writes the levels of the last block and the counters, and says whether the chain is
    /// running or the audio passes unchanged. Cheap enough to call on every block.
    pub fn publish(&self, levels: &Levels, stats: &RunnerStats, tripped: bool) {
        let block = self.shared.block();
        let meters = &block.meters;
        let pairs = [
            (&meters.in_peak, &levels.in_peak),
            (&meters.in_rms, &levels.in_rms),
            (&meters.out_peak, &levels.out_peak),
            (&meters.out_rms, &levels.out_rms),
        ];
        for (shared, level) in pairs {
            for (shared, level) in shared.iter().zip(level).take(METER_CHANNELS) {
                shared.store(level.to_bits(), Relaxed);
            }
        }
        let status = &block.status;
        status.blocks.store(stats.blocks, Relaxed);
        status
            .swaps
            .store(u32::try_from(stats.swaps).unwrap_or(u32::MAX), Relaxed);
        status
            .mode
            .store(if tripped { MODE_BYPASS } else { MODE_ACTIVE }, Relaxed);
    }
}

impl LiveLink {
    /// Opens (or creates) the file and publishes the stream format and "active". `None` when it
    /// cannot be used: the engine then runs without live values, as it did before M4 (D-03).
    pub fn open(path: &Path, stream: StreamConfig) -> Option<Self> {
        let shared = match SharedFile::open_or_create(path) {
            Ok(shared) => shared,
            Err(error) => {
                log::warn(&format!(
                    "no shared memory at {}, running without live values: {error}",
                    path.display()
                ));
                return None;
            }
        };
        let shared = Arc::new(shared);
        let status = &shared.block().status;
        status.sample_rate.store(stream.sample_rate, Release);
        status
            .channels
            .store(u32::try_from(stream.channels).unwrap_or(0), Release);
        // The counters belong to this stream; the heartbeat keeps counting up so that a reader
        // can tell the engine is alive.
        status.live_seen.store(0, Release);
        status
            .config_format
            .store(sfx_engine::CONFIG_FORMAT, Release);
        status.blocks.store(0, Release);
        status.swaps.store(0, Release);
        status.mode.store(MODE_ACTIVE, Release);
        log::info(&format!("shared memory open: {}", path.display()));
        let generation = shared.block().header.generation.load(Acquire);
        let (spectrum, tap) = SpectrumSide::new(Arc::clone(&shared), stream.sample_rate);
        let (cost, cost_tap) = CostSide::new(Arc::clone(&shared), stream.sample_rate);
        Some(Self {
            shared,
            cursor: LiveCursor::new(),
            generation,
            spectrum,
            tap: Some(tap),
            cost,
            cost_tap: Some(cost_tap),
        })
    }

    /// The writer the runner copies samples through for the spectrum.
    pub fn take_spectrum_tap(&mut self) -> Option<TapWriter> {
        self.tap.take()
    }

    /// The writer the runner times its blocks and effects through.
    pub fn take_cost_tap(&mut self) -> Option<CostWriter> {
        self.cost_tap.take()
    }

    /// The handle the audio thread publishes through.
    pub fn publisher(&self) -> Publisher {
        Publisher {
            shared: Arc::clone(&self.shared),
        }
    }

    /// One look at the shared memory: raises the heartbeat, passes every new or changed live
    /// value to `on_value(key, value)` and counts it. Returns `true` when the tray raised its
    /// `generation`, which means the live values are obsolete.
    pub fn tick(&mut self, mut on_value: impl FnMut(u32, f32)) -> bool {
        let block = self.shared.block();
        block.status.heartbeat.fetch_add(1, Release);
        let mut seen = 0;
        block.live.changes(&mut self.cursor, |key, value| {
            log::debug(&format!("live value {key:#010x} = {value}"));
            seen += 1;
            on_value(key, value);
        });
        if seen > 0 {
            block.status.live_seen.fetch_add(seen, Release);
        }
        let now = Instant::now();
        self.spectrum.tick(now);
        self.cost.tick(now);
        let generation = block.header.generation.load(Acquire);
        let renewed = generation != self.generation;
        self.generation = generation;
        renewed
    }
}

impl Drop for LiveLink {
    fn drop(&mut self) {
        self.shared.block().status.mode.store(MODE_STOPPED, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{Levels, RunnerStats};
    use sfx_ipc::layout::{MODE_BYPASS, key_hash};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering::Acquire;
    use std::sync::atomic::Ordering::Release;

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-apo-live-tests")
                .join(format!("{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("live.bin")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The tray's view of the same file.
    fn tray(dir: &TempDir) -> SharedFile {
        SharedFile::open_or_create(&dir.file()).unwrap()
    }

    #[test]
    fn opening_publishes_the_stream_and_marks_the_engine_active() {
        let dir = TempDir::new("open");
        let _link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        let status = &tray.block().status;
        assert_eq!(status.mode.load(Acquire), MODE_ACTIVE);
        assert_eq!(status.sample_rate.load(Acquire), 48_000);
        assert_eq!(status.channels.load(Acquire), 2);
        assert_eq!(
            status.config_format.load(Acquire),
            sfx_engine::CONFIG_FORMAT
        );
    }

    #[test]
    fn a_faulted_engine_says_so_in_the_shared_memory() {
        let dir = TempDir::new("faulted");
        let link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        link.publisher().mark_faulted();
        let tray = tray(&dir);
        assert_eq!(
            tray.block().status.mode.load(Acquire),
            sfx_ipc::layout::MODE_FAULTED
        );
    }

    #[test]
    fn every_tick_raises_the_heartbeat() {
        let dir = TempDir::new("beat");
        let mut link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        let before = tray.block().status.heartbeat.load(Acquire);
        link.tick(|_, _| {});
        link.tick(|_, _| {});
        assert_eq!(tray.block().status.heartbeat.load(Acquire), before + 2);
    }

    #[test]
    fn each_live_change_goes_to_the_callback_once_and_is_counted() {
        let dir = TempDir::new("seen");
        let mut link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        let seen = || tray.block().status.live_seen.load(Acquire);
        let mut got = Vec::new();

        link.tick(|key, value| got.push((key, value)));
        assert!(got.is_empty());

        let key = key_hash("pre.gain_db");
        tray.block().live.set(key, -3.0).unwrap();
        link.tick(|key, value| got.push((key, value)));
        link.tick(|key, value| got.push((key, value)));
        assert_eq!(
            got,
            [(key, -3.0)],
            "the same value is not news the second time"
        );
        assert_eq!(seen(), 1);

        tray.block().live.set(key, -4.0).unwrap();
        tray.block()
            .live
            .set(key_hash("eq.band0.gain_db"), 2.0)
            .unwrap();
        link.tick(|key, value| got.push((key, value)));
        assert_eq!(got.len(), 3);
        assert_eq!(seen(), 3);
    }

    #[test]
    fn a_new_generation_is_reported_once() {
        let dir = TempDir::new("generation");
        let mut link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        assert!(!link.tick(|_, _| {}));

        tray.block().header.generation.fetch_add(1, Release);
        assert!(link.tick(|_, _| {}));
        assert!(!link.tick(|_, _| {}), "reported once");
    }

    #[test]
    fn a_generation_left_in_the_file_by_an_earlier_run_is_not_news() {
        let dir = TempDir::new("old-generation");
        tray(&dir).block().header.generation.store(7, Release);
        let mut link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        assert!(!link.tick(|_, _| {}));
    }

    #[test]
    fn the_audio_side_publishes_levels_and_counters() {
        let dir = TempDir::new("publish");
        let link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        let publisher = link.publisher();

        let mut levels = Levels::default();
        levels.in_peak[0] = 0.5;
        levels.out_rms[1] = 0.125;
        let stats = RunnerStats {
            blocks: 5,
            swaps: 2,
            ..RunnerStats::default()
        };
        publisher.publish(&levels, &stats, false);
        let block = tray.block();
        assert_eq!(f32::from_bits(block.meters.in_peak[0].load(Acquire)), 0.5);
        assert_eq!(f32::from_bits(block.meters.out_rms[1].load(Acquire)), 0.125);
        assert_eq!(block.status.blocks.load(Acquire), 5);
        assert_eq!(block.status.swaps.load(Acquire), 2);
        assert_eq!(block.status.mode.load(Acquire), MODE_ACTIVE);

        publisher.publish(&levels, &stats, true);
        assert_eq!(tray.block().status.mode.load(Acquire), MODE_BYPASS);
    }

    #[test]
    fn dropping_the_link_marks_the_engine_stopped() {
        let dir = TempDir::new("drop");
        let link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        drop(link);
        assert_eq!(tray.block().status.mode.load(Acquire), MODE_STOPPED);
    }

    #[test]
    fn a_file_that_cannot_be_opened_gives_no_link_instead_of_an_error() {
        let dir = TempDir::new("missing");
        let path = dir.0.join("no-such-folder").join("live.bin");
        assert!(LiveLink::open(&path, STEREO_48K).is_none());
    }

    #[test]
    fn a_new_stream_starts_its_counters_from_zero() {
        let dir = TempDir::new("counters");
        {
            let mut link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
            tray(&dir)
                .block()
                .live
                .set(key_hash("pre.gain_db"), 1.0)
                .unwrap();
            link.tick(|_, _| {});
            let stats = RunnerStats {
                blocks: 9,
                swaps: 4,
                ..RunnerStats::default()
            };
            link.publisher().publish(&Levels::default(), &stats, false);
        }
        let _link = LiveLink::open(&dir.file(), STEREO_48K).unwrap();
        let tray = tray(&dir);
        let status = &tray.block().status;
        assert_eq!(status.live_seen.load(Acquire), 0);
        assert_eq!(status.blocks.load(Acquire), 0);
        assert_eq!(status.swaps.load(Acquire), 0);
    }
}
