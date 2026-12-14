use sfx_dsp::SmoothedValue;

use crate::{AudioBuffer, Effect, ParamChange, ParamInfo, StreamConfig};

const GAIN_RANGE: (f32, f32) = (-60.0, 24.0);
const RAMP_MS: f64 = 10.0;

/// A volume control in dB, the same for every channel. Placed before an EQ with a negative
/// gain (see `ParametricEq::headroom_db`), it keeps the boosted result from clipping.
///
/// The single parameter, at index 0, is the gain in dB (-60 to +24). Changes glide over
/// 10 ms, so there is no click.
#[derive(Debug)]
pub struct Preamp {
    /// Reported as the parameter's default.
    default_db: f32,
    gain_db: f32,
    gain: SmoothedValue,
}

impl Preamp {
    /// A gain outside the allowed range is limited to it; NaN becomes 0 dB.
    pub fn new(gain_db: f32) -> Self {
        let gain_db = limit_db(gain_db);
        Self {
            default_db: gain_db,
            gain_db,
            // No ramp until `prepare` knows the sample rate.
            gain: SmoothedValue::new(db_to_linear(gain_db), 0.0, 0.0),
        }
    }

    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }
}

pub(crate) fn limit_db(gain_db: f32) -> f32 {
    if gain_db.is_finite() {
        gain_db.clamp(GAIN_RANGE.0, GAIN_RANGE.1)
    } else {
        0.0
    }
}

pub(crate) fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

impl Effect for Preamp {
    fn prepare(&mut self, config: StreamConfig) {
        self.gain
            .set_ramp_time(f64::from(config.sample_rate), RAMP_MS);
        // Start at the gain, not at a ramp towards it.
        self.gain.set_immediate(db_to_linear(self.gain_db));
    }

    fn params(&self) -> Vec<ParamInfo> {
        vec![ParamInfo::new(
            "Preamp gain (dB)",
            GAIN_RANGE.0,
            GAIN_RANGE.1,
            self.default_db,
        )]
    }

    /// Out-of-range values are clamped; NaN, infinity and unknown indexes are ignored.
    fn set_param(&mut self, index: usize, value: f32) {
        if index != 0 || !value.is_finite() {
            return;
        }
        self.gain_db = value.clamp(GAIN_RANGE.0, GAIN_RANGE.1);
        self.gain.set_target(db_to_linear(self.gain_db));
    }

    fn apply_change(&mut self, change: &ParamChange) {
        if let ParamChange::PreampGain { gain_db, linear } = *change {
            self.gain_db = gain_db;
            self.gain.set_target(linear);
        }
    }

    fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        for frame in buf.frames_iter_mut() {
            let gain = self.gain.next_value();
            for sample in frame {
                *sample *= gain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EqBand, ParametricEq};
    use std::f64::consts::PI;

    const SR: u32 = 48_000;

    fn prepared(gain_db: f32, channels: usize) -> Preamp {
        let mut preamp = Preamp::new(gain_db);
        preamp.prepare(StreamConfig::new(SR, channels));
        preamp
    }

    fn run(effect: &mut dyn Effect, data: &mut [f32], channels: usize) {
        let mut buf = AudioBuffer::new(data, channels).unwrap();
        effect.process(&mut buf);
    }

    fn sine(freq: f64, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|n| (2.0 * PI * freq * n as f64 / f64::from(SR)).sin() as f32 * amplitude)
            .collect()
    }

    #[test]
    fn applies_the_gain_from_the_first_sample() {
        // 20*log10(0.5) = -6.0206 dB
        let mut preamp = prepared(-6.0206, 2);
        let mut data = [1.0_f32, -1.0, 0.5, -0.5];
        run(&mut preamp, &mut data, 2);
        for (out, expected) in data.iter().zip([0.5, -0.5, 0.25, -0.25]) {
            assert!((out - expected).abs() < 1e-4, "{out} vs {expected}");
        }
    }

    #[test]
    fn zero_db_leaves_the_signal_exactly_as_it_was() {
        let mut preamp = prepared(0.0, 2);
        let original = sine(440.0, 1_000, 0.7);
        let mut data = original.clone();
        run(&mut preamp, &mut data, 1);
        assert_eq!(data, original);
    }

    #[test]
    fn works_for_any_channel_count() {
        for channels in [1, 2, 6, 8] {
            let mut preamp = prepared(-6.0206, channels);
            let mut data = vec![1.0_f32; channels * 10];
            run(&mut preamp, &mut data, channels);
            assert!(data.iter().all(|s| (s - 0.5).abs() < 1e-4), "{channels} ch");
        }
    }

    #[test]
    fn a_change_glides_over_the_ramp_and_ends_on_the_new_gain() {
        let mut preamp = prepared(0.0, 1);
        preamp.set_param(0, -20.0);

        let mut data = vec![1.0_f32; 1_000];
        run(&mut preamp, &mut data, 1);

        assert!(data[0] > 0.99, "jumped at once: {}", data[0]);
        assert!(data.windows(2).all(|w| w[1] <= w[0]), "not monotonic");
        assert!((data[999] - 0.1).abs() < 1e-5, "{}", data[999]);
    }

    #[test]
    fn set_param_limits_values_and_ignores_bad_input() {
        let mut preamp = prepared(0.0, 1);
        preamp.set_param(0, 100.0);
        assert_eq!(preamp.gain_db(), 24.0);
        preamp.set_param(0, -500.0);
        assert_eq!(preamp.gain_db(), -60.0);

        preamp.set_param(0, -3.0);
        preamp.set_param(0, f32::NAN);
        preamp.set_param(0, f32::INFINITY);
        preamp.set_param(1, 10.0);
        assert_eq!(preamp.gain_db(), -3.0);
    }

    #[test]
    fn new_limits_the_starting_gain() {
        assert_eq!(Preamp::new(-100.0).gain_db(), -60.0);
        assert_eq!(Preamp::new(f32::NAN).gain_db(), 0.0);
    }

    #[test]
    fn params_describe_the_gain_and_keep_the_starting_value_as_default() {
        let mut preamp = Preamp::new(-4.0);
        preamp.set_param(0, -8.0);
        let params = preamp.params();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "Preamp gain (dB)");
        assert_eq!((params[0].min, params[0].max), GAIN_RANGE);
        assert_eq!(params[0].default, -4.0);
    }

    #[test]
    fn silence_in_silence_out() {
        let mut preamp = prepared(12.0, 2);
        let mut data = vec![0.0_f32; 500];
        run(&mut preamp, &mut data, 2);
        assert!(data.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn preamp_with_headroom_keeps_a_boosted_full_scale_sine_from_clipping() {
        let bands = vec![
            EqBand::peaking(1_000.0, 12.0, 1.0),
            EqBand::low_shelf(120.0, 6.0),
        ];
        let mut eq = ParametricEq::new(bands.clone());
        eq.prepare(StreamConfig::new(SR, 1));
        let mut preamp = prepared(ParametricEq::new(bands).headroom_db(f64::from(SR)), 1);

        // Full-scale sines at the two frequencies where the EQ boosts the most.
        for freq in [1_000.0, 60.0] {
            let mut with = sine(freq, 48_000, 1.0);
            let mut without = with.clone();
            run(&mut preamp, &mut with, 1);
            run(&mut eq, &mut with, 1);
            // The same EQ without the preamp, for comparison (fresh state).
            let mut bare = ParametricEq::new(vec![
                EqBand::peaking(1_000.0, 12.0, 1.0),
                EqBand::low_shelf(120.0, 6.0),
            ]);
            bare.prepare(StreamConfig::new(SR, 1));
            run(&mut bare, &mut without, 1);

            let tail = |d: &[f32]| {
                d[d.len() - 4_800..]
                    .iter()
                    .fold(0.0_f32, |m, s| m.max(s.abs()))
            };
            assert!(
                tail(&without) > 1.5,
                "{freq} Hz: EQ alone peaks at {}",
                tail(&without)
            );
            assert!(
                tail(&with) < 1.005,
                "{freq} Hz: with preamp {}",
                tail(&with)
            );
        }
    }

    #[test]
    fn a_prepared_change_moves_the_gain_with_a_glide() {
        let mut preamp = prepared(0.0, 2);
        preamp.apply_change(&crate::ParamChange::preamp(-6.0206));
        let mut data = vec![1.0_f32; 2 * 960];
        run(&mut preamp, &mut data, 2);
        assert!(data[0] > 0.9, "no jump: {}", data[0]);
        assert!((data[data.len() - 1] - 0.5).abs() < 1e-3);
        assert!(
            data.windows(4).all(|w| w[2] <= w[0] + 1e-6),
            "falls steadily"
        );
        assert!((preamp.gain_db() + 6.0206).abs() < 1e-3);
    }

    #[test]
    fn a_change_meant_for_another_effect_is_ignored() {
        let mut preamp = prepared(0.0, 2);
        preamp.apply_change(&crate::ParamChange::balance(0.5));
        let mut data = [1.0_f32; 4];
        run(&mut preamp, &mut data, 2);
        assert_eq!(data, [1.0; 4]);
    }
}
