//! The engine's side of the spectrum (D-83): while the tray's request counter moves, read what the
//! audio thread copied, analyse it and write the bands into the shared memory. Runs on the control
//! thread only.

use std::sync::Arc;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::time::{Duration, Instant};

use sfx_dsp::spectrum::{BandAnalyzer, FFT_SIZE};
use sfx_engine::{TapReader, TapWriter, spectrum_tap};
use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    SPECTRUM_BANDS, SPECTRUM_INPUT_WORD, SPECTRUM_LOW_HZ, SPECTRUM_OUTPUT_WORD,
    SPECTRUM_PER_OCTAVE, SPECTRUM_REQUEST_WORD, SPECTRUM_SEQUENCE_WORD, SPECTRUM_VERSION,
    SPECTRUM_VERSION_WORD,
};

/// A request is good for this long; a window that is closed or frozen stops costing CPU.
const WANTED_FOR: Duration = Duration::from_secs(1);
/// New bands this often: 20 a second is as fast as the window can ask.
const EVERY: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub struct SpectrumSide {
    shared: Arc<SharedFile>,
    reader: TapReader,
    analyzer: BandAnalyzer,
    last_request: u32,
    requested_at: Option<Instant>,
    computed_at: Option<Instant>,
    wanted: bool,
    input: Vec<f32>,
    output: Vec<f32>,
    bands: Vec<f32>,
}

impl SpectrumSide {
    /// The side for one stream and the writer the audio thread copies through.
    pub fn new(shared: Arc<SharedFile>, sample_rate: u32) -> (Self, TapWriter) {
        let (writer, reader) = spectrum_tap();
        let words = &shared.block().spectrum;
        words[SPECTRUM_VERSION_WORD].store(SPECTRUM_VERSION, Release);
        let side = Self {
            last_request: words[SPECTRUM_REQUEST_WORD].load(Relaxed),
            shared,
            reader,
            analyzer: BandAnalyzer::new(
                sample_rate,
                SPECTRUM_LOW_HZ,
                SPECTRUM_PER_OCTAVE,
                SPECTRUM_BANDS,
            ),
            requested_at: None,
            computed_at: None,
            wanted: false,
            input: vec![0.0; FFT_SIZE],
            output: vec![0.0; FFT_SIZE],
            bands: vec![0.0; SPECTRUM_BANDS],
        };
        (side, writer)
    }

    pub fn tick(&mut self, now: Instant) {
        let words = &self.shared.block().spectrum;
        let request = words[SPECTRUM_REQUEST_WORD].load(Relaxed);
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
            self.computed_at = None;
        }
        if !wanted {
            return;
        }
        self.reader.drain();
        if self
            .computed_at
            .is_some_and(|at| now.saturating_duration_since(at) < EVERY)
        {
            return;
        }
        self.computed_at = Some(now);
        self.reader.copy_windows(&mut self.input, &mut self.output);
        self.analyzer.analyze(&self.input, &mut self.bands);
        write(words, SPECTRUM_INPUT_WORD, &self.bands);
        self.analyzer.analyze(&self.output, &mut self.bands);
        write(words, SPECTRUM_OUTPUT_WORD, &self.bands);
        words[SPECTRUM_SEQUENCE_WORD].fetch_add(1, Release);
    }
}

fn write(words: &[std::sync::atomic::AtomicU32], first: usize, bands: &[f32]) {
    for (word, level) in words[first..].iter().zip(bands) {
        word.store(level.to_bits(), Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering::Acquire;

    struct Fixture {
        path: PathBuf,
        shared: Arc<SharedFile>,
        side: SpectrumSide,
        writer: TapWriter,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-apo-spectrum-tests")
                .join(format!("{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("shared.bin");
            let shared = Arc::new(SharedFile::open_or_create(&path).unwrap());
            let (side, writer) = SpectrumSide::new(Arc::clone(&shared), 48_000);
            Self {
                path,
                shared,
                side,
                writer,
            }
        }

        fn words(&self) -> &[std::sync::atomic::AtomicU32] {
            &self.shared.block().spectrum
        }

        fn ask(&self) {
            self.words()[SPECTRUM_REQUEST_WORD].fetch_add(1, Release);
        }

        fn band(&self, first: usize, band: usize) -> f32 {
            f32::from_bits(self.words()[first + band].load(Acquire))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    /// A 1 kHz sine of amplitude 0.5, as interleaved stereo.
    fn tone(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let s = 0.5 * (2.0 * std::f32::consts::PI * 996.09375 * n as f32 / 48_000.0).sin();
                [s, s]
            })
            .collect()
    }

    #[test]
    fn the_engine_says_it_has_a_spectrum() {
        let fixture = Fixture::new("version");
        assert_eq!(
            fixture.words()[SPECTRUM_VERSION_WORD].load(Acquire),
            SPECTRUM_VERSION
        );
    }

    #[test]
    fn nothing_is_computed_until_a_window_asks() {
        let mut fixture = Fixture::new("idle");
        let now = Instant::now();
        fixture.side.tick(now);
        fixture.side.tick(now + Duration::from_millis(500));
        assert!(!fixture.writer.wanted());
        assert_eq!(fixture.words()[SPECTRUM_SEQUENCE_WORD].load(Acquire), 0);
    }

    #[test]
    fn a_request_turns_the_tap_on_and_the_bands_follow_the_audio() {
        let mut fixture = Fixture::new("bands");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        assert!(fixture.writer.wanted());

        let block = tone(FFT_SIZE);
        fixture.writer.push_input(&block, 2);
        fixture
            .writer
            .push_output(&block.iter().map(|s| s * 0.5).collect::<Vec<_>>(), 2);
        fixture.side.tick(start + Duration::from_millis(60));

        // One set of bands when the request came (silence), one with the tone.
        assert_eq!(fixture.words()[SPECTRUM_SEQUENCE_WORD].load(Acquire), 2);
        // 996 Hz is band 68 (20 Hz * 2^(68/12) = 1015 Hz, edges 986 to 1045 Hz), and the output is half as loud (-6 dB).
        let input = fixture.band(SPECTRUM_INPUT_WORD, 68);
        let output = fixture.band(SPECTRUM_OUTPUT_WORD, 68);
        assert!((input - -6.02).abs() < 0.5, "{input}");
        assert!((output - input + 6.02).abs() < 0.3, "{input} {output}");
        assert!(fixture.band(SPECTRUM_INPUT_WORD, 10) < -70.0);
    }

    #[test]
    fn bands_are_not_recomputed_faster_than_twenty_times_a_second() {
        let mut fixture = Fixture::new("rate");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        fixture.side.tick(start + Duration::from_millis(10));
        fixture.side.tick(start + Duration::from_millis(20));
        assert_eq!(fixture.words()[SPECTRUM_SEQUENCE_WORD].load(Acquire), 1);
        fixture.side.tick(start + Duration::from_millis(60));
        assert_eq!(fixture.words()[SPECTRUM_SEQUENCE_WORD].load(Acquire), 2);
    }

    #[test]
    fn a_request_that_is_not_renewed_turns_the_tap_off_after_a_second() {
        let mut fixture = Fixture::new("expire");
        let start = Instant::now();
        fixture.ask();
        fixture.side.tick(start);
        fixture.side.tick(start + Duration::from_millis(900));
        assert!(fixture.writer.wanted());
        fixture.side.tick(start + Duration::from_millis(1_100));
        assert!(!fixture.writer.wanted());
        // Asking again brings it back.
        fixture.ask();
        fixture.side.tick(start + Duration::from_millis(1_200));
        assert!(fixture.writer.wanted());
    }
}
