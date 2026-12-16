//! A spectrum in bands of a fraction of an octave, for the interface's before/after panel
//! (D-83). It runs on the control thread, never on the audio thread: it allocates when built
//! and works in place afterwards.

use std::f64::consts::PI;

/// Samples in one analysis window. About 85 ms at 48 kHz, 11.7 Hz between bins.
pub const FFT_SIZE: usize = 4096;
/// What a silent or unusable band reads, in dB.
pub const FLOOR_DB: f32 = -120.0;

/// Where a band's level comes from: the loudest bin inside it, or, when the band is narrower than
/// the gap between bins (the bass), a point between two bins.
#[derive(Debug, Clone, Copy)]
enum Source {
    Bins { first: usize, last: usize },
    Between { bin: usize, fraction: f32 },
    Silent,
}

/// Turns `FFT_SIZE` samples into the level of each band, in dB below full scale (a sine of
/// amplitude 1 reads 0 dB).
#[derive(Debug, Clone)]
pub struct BandAnalyzer {
    window: Vec<f32>,
    cos: Vec<f32>,
    sin: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
    amplitude: Vec<f32>,
    sources: Vec<Source>,
}

impl BandAnalyzer {
    /// `bands` bands, `per_octave` to an octave, the first one centred on `low_hz`.
    pub fn new(sample_rate: u32, low_hz: f32, per_octave: usize, bands: usize) -> Self {
        let half = FFT_SIZE / 2;
        let window = (0..FFT_SIZE)
            .map(|n| (0.5 - 0.5 * (2.0 * PI * n as f64 / FFT_SIZE as f64).cos()) as f32)
            .collect();
        let angle = |k: usize| 2.0 * PI * k as f64 / FFT_SIZE as f64;
        let bin_hz = f64::from(sample_rate) / FFT_SIZE as f64;
        let sources = (0..bands)
            .map(|band| band_source(band, low_hz, per_octave, bin_hz, half))
            .collect();
        Self {
            window,
            cos: (0..half).map(|k| angle(k).cos() as f32).collect(),
            sin: (0..half).map(|k| angle(k).sin() as f32).collect(),
            re: vec![0.0; FFT_SIZE],
            im: vec![0.0; FFT_SIZE],
            amplitude: vec![0.0; half + 1],
            sources,
        }
    }

    pub fn bands(&self) -> usize {
        self.sources.len()
    }

    /// The level of each band in `out` (as many as fit). `samples` must be `FFT_SIZE` long; a
    /// window of another length, or samples that are not numbers, read as silence.
    pub fn analyze(&mut self, samples: &[f32], out: &mut [f32]) {
        if samples.len() != FFT_SIZE {
            out.fill(FLOOR_DB);
            return;
        }
        for (n, sample) in samples.iter().enumerate() {
            let sample = if sample.is_finite() { *sample } else { 0.0 };
            self.re[n] = sample * self.window[n];
            self.im[n] = 0.0;
        }
        self.transform();
        // A sine of amplitude 1 on a bin centre gives |X| = N/4 with a Hann window.
        let scale = 4.0 / FFT_SIZE as f32;
        for (k, amplitude) in self.amplitude.iter_mut().enumerate() {
            *amplitude = self.re[k].hypot(self.im[k]) * scale;
        }
        for (level, source) in out.iter_mut().zip(&self.sources) {
            let amplitude = match *source {
                Source::Bins { first, last } => self.amplitude[first..=last]
                    .iter()
                    .copied()
                    .fold(0.0, f32::max),
                Source::Between { bin, fraction } => {
                    self.amplitude[bin] * (1.0 - fraction) + self.amplitude[bin + 1] * fraction
                }
                Source::Silent => 0.0,
            };
            *level = to_db(amplitude);
        }
    }

    /// In-place radix-2 FFT of `re` and `im`.
    fn transform(&mut self) {
        let n = FFT_SIZE;
        let bits = n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> (usize::BITS - bits);
            if j > i {
                self.re.swap(i, j);
                self.im.swap(i, j);
            }
        }
        let mut length = 2;
        while length <= n {
            let half = length / 2;
            let step = n / length;
            for start in (0..n).step_by(length) {
                for k in 0..half {
                    let (c, s) = (self.cos[k * step], -self.sin[k * step]);
                    let (a, b) = (start + k, start + k + half);
                    let tr = self.re[b] * c - self.im[b] * s;
                    let ti = self.re[b] * s + self.im[b] * c;
                    self.re[b] = self.re[a] - tr;
                    self.im[b] = self.im[a] - ti;
                    self.re[a] += tr;
                    self.im[a] += ti;
                }
            }
            length *= 2;
        }
    }
}

/// The centre frequency of a band.
pub fn band_centre_hz(band: usize, low_hz: f32, per_octave: usize) -> f32 {
    low_hz * (band as f32 / per_octave as f32).exp2()
}

fn band_source(band: usize, low_hz: f32, per_octave: usize, bin_hz: f64, half: usize) -> Source {
    let centre = f64::from(band_centre_hz(band, low_hz, per_octave));
    let edge = (0.5 / per_octave as f64).exp2();
    let (lo, hi) = (centre / edge, centre * edge);
    let first = (lo / bin_hz).ceil() as usize;
    let last = (hi / bin_hz).floor() as usize;
    if first > half {
        return Source::Silent;
    }
    if first <= last {
        return Source::Bins {
            first: first.max(1),
            last: last.min(half),
        };
    }
    let position = centre / bin_hz;
    let bin = position.floor() as usize;
    if bin >= half {
        return Source::Silent;
    }
    Source::Between {
        bin,
        fraction: (position - bin as f64) as f32,
    }
}

fn to_db(amplitude: f32) -> f32 {
    if amplitude > 1e-6 {
        20.0 * amplitude.log10()
    } else {
        FLOOR_DB
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const BANDS: usize = 121;

    fn analyzer() -> BandAnalyzer {
        BandAnalyzer::new(RATE, 20.0, 12, BANDS)
    }

    fn sine(bin: usize, amplitude: f32) -> Vec<f32> {
        (0..FFT_SIZE)
            .map(|n| {
                amplitude * (2.0 * std::f32::consts::PI * (bin * n) as f32 / FFT_SIZE as f32).sin()
            })
            .collect()
    }

    fn levels(samples: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; BANDS];
        analyzer().analyze(samples, &mut out);
        out
    }

    fn band_of(hz: f32) -> usize {
        (12.0 * (hz / 20.0).log2()).round() as usize
    }

    #[test]
    fn the_bands_run_from_20_hz_up_by_a_twelfth_of_an_octave() {
        assert_eq!(band_centre_hz(0, 20.0, 12), 20.0);
        assert!((band_centre_hz(12, 20.0, 12) - 40.0).abs() < 1e-3);
        assert!((band_centre_hz(120, 20.0, 12) - 20_480.0).abs() < 1.0);
        assert_eq!(analyzer().bands(), BANDS);
    }

    #[test]
    fn a_sine_reads_its_amplitude_in_its_own_band_and_little_elsewhere() {
        // Bin 85 is 996.1 Hz at 48 kHz.
        let out = levels(&sine(85, 0.5));
        let own = band_of(85.0 * RATE as f32 / FFT_SIZE as f32);
        assert!(
            (out[own] - 20.0 * 0.5_f32.log10()).abs() < 0.3,
            "{}",
            out[own]
        );
        for (band, level) in out.iter().enumerate() {
            if band.abs_diff(own) > 36 {
                assert!(*level < -70.0, "band {band}: {level}");
            }
        }
    }

    #[test]
    fn a_bass_sine_between_two_bins_still_shows_up() {
        // 50 Hz is 4.27 bins: the band is narrower than the gap between bins.
        let samples: Vec<f32> = (0..FFT_SIZE)
            .map(|n| 0.5 * (2.0 * std::f32::consts::PI * 50.0 * n as f32 / RATE as f32).sin())
            .collect();
        let out = levels(&samples);
        let own = band_of(50.0);
        assert!(out[own] > -14.0 && out[own] < -4.0, "{}", out[own]);
    }

    #[test]
    fn silence_reads_the_floor_and_bad_samples_are_silence() {
        assert!(levels(&vec![0.0; FFT_SIZE]).iter().all(|l| *l == FLOOR_DB));
        let mut bad = vec![f32::NAN; FFT_SIZE];
        bad[3] = f32::INFINITY;
        assert!(levels(&bad).iter().all(|l| *l == FLOOR_DB));
    }

    #[test]
    fn a_window_of_the_wrong_length_reads_silence_instead_of_panicking() {
        assert!(levels(&[0.1; 100]).iter().all(|l| *l == FLOOR_DB));
    }

    #[test]
    fn bands_above_the_top_of_a_low_sample_rate_are_silent() {
        let mut analyzer = BandAnalyzer::new(16_000, 20.0, 12, BANDS);
        let mut out = vec![0.0; BANDS];
        analyzer.analyze(&sine(300, 0.5), &mut out);
        assert!(out[BANDS - 1] == FLOOR_DB);
        assert!(out.iter().all(|l| l.is_finite()));
    }
}
