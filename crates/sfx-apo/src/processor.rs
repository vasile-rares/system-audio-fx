use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use sfx_engine::{AudioBuffer, Effect, StreamConfig};

/// Most channels the APO processes (7.1). More than that passes through untouched.
pub const MAX_CHANNELS: usize = 8;

/// The audio format Windows negotiates for the APO, reduced to what we care about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: usize,
    /// Interleaved 32-bit float, the only sample type the engine processes.
    pub is_float32: bool,
}

impl Format {
    pub fn is_supported(&self) -> bool {
        self.is_float32 && self.sample_rate > 0 && (1..=MAX_CHANNELS).contains(&self.channels)
    }
}

/// What `Processor::process` does with the next block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `configure` has not been called yet: blocks pass through.
    NotConfigured,
    /// The effect runs on every block.
    Active,
    /// The negotiated format is not one we handle: blocks pass through.
    UnsupportedFormat,
    /// The effect panicked once: blocks pass through until the APO instance is recreated.
    Faulted,
}

/// Runs one effect on the blocks Windows hands to the APO, and falls back to bypass on
/// anything unexpected (design principle 1: audio never stops because of this app).
///
/// Bypass means "leave the block as it is". The caller (the COM layer) has already copied the
/// input into the output buffer, so an untouched block is exactly the unprocessed sound.
pub struct Processor {
    effect: Box<dyn Effect>,
    /// `None` until `configure` has accepted a format.
    config: Option<StreamConfig>,
    unsupported: bool,
    /// Sticky; atomic so any thread can read it without a lock.
    faulted: AtomicBool,
    /// Blocks left before the injected panic (M2 step 4); only in `fault-injection` builds.
    #[cfg(feature = "fault-injection")]
    blocks_until_panic: u32,
}

/// With `fault-injection`, the effect panics on the block after this many (about 10 s).
#[cfg(feature = "fault-injection")]
pub const FAULT_AFTER_BLOCKS: u32 = 1_000;

impl fmt::Debug for Processor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Processor")
            .field("mode", &self.mode())
            .finish_non_exhaustive()
    }
}

impl Processor {
    pub fn new(effect: Box<dyn Effect>) -> Self {
        Self {
            effect,
            config: None,
            unsupported: false,
            faulted: AtomicBool::new(false),
            #[cfg(feature = "fault-injection")]
            blocks_until_panic: FAULT_AFTER_BLOCKS,
        }
    }

    pub fn mode(&self) -> Mode {
        if self.faulted.load(Ordering::Relaxed) {
            Mode::Faulted
        } else if self.unsupported {
            Mode::UnsupportedFormat
        } else if self.config.is_some() {
            Mode::Active
        } else {
            Mode::NotConfigured
        }
    }

    /// Called when Windows locks the APO for processing (`LockForProcess`), not on the audio
    /// thread's hot path, so the effect may allocate here. A fault is never cleared.
    pub fn configure(&mut self, format: Format) -> Mode {
        if !format.is_supported() {
            self.config = None;
            self.unsupported = true;
            return self.mode();
        }

        let config = StreamConfig::new(format.sample_rate, format.channels);
        let effect = &mut self.effect;
        match catch_unwind(AssertUnwindSafe(|| effect.prepare(config))) {
            Ok(()) => {
                self.config = Some(config);
                self.unsupported = false;
            }
            Err(_) => self.fault(),
        }
        self.mode()
    }

    /// Processes one block in place. Never panics and never allocates when the effect does not.
    ///
    /// A block that does not fill whole frames is left alone. If the effect panics, the block
    /// is left half processed (the one glitch we accept) and every later block passes through.
    pub fn process(&mut self, samples: &mut [f32]) {
        if self.mode() != Mode::Active {
            return;
        }
        let Some(config) = self.config else {
            return;
        };
        #[cfg(feature = "fault-injection")]
        let inject = {
            self.blocks_until_panic = self.blocks_until_panic.saturating_sub(1);
            self.blocks_until_panic == 0
        };
        let effect = &mut self.effect;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(feature = "fault-injection")]
            if inject {
                panic!("fault injection: deliberate panic in the effect");
            }
            if let Ok(mut buf) = AudioBuffer::new(samples, config.channels) {
                effect.process(&mut buf);
            }
        }));
        if outcome.is_err() {
            self.fault();
        }
    }

    /// Called when Windows unlocks the APO: lets the effect free what only streaming needs
    /// (the config watcher thread). Blocks pass through until the next `configure`.
    pub fn release(&mut self) {
        let effect = &mut self.effect;
        if catch_unwind(AssertUnwindSafe(|| effect.release())).is_err() {
            self.fault();
        }
        self.config = None;
    }

    /// The effect panicked: pass blocks through from now on, and let the effect say so.
    fn fault(&mut self) {
        self.faulted.store(true, Ordering::Relaxed);
        let effect = &mut self.effect;
        let _ = catch_unwind(AssertUnwindSafe(|| effect.on_fault()));
    }

    /// For the COM layer: something outside the effect went wrong (a panic in the glue).
    pub fn mark_faulted(&self) {
        self.faulted.store(true, Ordering::Relaxed);
    }

    /// Latency in frames to report to Windows.
    pub fn latency_frames(&self) -> usize {
        self.effect.latency_samples()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{ParamInfo, Preamp};

    const STEREO_48K: Format = Format {
        sample_rate: 48_000,
        channels: 2,
        is_float32: true,
    };

    /// -12 dB as a linear factor.
    const MINUS_12_DB: f32 = 0.251_188_64;

    fn active_processor() -> Processor {
        let mut p = Processor::new(Box::new(Preamp::new(-12.0)));
        assert_eq!(p.configure(STEREO_48K), Mode::Active);
        p
    }

    /// An effect that panics on the first block, or while preparing.
    struct Bomb {
        panic_in_prepare: bool,
    }

    impl Effect for Bomb {
        fn prepare(&mut self, _config: StreamConfig) {
            assert!(!self.panic_in_prepare, "boom in prepare");
        }

        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }

        fn set_param(&mut self, _index: usize, _value: f32) {}

        fn process(&mut self, _buf: &mut AudioBuffer<'_>) {
            panic!("boom in process");
        }
    }

    #[test]
    fn supported_formats() {
        let ok = |sample_rate, channels, is_float32| {
            Format {
                sample_rate,
                channels,
                is_float32,
            }
            .is_supported()
        };
        assert!(ok(48_000, 2, true));
        assert!(ok(44_100, 1, true));
        assert!(ok(192_000, 8, true));
        assert!(!ok(48_000, 2, false), "integer samples");
        assert!(!ok(48_000, 0, true), "no channels");
        assert!(!ok(48_000, 9, true), "too many channels");
        assert!(!ok(0, 2, true), "no sample rate");
    }

    #[test]
    fn starts_not_configured_and_passes_audio_through() {
        let mut p = Processor::new(Box::new(Preamp::new(-12.0)));
        assert_eq!(p.mode(), Mode::NotConfigured);

        let mut data = [0.5_f32, -0.5];
        p.process(&mut data);
        assert_eq!(data, [0.5, -0.5]);
    }

    #[test]
    fn active_processor_applies_the_effect() {
        let mut p = active_processor();
        let mut data = [1.0_f32, -1.0, 0.5, -0.5];
        p.process(&mut data);
        for (out, expected) in data.iter().zip([1.0, -1.0, 0.5, -0.5]) {
            let want = expected * MINUS_12_DB;
            assert!((out - want).abs() < 1e-5, "{out} vs {want}");
        }
    }

    #[test]
    fn unsupported_format_means_bypass() {
        let mut p = Processor::new(Box::new(Preamp::new(-12.0)));
        let integer = Format {
            is_float32: false,
            ..STEREO_48K
        };
        assert_eq!(p.configure(integer), Mode::UnsupportedFormat);

        let mut data = [0.5_f32, -0.5];
        p.process(&mut data);
        assert_eq!(data, [0.5, -0.5]);
    }

    #[test]
    fn a_later_supported_format_leaves_bypass() {
        let mut p = Processor::new(Box::new(Preamp::new(-12.0)));
        let integer = Format {
            is_float32: false,
            ..STEREO_48K
        };
        p.configure(integer);
        assert_eq!(p.configure(STEREO_48K), Mode::Active);
    }

    #[test]
    fn a_block_that_is_not_whole_frames_is_left_alone() {
        let mut p = active_processor();
        let mut data = [0.5_f32, -0.5, 0.25];
        p.process(&mut data);
        assert_eq!(data, [0.5, -0.5, 0.25]);
        assert_eq!(p.mode(), Mode::Active, "a bad block is not a fault");
    }

    #[test]
    fn an_empty_block_is_fine() {
        let mut p = active_processor();
        p.process(&mut []);
        assert_eq!(p.mode(), Mode::Active);
    }

    #[test]
    fn silence_in_silence_out() {
        let mut p = active_processor();
        let mut data = [0.0_f32; 64];
        p.process(&mut data);
        assert!(data.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_panic_in_process_is_caught_and_later_blocks_pass_through() {
        let mut p = Processor::new(Box::new(Bomb {
            panic_in_prepare: false,
        }));
        assert_eq!(p.configure(STEREO_48K), Mode::Active);

        let mut data = [0.5_f32, -0.5];
        p.process(&mut data);
        assert_eq!(p.mode(), Mode::Faulted);

        let mut next = [0.25_f32, -0.25];
        p.process(&mut next);
        assert_eq!(next, [0.25, -0.25]);
    }

    /// Panics in `process` and counts the times it was told about the fault.
    struct Telltale(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Effect for Telltale {
        fn prepare(&mut self, _config: StreamConfig) {}

        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }

        fn set_param(&mut self, _index: usize, _value: f32) {}

        fn on_fault(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn process(&mut self, _buf: &mut AudioBuffer<'_>) {
            panic!("boom in process");
        }
    }

    #[test]
    fn the_effect_is_told_once_that_it_faulted() {
        let told = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut p = Processor::new(Box::new(Telltale(told.clone())));
        p.configure(STEREO_48K);
        p.process(&mut [0.5_f32, -0.5]);
        p.process(&mut [0.5_f32, -0.5]);
        assert_eq!(p.mode(), Mode::Faulted);
        assert_eq!(told.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_panic_in_prepare_is_caught() {
        let mut p = Processor::new(Box::new(Bomb {
            panic_in_prepare: true,
        }));
        assert_eq!(p.configure(STEREO_48K), Mode::Faulted);
    }

    #[test]
    fn a_fault_survives_reconfiguration() {
        let mut p = Processor::new(Box::new(Bomb {
            panic_in_prepare: false,
        }));
        p.configure(STEREO_48K);
        p.process(&mut [0.0_f32; 2]);
        assert_eq!(p.configure(STEREO_48K), Mode::Faulted);
    }

    #[cfg(feature = "fault-injection")]
    #[test]
    fn the_injected_panic_leaves_bypass_behind() {
        let mut p = active_processor();
        let mut block = [0.5_f32; 4];
        for _ in 0..FAULT_AFTER_BLOCKS - 1 {
            p.process(&mut block);
        }
        assert_eq!(p.mode(), Mode::Active);
        p.process(&mut block);
        assert_eq!(p.mode(), Mode::Faulted);
        let mut after = [0.5_f32; 4];
        p.process(&mut after);
        assert_eq!(after, [0.5; 4], "bypass leaves the block untouched");
    }

    #[test]
    fn releasing_lets_the_effect_go_and_passes_blocks_through_until_the_next_configure() {
        let mut p = active_processor();
        p.release();
        assert_eq!(p.mode(), Mode::NotConfigured);
        let mut data = [0.5_f32, -0.5];
        p.process(&mut data);
        assert_eq!(data, [0.5, -0.5]);
        assert_eq!(p.configure(STEREO_48K), Mode::Active);
    }

    #[test]
    fn a_panic_in_release_is_caught() {
        struct BadRelease;
        impl Effect for BadRelease {
            fn prepare(&mut self, _config: StreamConfig) {}
            fn release(&mut self) {
                panic!("boom in release");
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn set_param(&mut self, _index: usize, _value: f32) {}
            fn process(&mut self, _buf: &mut AudioBuffer<'_>) {}
        }
        let mut p = Processor::new(Box::new(BadRelease));
        p.configure(STEREO_48K);
        p.release();
        assert_eq!(p.mode(), Mode::Faulted);
    }

    #[test]
    fn latency_comes_from_the_effect() {
        assert_eq!(active_processor().latency_frames(), 0);
    }
}
