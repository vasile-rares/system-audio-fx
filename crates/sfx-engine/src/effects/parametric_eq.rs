use sfx_dsp::{Biquad, Coefficients, FilterKind};

use crate::{AudioBuffer, Effect, ParamInfo, StreamConfig};

const PARAMS_PER_BAND: usize = 3;
const FREQ_RANGE: (f32, f32) = (20.0, 20_000.0);
const GAIN_RANGE: (f32, f32) = (-24.0, 24.0);
const Q_RANGE: (f32, f32) = (0.1, 10.0);
const RAMP_MS: f64 = 10.0;

/// The response of one band. Fixed when the band is created; frequency, gain and Q change
/// live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandKind {
    LowPass,
    HighPass,
    Peaking,
    LowShelf,
    HighShelf,
}

/// Starting values of one band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBand {
    pub kind: BandKind,
    pub freq_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

impl EqBand {
    const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

    pub fn peaking(freq_hz: f32, gain_db: f32, q: f32) -> Self {
        Self {
            kind: BandKind::Peaking,
            freq_hz,
            gain_db,
            q,
        }
    }

    pub fn low_shelf(freq_hz: f32, gain_db: f32) -> Self {
        Self {
            kind: BandKind::LowShelf,
            freq_hz,
            gain_db,
            q: Self::BUTTERWORTH_Q,
        }
    }

    pub fn high_shelf(freq_hz: f32, gain_db: f32) -> Self {
        Self {
            kind: BandKind::HighShelf,
            freq_hz,
            gain_db,
            q: Self::BUTTERWORTH_Q,
        }
    }

    /// Gain has no effect on a low-pass band.
    pub fn low_pass(freq_hz: f32, q: f32) -> Self {
        Self {
            kind: BandKind::LowPass,
            freq_hz,
            gain_db: 0.0,
            q,
        }
    }

    /// Gain has no effect on a high-pass band.
    pub fn high_pass(freq_hz: f32, q: f32) -> Self {
        Self {
            kind: BandKind::HighPass,
            freq_hz,
            gain_db: 0.0,
            q,
        }
    }

    /// Limits every value to its allowed range, as `set_param` does. A value that is not a
    /// number falls back to 1 kHz, 0 dB or a Butterworth Q.
    fn sanitized(self) -> Self {
        let limit = |value: f32, (min, max): (f32, f32), fallback: f32| {
            if value.is_finite() {
                value.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            freq_hz: limit(self.freq_hz, FREQ_RANGE, 1_000.0),
            gain_db: limit(self.gain_db, GAIN_RANGE, 0.0),
            q: limit(self.q, Q_RANGE, Self::BUTTERWORTH_Q),
            ..self
        }
    }

    fn coefficients(&self, sample_rate: f64) -> Coefficients {
        let gain_db = f64::from(self.gain_db);
        let q = f64::from(self.q);
        let kind = match self.kind {
            BandKind::LowPass => FilterKind::LowPass { q },
            BandKind::HighPass => FilterKind::HighPass { q },
            BandKind::Peaking => FilterKind::Peaking { gain_db, q },
            BandKind::LowShelf => FilterKind::LowShelf { gain_db, q },
            BandKind::HighShelf => FilterKind::HighShelf { gain_db, q },
        };
        Coefficients::new(kind, f64::from(self.freq_hz), sample_rate)
    }
}

/// Parametric equalizer: a chain of biquad bands, the same on every channel.
///
/// Each band has three parameters, at indexes `band * 3` (frequency in Hz), `+ 1` (gain in
/// dB) and `+ 2` (Q). Changing one glides the filter coefficients to the new values over
/// 10 ms, so there is no click.
///
/// `set_param` does the trigonometry for the new coefficients; `process` only adds and
/// multiplies. Until the engine routes parameter changes through a non-audio thread
/// (milestone M3), `set_param` should not be called from the audio thread.
///
/// If the buffer's channel count differs from the one given to `prepare` (or `prepare` was
/// never called), the audio passes through untouched.
#[derive(Debug)]
pub struct ParametricEq {
    bands: Vec<EqBand>,
    /// One chain of biquads per channel, one biquad per band.
    channels: Vec<Vec<Biquad>>,
    sample_rate: f64,
    ramp_samples: u32,
}

impl ParametricEq {
    /// Values outside the allowed ranges are limited to them (see `params`).
    pub fn new(bands: Vec<EqBand>) -> Self {
        Self {
            bands: bands.into_iter().map(EqBand::sanitized).collect(),
            channels: Vec::new(),
            sample_rate: 0.0,
            ramp_samples: 0,
        }
    }

    fn range(which: usize) -> (f32, f32) {
        match which {
            0 => FREQ_RANGE,
            1 => GAIN_RANGE,
            _ => Q_RANGE,
        }
    }
}

impl Effect for ParametricEq {
    fn prepare(&mut self, config: StreamConfig) {
        self.sample_rate = f64::from(config.sample_rate);
        self.ramp_samples = (self.sample_rate * RAMP_MS / 1000.0).round() as u32;
        let chain: Vec<Biquad> = self
            .bands
            .iter()
            .map(|band| Biquad::new(band.coefficients(self.sample_rate)))
            .collect();
        self.channels = vec![chain; config.channels];
    }

    fn reset(&mut self) {
        for biquad in self.channels.iter_mut().flatten() {
            biquad.reset();
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        let mut params = Vec::with_capacity(self.bands.len() * PARAMS_PER_BAND);
        for (i, band) in self.bands.iter().enumerate() {
            let n = i + 1;
            let values = [band.freq_hz, band.gain_db, band.q];
            let names = ["frequency (Hz)", "gain (dB)", "Q"];
            for (which, (name, default)) in names.iter().zip(values).enumerate() {
                let (min, max) = Self::range(which);
                params.push(ParamInfo::new(
                    format!("Band {n} {name}"),
                    min,
                    max,
                    default,
                ));
            }
        }
        params
    }

    /// Out-of-range values are clamped; NaN, infinity and unknown indexes are ignored.
    fn set_param(&mut self, index: usize, value: f32) {
        if !value.is_finite() {
            return;
        }
        let (band_index, which) = (index / PARAMS_PER_BAND, index % PARAMS_PER_BAND);
        let (min, max) = Self::range(which);
        let value = value.clamp(min, max);

        let Some(band) = self.bands.get_mut(band_index) else {
            return;
        };
        match which {
            0 => band.freq_hz = value,
            1 => band.gain_db = value,
            _ => band.q = value,
        }

        if self.sample_rate > 0.0 {
            let target = band.coefficients(self.sample_rate);
            for chain in &mut self.channels {
                if let Some(biquad) = chain.get_mut(band_index) {
                    biquad.glide_to(target, self.ramp_samples);
                }
            }
        }
    }

    fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        if buf.channels() != self.channels.len() {
            return;
        }
        for frame in buf.frames_iter_mut() {
            for (sample, chain) in frame.iter_mut().zip(self.channels.iter_mut()) {
                let mut x = f64::from(*sample);
                for biquad in chain.iter_mut() {
                    x = biquad.process_sample_f64(x);
                }
                *sample = x as f32;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const SR: u32 = 48_000;

    fn eq(bands: Vec<EqBand>, channels: usize) -> ParametricEq {
        let mut eq = ParametricEq::new(bands);
        eq.prepare(StreamConfig::new(SR, channels));
        eq
    }

    fn sine(freq: f64, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|n| (2.0 * PI * freq * n as f64 / f64::from(SR)).sin() as f32 * amplitude)
            .collect()
    }

    /// Interleaves the same mono signal into `channels` channels.
    fn interleave(mono: &[f32], channels: usize) -> Vec<f32> {
        mono.iter()
            .flat_map(|&s| std::iter::repeat_n(s, channels))
            .collect()
    }

    fn run(eq: &mut ParametricEq, data: &mut [f32], channels: usize) {
        let mut buf = AudioBuffer::new(data, channels).unwrap();
        eq.process(&mut buf);
    }

    /// Peak of channel 0 over the last `tail` frames.
    fn peak_of_channel0(data: &[f32], channels: usize, tail: usize) -> f32 {
        data.chunks_exact(channels)
            .rev()
            .take(tail)
            .fold(0.0_f32, |m, frame| m.max(frame[0].abs()))
    }

    fn gain_db_of(peak: f32, input_amplitude: f32) -> f64 {
        20.0 * f64::from(peak / input_amplitude).log10()
    }

    #[test]
    fn flat_bands_do_not_change_the_signal() {
        let mut eq = eq(
            vec![
                EqBand::peaking(100.0, 0.0, 1.0),
                EqBand::peaking(1_000.0, 0.0, 1.0),
                EqBand::low_shelf(80.0, 0.0),
                EqBand::high_shelf(8_000.0, 0.0),
            ],
            2,
        );
        let original = interleave(&sine(440.0, 4_800, 0.5), 2);
        let mut data = original.clone();
        run(&mut eq, &mut data, 2);
        for (out, expected) in data.iter().zip(&original) {
            assert!((out - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn a_boosted_band_amplifies_its_centre_frequency() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 6.0, 1.0)], 2);
        let mut data = interleave(&sine(1_000.0, 48_000, 0.25), 2);
        run(&mut eq, &mut data, 2);
        let gain = gain_db_of(peak_of_channel0(&data, 2, 4_800), 0.25);
        assert!((gain - 6.0).abs() < 0.05, "gain {gain} dB");
    }

    #[test]
    fn bands_in_series_add_up() {
        let mut eq = eq(
            vec![
                EqBand::peaking(1_000.0, 6.0, 1.0),
                EqBand::peaking(1_000.0, 3.0, 1.0),
            ],
            1,
        );
        let mut data = sine(1_000.0, 48_000, 0.25);
        run(&mut eq, &mut data, 1);
        let gain = gain_db_of(peak_of_channel0(&data, 1, 4_800), 0.25);
        assert!((gain - 9.0).abs() < 0.05, "gain {gain} dB");
    }

    #[test]
    fn channels_are_filtered_independently() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 12.0, 1.0)], 2);
        let left = sine(1_000.0, 4_800, 0.5);
        let mut data: Vec<f32> = left.iter().flat_map(|&l| [l, 0.0]).collect();
        run(&mut eq, &mut data, 2);
        assert!(data.iter().skip(1).step_by(2).all(|&s| s == 0.0));
        assert!(data.iter().step_by(2).any(|&s| s != 0.0));
    }

    #[test]
    fn changing_a_parameter_glides_to_the_new_response() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 0.0, 1.0)], 1);
        eq.set_param(1, 6.0);

        let mut data = sine(1_000.0, 48_000, 0.25);
        run(&mut eq, &mut data, 1);

        // During the 10 ms ramp the gain is still rising; after it, it is +6 dB.
        let early = data[..48].iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(early < 0.25 * 1.1, "gain already applied: {early}");
        let gain = gain_db_of(peak_of_channel0(&data, 1, 4_800), 0.25);
        assert!((gain - 6.0).abs() < 0.05, "gain {gain} dB");
    }

    #[test]
    fn silence_in_silence_out() {
        let mut eq = eq(
            vec![
                EqBand::low_shelf(100.0, 12.0),
                EqBand::peaking(1_000.0, -12.0, 4.0),
            ],
            2,
        );
        let mut data = vec![0.0_f32; 2_000];
        run(&mut eq, &mut data, 2);
        assert!(data.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn output_stays_finite_while_parameters_sweep() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 0.0, 1.0)], 2);
        let mut data = interleave(&sine(300.0, 480, 0.5), 2);
        for step in 0..200 {
            eq.set_param(0, 20.0 + step as f32 * 99.0);
            eq.set_param(1, if step % 2 == 0 { 24.0 } else { -24.0 });
            eq.set_param(2, if step % 3 == 0 { 0.1 } else { 10.0 });
            run(&mut eq, &mut data, 2);
            assert!(data.iter().all(|s| s.is_finite()), "step {step}");
        }
    }

    #[test]
    fn passes_audio_through_when_unprepared_or_channel_count_differs() {
        let original = interleave(&sine(1_000.0, 480, 0.5), 2);

        let mut unprepared = ParametricEq::new(vec![EqBand::peaking(1_000.0, 12.0, 1.0)]);
        let mut data = original.clone();
        run(&mut unprepared, &mut data, 2);
        assert_eq!(data, original);

        let mut mono = eq(vec![EqBand::peaking(1_000.0, 12.0, 1.0)], 1);
        let mut data = original.clone();
        run(&mut mono, &mut data, 2);
        assert_eq!(data, original);
    }

    #[test]
    fn works_with_no_bands() {
        let mut eq = eq(Vec::new(), 2);
        assert!(eq.params().is_empty());
        let original = interleave(&sine(1_000.0, 480, 0.5), 2);
        let mut data = original.clone();
        run(&mut eq, &mut data, 2);
        assert_eq!(data, original);
    }

    #[test]
    fn params_describe_every_band() {
        let eq = ParametricEq::new(vec![
            EqBand::low_shelf(100.0, 3.0),
            EqBand::peaking(2_000.0, -4.0, 2.0),
        ]);
        let params = eq.params();
        assert_eq!(params.len(), 6);
        assert_eq!(params[0].name, "Band 1 frequency (Hz)");
        assert_eq!(params[0].default, 100.0);
        assert_eq!(params[1].default, 3.0);
        assert_eq!(params[3].name, "Band 2 frequency (Hz)");
        assert_eq!(params[4].default, -4.0);
        assert_eq!(params[5].default, 2.0);
        assert_eq!((params[4].min, params[4].max), GAIN_RANGE);
    }

    #[test]
    fn new_limits_starting_values_to_the_allowed_ranges() {
        let eq = ParametricEq::new(vec![
            EqBand::peaking(5.0, 60.0, 100.0),
            EqBand::peaking(f32::NAN, f32::INFINITY, f32::NAN),
        ]);
        let params = eq.params();
        assert_eq!(params[0].default, FREQ_RANGE.0);
        assert_eq!(params[1].default, GAIN_RANGE.1);
        assert_eq!(params[2].default, Q_RANGE.1);
        assert_eq!(params[3].default, 1_000.0);
        assert_eq!(params[4].default, 0.0);
        assert!(params[5].default.is_finite());
    }

    #[test]
    fn set_param_clamps_and_ignores_bad_input() {
        let mut eq = ParametricEq::new(vec![EqBand::peaking(1_000.0, 0.0, 1.0)]);
        eq.set_param(1, 100.0);
        assert_eq!(eq.bands[0].gain_db, GAIN_RANGE.1);
        eq.set_param(0, 1.0);
        assert_eq!(eq.bands[0].freq_hz, FREQ_RANGE.0);

        eq.set_param(1, f32::NAN);
        eq.set_param(1, f32::INFINITY);
        eq.set_param(99, 5.0);
        assert_eq!(eq.bands[0].gain_db, GAIN_RANGE.1);
    }

    #[test]
    fn reset_clears_the_ringing() {
        let mut eq = eq(vec![EqBand::peaking(100.0, 12.0, 5.0)], 1);
        let mut data = vec![0.0_f32; 1_000];
        data[0] = 1.0;
        run(&mut eq, &mut data, 1);
        assert!(data[500..].iter().any(|&s| s != 0.0));

        eq.reset();
        let mut silence = vec![0.0_f32; 1_000];
        run(&mut eq, &mut silence, 1);
        assert!(silence.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn works_as_a_boxed_effect() {
        let mut fx: Box<dyn Effect> =
            Box::new(ParametricEq::new(vec![EqBand::peaking(1_000.0, 6.0, 1.0)]));
        fx.prepare(StreamConfig::new(SR, 2));
        assert_eq!(fx.latency_samples(), 0);
        let mut data = interleave(&sine(1_000.0, 480, 0.5), 2);
        let mut buf = AudioBuffer::new(&mut data, 2).unwrap();
        fx.process(&mut buf);
    }
}
