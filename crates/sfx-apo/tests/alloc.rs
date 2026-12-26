//! The audio thread never allocates or frees memory (crates/CLAUDE.md). `Processor::process` is
//! what `APOProcess` calls; every call here is counted, while the control thread (not counted)
//! does what a tray would make it do: live values, new config files, a window asking for the
//! spectrum and the cost figures.
//!
//! Not covered: the block in which an effect panics (the panic itself allocates, once, and the
//! APO passes the audio through from then on).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod alloc_counter;

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::thread;
use std::time::{Duration, Instant};

use alloc_counter::counting;
use sfx_apo::engine::EngineEffect;
use sfx_apo::processor::{Format, Mode, Processor};
use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    COST_REQUEST_WORD, COST_SEQUENCE_WORD, MODE_ACTIVE, MODE_BYPASS, SPECTRUM_REQUEST_WORD,
    SPECTRUM_SEQUENCE_WORD, key_hash,
};

const BLOCK_FRAMES: usize = 480;
/// More than the runner takes in one piece.
const LONG_FRAMES: usize = 10_000;
const LEVEL: f32 = 0.5;

/// A preamp, an EQ that leaves a constant signal alone, and a balance that leaves one side
/// alone: the louder output sample is the input times the preamp's gain.
fn chain(preamp_db: f32) -> String {
    format!(
        r#"{{ "version": 1, "headroom": "off", "chain": [
             {{ "type": "preamp", "id": "pre", "gain_db": {preamp_db} }},
             {{ "type": "eq", "id": "eq",
                "bands": [ {{ "type": "peaking", "freq": 1000, "gain_db": 3, "q": 1.0 }} ] }},
             {{ "type": "balance", "balance": 0.2 }} ] }}"#
    )
}

struct Rig {
    dir: PathBuf,
    processor: Processor,
    /// The tray's view of the shared memory.
    tray: SharedFile,
    block: Vec<f32>,
    allocations: u64,
}

impl Rig {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("sfx-apo-alloc-tests-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), chain(-6.0206)).unwrap();
        let effect = EngineEffect::new(dir.join("config.json"))
            .with_live_file(dir.join("live.bin"))
            .with_poll_interval(Duration::from_millis(10));
        let mut processor = Processor::new(Box::new(effect));
        let mode = processor.configure(Format {
            sample_rate: 48_000,
            channels: 2,
            is_float32: true,
        });
        assert_eq!(mode, Mode::Active);
        let tray = SharedFile::open_or_create(&dir.join("live.bin")).unwrap();
        Self {
            dir,
            processor,
            tray,
            block: vec![0.0; LONG_FRAMES * 2],
            allocations: 0,
        }
    }

    /// One block of a constant `level`; returns the louder sample of the last frame.
    fn block(&mut self, level: f32, frames: usize) -> f32 {
        // A window is open: it keeps asking.
        let words = &self.tray.block().spectrum;
        words[SPECTRUM_REQUEST_WORD].fetch_add(1, Relaxed);
        words[COST_REQUEST_WORD].fetch_add(1, Relaxed);

        let samples = &mut self.block[..frames * 2];
        samples.fill(level);
        let processor = &mut self.processor;
        self.allocations += counting(|| processor.process(samples));
        samples[samples.len() - 2].max(samples[samples.len() - 1])
    }

    /// Processes blocks until `done` says the control thread's work has arrived.
    fn until(&mut self, what: &str, level: f32, done: impl Fn(&Self, f32) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.block(level, BLOCK_FRAMES);
            if done(self, out) {
                return;
            }
            assert!(Instant::now() < deadline, "never happened: {what} ({out})");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn check(&self, during: &str) {
        assert_eq!(
            self.allocations, 0,
            "allocator calls on the audio thread, up to: {during}"
        );
    }

    fn write_config(&self, text: &str) {
        fs::write(self.dir.join("config.json"), text).unwrap();
    }

    fn word(&self, index: usize) -> u32 {
        self.tray.block().spectrum[index].load(Acquire)
    }

    fn mode(&self) -> u32 {
        self.tray.block().status.mode.load(Acquire)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.processor.release();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn the_counter_sees_an_allocation_and_a_free() {
    let calls = counting(|| drop(black_box(Vec::<u8>::with_capacity(64))));
    assert_eq!(calls, 2);
}

#[test]
fn processing_never_touches_the_allocator() {
    let mut rig = Rig::new();

    // The spectrum and the cost figures are on for everything that follows.
    rig.until("spectrum and cost figures", LEVEL, |rig, out| {
        near(out, 0.25) && rig.word(SPECTRUM_SEQUENCE_WORD) > 0 && rig.word(COST_SEQUENCE_WORD) > 0
    });
    rig.check("steady processing with a window open");

    let live = &rig.tray.block().live;
    live.set(key_hash("pre.gain_db"), -12.0412).unwrap();
    live.set(key_hash("eq.band0.gain_db"), 6.0).unwrap();
    rig.until("the live values", LEVEL, |_, out| near(out, 0.125));
    rig.check("live values");

    // Another gain under another id, so the live value above no longer applies.
    rig.write_config(&chain(-20.0).replace(r#""id": "pre""#, r#""id": "other""#));
    rig.until("the new config", LEVEL, |_, out| near(out, 0.05));
    rig.check("a new graph, its crossfade and the old one's return");

    for _ in 0..20 {
        rig.block(0.0, BLOCK_FRAMES);
    }
    assert!(near(rig.block(LEVEL, BLOCK_FRAMES), 0.05));
    rig.check("silence and the sound after it");

    assert!(near(rig.block(LEVEL, LONG_FRAMES), 0.05));
    rig.check("a block longer than the runner's buffers");

    assert!(rig.block(f32::NAN, BLOCK_FRAMES).is_nan());
    rig.check("input that is not a number");

    // +20 dB on 0.5 is beyond the peak limit: the runner trips to bypass. The new generation
    // says the tray has saved, so the live values above are dropped.
    rig.write_config(&chain(20.0));
    rig.tray.block().header.generation.fetch_add(1, Release);
    rig.until("the trip", LEVEL, |rig, out| {
        rig.mode() == MODE_BYPASS && near(out, LEVEL)
    });
    rig.check("the trip to bypass");

    rig.write_config(&chain(-6.0));
    rig.until("the recovery", LEVEL, |rig, out| {
        rig.mode() == MODE_ACTIVE && near(out, 0.2506)
    });
    for _ in 0..10 {
        rig.block(LEVEL, BLOCK_FRAMES);
    }
    rig.check("the recovery from bypass");
    assert_eq!(rig.processor.mode(), Mode::Active);
}
