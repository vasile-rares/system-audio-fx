use sfx_dsp::{Biquad, Coefficients, FilterKind};

use crate::{AudioBuffer, Effect, ParamChange, ParamInfo, StreamConfig};

const PARAMS_PER_BAND: usize = 3;
const FREQ_RANGE: (f32, f32) = (20.0, 20_000.0);
const GAIN_RANGE: (f32, f32) = (-24.0, 24.0);
const Q_RANGE: (f32, f32) = (0.1, 10.0);
const RAMP_MS: f64 = 10.0;
/// Points of the logarithmic grid used by `peak_gain_db`, from `GRID_START_HZ` to Nyquist.
const GRID_POINTS: usize = 2048;
const GRID_START_HZ: f64 = 10.0;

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
    pub(crate) fn sanitized(self) -> Self {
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

    pub(crate) fn coefficients(&self, sample_rate: f64) -> Coefficients {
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
#[derive(Debug, Clone)]
pub struct ParametricEq {
    bands: Vec<EqBand>,
    /// The starting values, reported as the parameters' defaults.
    defaults: Vec<EqBand>,
    /// One chain of biquads per channel, one biquad per band.
    channels: Vec<Vec<Biquad>>,
    sample_rate: f64,
    ramp_samples: u32,
}

impl ParametricEq {
    /// Values outside the allowed ranges are limited to them (see `params`).
    pub fn new(bands: Vec<EqBand>) -> Self {
        let bands: Vec<EqBand> = bands.into_iter().map(EqBand::sanitized).collect();
        Self {
            defaults: bands.clone(),
            bands,
            channels: Vec::new(),
            sample_rate: 0.0,
            ramp_samples: 0,
        }
    }

    /// The highest gain, in dB, that the bands together give to any frequency: the peak of
    /// their combined response curve at `sample_rate`. Bands in series add up, so two +6 dB
    /// bands at the same frequency give +12 dB. Returns 0 for a flat or empty EQ.
    ///
    /// Not for the audio thread: it evaluates the curve at a few thousand frequencies.
    pub fn peak_gain_db(&self, sample_rate: f64) -> f64 {
        if self.bands.is_empty() || !(sample_rate.is_finite() && sample_rate > 0.0) {
            return 0.0;
        }
        let coefficients: Vec<Coefficients> = self
            .bands
            .iter()
            .map(|band| band.coefficients(sample_rate))
            .collect();
        let response = |freq: f64| -> f64 {
            coefficients
                .iter()
                .map(|c| c.magnitude_db(freq, sample_rate))
                .sum()
        };

        // The curve is checked at DC, at Nyquist, at each band's centre (where a peak is
        // exact) and on a logarithmic grid in between.
        let nyquist = sample_rate / 2.0;
        let grid = (0..GRID_POINTS).map(|i| {
            let t = i as f64 / (GRID_POINTS - 1) as f64;
            GRID_START_HZ * (nyquist / GRID_START_HZ).powf(t)
        });
        let centres = self.bands.iter().map(|band| f64::from(band.freq_hz));
        let peak = [0.0, nyquist]
            .into_iter()
            .chain(centres)
            .chain(grid)
            .map(response)
            .filter(|db| db.is_finite())
            .fold(f64::NEG_INFINITY, f64::max);
        if peak.is_finite() { peak } else { 0.0 }
    }

    /// The combined response of the bands, in dB, at each of `freqs_hz`, for a stream at
    /// `sample_rate`: the curve of the filters that really run, with the values limited as the
    /// engine limits them. A frequency that is not a finite number gives 0 dB. Not for the
    /// audio thread.
    pub fn response_db(&self, freqs_hz: &[f32], sample_rate: u32) -> Vec<f32> {
        let sample_rate = f64::from(sample_rate);
        let coefficients: Vec<Coefficients> = self
            .bands
            .iter()
            .map(|band| band.coefficients(sample_rate))
            .collect();
        freqs_hz
            .iter()
            .map(|&freq| {
                let db: f64 = coefficients
                    .iter()
                    .map(|c| c.magnitude_db(f64::from(freq), sample_rate))
                    .sum();
                if freq.is_finite() && db.is_finite() {
                    db as f32
                } else {
                    0.0
                }
            })
            .collect()
    }

    /// The preamp gain, in dB (zero or negative), that keeps a full-scale sine from going
    /// above full scale after this EQ. Worst case: music rarely sits on the peak
    /// frequency, so this can be a little more cautious than necessary.
    pub fn headroom_db(&self, sample_rate: f64) -> f32 {
        // `0.0 - x` and not `-x`, so that no boost gives +0.0 and not -0.0.
        (0.0 - self.peak_gain_db(sample_rate).max(0.0)) as f32
    }

    /// The bands as the EQ accepted them (values already limited to their ranges).
    pub fn bands(&self) -> &[EqBand] {
        &self.bands
    }

    /// True when the EQ changes nothing: no bands, or only peaking and shelf bands at 0 dB.
    /// A low-pass or high-pass band is never flat.
    pub fn is_flat(&self) -> bool {
        self.bands.iter().all(|band| {
            matches!(
                band.kind,
                BandKind::Peaking | BandKind::LowShelf | BandKind::HighShelf
            ) && band.gain_db == 0.0
        })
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
        let mut params = Vec::with_capacity(self.defaults.len() * PARAMS_PER_BAND);
        for (i, band) in self.defaults.iter().enumerate() {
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

    fn apply_change(&mut self, change: &ParamChange) {
        let ParamChange::EqBand {
            band,
            values,
            coefficients,
        } = *change
        else {
            return;
        };
        // The filter type is fixed when the band is created (D-13).
        let Some(slot) = self
            .bands
            .get_mut(band)
            .filter(|slot| slot.kind == values.kind)
        else {
            return;
        };
        *slot = values;
        for chain in &mut self.channels {
            if let Some(biquad) = chain.get_mut(band) {
                biquad.glide_to(coefficients, self.ramp_samples);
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
    fn is_flat_only_for_bands_that_do_nothing() {
        assert!(ParametricEq::new(Vec::new()).is_flat());
        let flat = vec![
            EqBand::peaking(100.0, 0.0, 1.0),
            EqBand::low_shelf(80.0, 0.0),
        ];
        assert!(ParametricEq::new(flat).is_flat());

        let boosted = vec![
            EqBand::peaking(100.0, 0.0, 1.0),
            EqBand::peaking(200.0, 1.0, 1.0),
        ];
        assert!(!ParametricEq::new(boosted).is_flat());
        // A pass filter has no gain setting but still changes the sound.
        assert!(!ParametricEq::new(vec![EqBand::high_pass(30.0, 0.7)]).is_flat());
    }

    #[test]
    fn bands_are_reported_after_limiting() {
        let eq = ParametricEq::new(vec![EqBand::peaking(1_000.0, 60.0, 1.0)]);
        assert_eq!(eq.bands()[0].gain_db, 24.0);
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
    fn param_defaults_do_not_follow_set_param() {
        let mut eq = ParametricEq::new(vec![EqBand::peaking(1_000.0, 3.0, 1.0)]);
        eq.set_param(1, 9.0);
        assert_eq!(eq.params()[1].default, 3.0);
    }

    fn peak(bands: Vec<EqBand>) -> f64 {
        ParametricEq::new(bands).peak_gain_db(f64::from(SR))
    }

    #[test]
    fn peak_gain_of_a_flat_or_empty_eq_is_zero() {
        assert!(peak(Vec::new()).abs() < 1e-9);
        assert!(peak(vec![EqBand::peaking(1_000.0, 0.0, 1.0)]).abs() < 1e-6);
    }

    #[test]
    fn peak_gain_finds_the_highest_point_of_the_combined_curve() {
        assert!((peak(vec![EqBand::peaking(1_000.0, 6.0, 1.0)]) - 6.0).abs() < 0.01);
        assert!((peak(vec![EqBand::low_shelf(100.0, 12.0)]) - 12.0).abs() < 0.01);
        assert!((peak(vec![EqBand::high_shelf(8_000.0, 5.0)]) - 5.0).abs() < 0.01);

        // Two bands on the same frequency add up; one band alone would say 6.
        let stacked = peak(vec![
            EqBand::peaking(1_000.0, 6.0, 1.0),
            EqBand::peaking(1_000.0, 6.0, 1.0),
        ]);
        assert!((stacked - 12.0).abs() < 0.01, "{stacked}");

        // A boost and a cut at the same place cancel.
        let cancelled = peak(vec![
            EqBand::peaking(1_000.0, 6.0, 1.0),
            EqBand::peaking(1_000.0, -6.0, 1.0),
        ]);
        assert!(cancelled.abs() < 0.01, "{cancelled}");
    }

    #[test]
    fn peak_gain_includes_a_narrow_peak_between_grid_points() {
        let narrow = peak(vec![EqBand::peaking(1_234.5, 20.0, 10.0)]);
        assert!((narrow - 20.0).abs() < 0.01, "{narrow}");
    }

    #[test]
    fn peak_gain_sees_resonance_that_has_no_gain_setting() {
        // A high-pass with Q = 5 has no gain parameter but rings by about 20*log10(5) dB.
        let resonant = peak(vec![EqBand::high_pass(1_000.0, 5.0)]);
        assert!(resonant > 12.0 && resonant < 15.0, "{resonant}");
    }

    #[test]
    fn headroom_is_the_negative_peak_and_never_positive() {
        let boosted = ParametricEq::new(vec![EqBand::peaking(1_000.0, 6.0, 1.0)]);
        assert!((boosted.headroom_db(f64::from(SR)) + 6.0).abs() < 0.01);

        let cut_only = ParametricEq::new(vec![EqBand::peaking(1_000.0, -9.0, 1.0)]);
        assert_eq!(cut_only.headroom_db(f64::from(SR)), 0.0);

        assert_eq!(boosted.headroom_db(0.0), 0.0);
        assert_eq!(boosted.headroom_db(f64::NAN), 0.0);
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

    #[test]
    fn a_prepared_band_change_glides_to_the_new_response() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 0.0, 1.0)], 2);
        let change = crate::ParamChange::eq_band(0, EqBand::peaking(1_000.0, 6.0, 1.0), SR);
        eq.apply_change(&change);
        let mut data = interleave(&sine(1_000.0, 9_600, 0.1), 2);
        run(&mut eq, &mut data, 2);
        let gain = gain_db_of(peak_of_channel0(&data, 2, 480), 0.1);
        assert!((gain - 6.0).abs() < 0.2, "{gain} dB");
        assert_eq!(eq.bands()[0].gain_db, 6.0);
    }

    #[test]
    fn a_band_change_that_does_not_fit_is_ignored() {
        let mut eq = eq(vec![EqBand::peaking(1_000.0, 0.0, 1.0)], 2);
        let change = crate::ParamChange::eq_band(5, EqBand::peaking(1_000.0, 6.0, 1.0), SR);
        eq.apply_change(&change);
        eq.apply_change(&crate::ParamChange::preamp(-6.0));
        assert_eq!(eq.bands()[0].gain_db, 0.0);
    }
}
