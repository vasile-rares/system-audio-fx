//! The path that takes samples to the spectrum (D-83): the audio thread copies the mono sum of
//! what goes into the chain and what comes out of it into two rings, only while someone wants a
//! spectrum; the control thread reads them. No locks, no allocation after `spectrum_tap`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Relaxed, Release};

use rtrb::{Consumer, Producer, RingBuffer};
use sfx_dsp::spectrum::FFT_SIZE;

/// Samples each ring holds: a few windows, so a slow control thread loses nothing.
const RING_SAMPLES: usize = 4 * FFT_SIZE;

/// Creates the two ends: the writer goes to the audio thread, the reader stays on the control
/// thread.
pub fn spectrum_tap() -> (TapWriter, TapReader) {
    let (input_writer, input_reader) = RingBuffer::new(RING_SAMPLES);
    let (output_writer, output_reader) = RingBuffer::new(RING_SAMPLES);
    let wanted = Arc::new(AtomicBool::new(false));
    (
        TapWriter {
            input: input_writer,
            output: output_writer,
            wanted: Arc::clone(&wanted),
        },
        TapReader {
            input: History::new(input_reader),
            output: History::new(output_reader),
            wanted,
        },
    )
}

/// The audio thread's end.
#[derive(Debug)]
pub struct TapWriter {
    input: Producer<f32>,
    output: Producer<f32>,
    wanted: Arc<AtomicBool>,
}

impl TapWriter {
    /// One relaxed load: cheap enough to ask on every block.
    pub fn wanted(&self) -> bool {
        self.wanted.load(Relaxed)
    }

    /// Copies the mono sum of an interleaved block that is about to enter the chain.
    pub fn push_input(&mut self, block: &[f32], channels: usize) {
        push_mono(&mut self.input, block, channels);
    }

    /// Copies the mono sum of the block the chain produced.
    pub fn push_output(&mut self, block: &[f32], channels: usize) {
        push_mono(&mut self.output, block, channels);
    }
}

fn push_mono(ring: &mut Producer<f32>, block: &[f32], channels: usize) {
    if channels == 0 {
        return;
    }
    for frame in block.chunks_exact(channels) {
        let mono = frame.iter().sum::<f32>() / channels as f32;
        // A sample that is not a number would poison the analysis: it counts as silence.
        let mono = if mono.is_finite() { mono } else { 0.0 };
        if ring.push(mono).is_err() {
            return;
        }
    }
}

/// The last `FFT_SIZE` samples of one signal, kept as a circle.
#[derive(Debug)]
struct History {
    ring: Consumer<f32>,
    samples: Vec<f32>,
    next: usize,
    filled: usize,
}

impl History {
    fn new(ring: Consumer<f32>) -> Self {
        Self {
            ring,
            samples: vec![0.0; FFT_SIZE],
            next: 0,
            filled: 0,
        }
    }

    fn drain(&mut self) {
        while let Ok(sample) = self.ring.pop() {
            self.samples[self.next] = sample;
            self.next = (self.next + 1) % FFT_SIZE;
            self.filled = (self.filled + 1).min(FFT_SIZE);
        }
    }

    fn forget(&mut self) {
        self.drain();
        self.samples.fill(0.0);
        self.filled = 0;
    }

    /// The history, oldest sample first, into `out` (`FFT_SIZE` long).
    fn copy_to(&self, out: &mut [f32]) {
        let (older, newer) = self.samples.split_at(self.next);
        if let Some(tail) = out.get_mut(..newer.len()) {
            tail.copy_from_slice(newer);
        }
        if let Some(head) = out.get_mut(newer.len()..) {
            head.copy_from_slice(older);
        }
    }
}

/// The control thread's end.
#[derive(Debug)]
pub struct TapReader {
    input: History,
    output: History,
    wanted: Arc<AtomicBool>,
}

impl TapReader {
    /// Tells the audio thread whether to copy. Turning it on starts from silence, so an old
    /// window is never shown as new.
    pub fn set_wanted(&mut self, wanted: bool) {
        let was = self.wanted.swap(wanted, Release);
        if wanted && !was {
            self.input.forget();
            self.output.forget();
        }
        if !wanted {
            self.input.drain();
            self.output.drain();
        }
    }

    /// Takes what the audio thread has written since the last call.
    pub fn drain(&mut self) {
        self.input.drain();
        self.output.drain();
    }

    /// Samples of the shorter history, up to `FFT_SIZE`: below that the window starts with
    /// silence.
    pub fn filled(&self) -> usize {
        self.input.filled.min(self.output.filled)
    }

    /// The last `FFT_SIZE` samples of each signal, oldest first.
    pub fn copy_windows(&self, input: &mut [f32], output: &mut [f32]) {
        self.input.copy_to(input);
        self.output.copy_to(output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows(reader: &TapReader) -> (Vec<f32>, Vec<f32>) {
        let (mut input, mut output) = (vec![9.0; FFT_SIZE], vec![9.0; FFT_SIZE]);
        reader.copy_windows(&mut input, &mut output);
        (input, output)
    }

    #[test]
    fn the_writer_copies_the_mono_sum_and_the_reader_gets_the_latest_window() {
        let (mut writer, mut reader) = spectrum_tap();
        reader.set_wanted(true);
        assert!(writer.wanted());
        writer.push_input(&[1.0, 0.0, 0.5, 0.5], 2);
        writer.push_output(&[0.2, 0.2], 2);
        reader.drain();
        let (input, output) = windows(&reader);
        assert_eq!(&input[FFT_SIZE - 2..], [0.5, 0.5]);
        assert_eq!(output[FFT_SIZE - 1], 0.2);
        assert_eq!(input[0], 0.0);
        assert_eq!(reader.filled(), 1);
    }

    #[test]
    fn the_window_keeps_the_newest_samples_in_order_after_wrapping() {
        let (mut writer, mut reader) = spectrum_tap();
        reader.set_wanted(true);
        let total = FFT_SIZE + 100;
        let signal: Vec<f32> = (0..total).map(|n| n as f32).collect();
        for chunk in signal.chunks(500) {
            writer.push_input(chunk, 1);
            writer.push_output(chunk, 1);
            reader.drain();
        }
        let (input, _) = windows(&reader);
        assert_eq!(input[0], 100.0);
        assert_eq!(input[FFT_SIZE - 1], (total - 1) as f32);
        assert_eq!(reader.filled(), FFT_SIZE);
    }

    #[test]
    fn a_sample_that_is_not_a_number_is_copied_as_silence() {
        let (mut writer, mut reader) = spectrum_tap();
        reader.set_wanted(true);
        writer.push_input(&[f32::NAN, 1.0, f32::INFINITY, 1.0], 2);
        reader.drain();
        let (input, _) = windows(&reader);
        assert_eq!(&input[FFT_SIZE - 2..], [0.0, 0.0]);
    }

    #[test]
    fn turning_it_on_again_starts_from_silence() {
        let (mut writer, mut reader) = spectrum_tap();
        reader.set_wanted(true);
        writer.push_input(&[1.0; 100], 1);
        writer.push_output(&[1.0; 100], 1);
        reader.drain();
        reader.set_wanted(false);
        assert!(!writer.wanted());
        reader.set_wanted(true);
        assert_eq!(reader.filled(), 0);
        let (input, _) = windows(&reader);
        assert!(input.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_full_ring_drops_samples_instead_of_blocking() {
        let (mut writer, _reader) = spectrum_tap();
        writer.push_input(&vec![0.5; RING_SAMPLES * 2], 1);
    }
}
