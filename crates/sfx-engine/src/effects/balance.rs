use sfx_dsp::SmoothedValue;

use crate::{AudioBuffer, Effect, ParamChange, ParamInfo, StreamConfig};

const BALANCE_RANGE: (f32, f32) = (-1.0, 1.0);
const RAMP_MS: f64 = 10.0;

/// Left/right balance: -1 is all left, 0 is centre, +1 is all right.
///
/// Moving the balance only turns the opposite side down, linearly in amplitude, and never
/// boosts: at +0.5 the left channel is halved (-6 dB) and the right is untouched, at +1 the
/// left is silent. Only the first two channels (left and right) are affected; mono audio
/// and the other channels of a surround stream pass through.
///
/// The single parameter, at index 0, is the balance. Changes glide over 10 ms, so there is
/// no click.
#[derive(Debug)]
pub struct Balance {
    /// Reported as the parameter's default.
    default: f32,
    balance: f32,
    left: SmoothedValue,
    right: SmoothedValue,
}

impl Balance {
    /// A value outside -1..=1 is limited to it; NaN becomes 0 (centre).
    pub fn new(balance: f32) -> Self {
        let balance = limit(balance);
        let (left, right) = side_gains(balance);
        Self {
            default: balance,
            balance,
            // No ramp until `prepare` knows the sample rate.
            left: SmoothedValue::new(left, 0.0, 0.0),
            right: SmoothedValue::new(right, 0.0, 0.0),
        }
    }

    pub fn balance(&self) -> f32 {
        self.balance
    }
}

pub(crate) fn limit(balance: f32) -> f32 {
    if balance.is_finite() {
        balance.clamp(BALANCE_RANGE.0, BALANCE_RANGE.1)
    } else {
        0.0
    }
}

/// The linear gains of the left and the right channel; neither is ever above 1.
pub(crate) fn side_gains(balance: f32) -> (f32, f32) {
    (1.0 - balance.max(0.0), 1.0 + balance.min(0.0))
}

impl Effect for Balance {
    fn prepare(&mut self, config: StreamConfig) {
        let (left, right) = side_gains(self.balance);
        let sample_rate = f64::from(config.sample_rate);
        for (smoother, gain) in [(&mut self.left, left), (&mut self.right, right)] {
            smoother.set_ramp_time(sample_rate, RAMP_MS);
            // Start at the gain, not at a ramp towards it.
            smoother.set_immediate(gain);
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        vec![ParamInfo::new(
            "Balance (-1 left, +1 right)",
            BALANCE_RANGE.0,
            BALANCE_RANGE.1,
            self.default,
        )]
    }

    /// Out-of-range values are clamped; NaN, infinity and unknown indexes are ignored.
    fn set_param(&mut self, index: usize, value: f32) {
        if index != 0 || !value.is_finite() {
            return;
        }
        self.balance = limit(value);
        let (left, right) = side_gains(self.balance);
        self.left.set_target(left);
        self.right.set_target(right);
    }

    fn apply_change(&mut self, change: &ParamChange) {
        if let ParamChange::Balance {
            balance,
            left,
            right,
        } = *change
        {
            self.balance = balance;
            self.left.set_target(left);
            self.right.set_target(right);
        }
    }

    fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        for frame in buf.frames_iter_mut() {
            let left_gain = self.left.next_value();
            let right_gain = self.right.next_value();
            // A frame of one sample (mono) does not match and is left alone.
            if let [left, right, ..] = frame {
                *left *= left_gain;
                *right *= right_gain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn prepared(balance: f32) -> Balance {
        let mut effect = Balance::new(balance);
        effect.prepare(StreamConfig::new(SR, 2));
        effect
    }

    fn run(effect: &mut Balance, data: &mut [f32], channels: usize) {
        let mut buf = AudioBuffer::new(data, channels).unwrap();
        effect.process(&mut buf);
    }

    #[test]
    fn centre_leaves_the_signal_exactly_as_it_was() {
        let mut effect = prepared(0.0);
        let original = [0.5_f32, -0.25, 0.1, 0.9, -0.7, 0.3];
        let mut data = original;
        run(&mut effect, &mut data, 2);
        assert_eq!(data, original);
    }

    #[test]
    fn right_turns_the_left_channel_down_and_leaves_the_right_alone() {
        let mut effect = prepared(0.5);
        let mut data = [1.0_f32, 1.0, -0.8, -0.8];
        run(&mut effect, &mut data, 2);
        assert_eq!(data, [0.5, 1.0, -0.4, -0.8]);
    }

    #[test]
    fn left_turns_the_right_channel_down_and_leaves_the_left_alone() {
        let mut effect = prepared(-0.25);
        let mut data = [1.0_f32, 1.0];
        run(&mut effect, &mut data, 2);
        assert_eq!(data, [1.0, 0.75]);
    }

    #[test]
    fn the_extremes_silence_the_opposite_side() {
        let mut data = [0.7_f32, 0.7];
        run(&mut prepared(1.0), &mut data, 2);
        assert_eq!(data, [0.0, 0.7]);

        let mut data = [0.7_f32, 0.7];
        run(&mut prepared(-1.0), &mut data, 2);
        assert_eq!(data, [0.7, 0.0]);
    }

    #[test]
    fn it_never_boosts_any_channel() {
        for step in -20..=20 {
            let mut effect = prepared(step as f32 / 20.0);
            let mut data = [1.0_f32, 1.0];
            run(&mut effect, &mut data, 2);
            assert!(
                data.iter().all(|&s| (0.0..=1.0).contains(&s)),
                "{step}: {data:?}"
            );
        }
    }

    #[test]
    fn mono_passes_through_and_only_the_first_two_channels_of_a_surround_stream_change() {
        let mut effect = prepared(1.0);
        let mut mono = [0.5_f32, 0.6, 0.7];
        run(&mut effect, &mut mono, 1);
        assert_eq!(mono, [0.5, 0.6, 0.7]);

        let mut surround = [1.0_f32; 12];
        run(&mut effect, &mut surround, 6);
        for frame in surround.as_chunks::<6>().0 {
            assert_eq!(frame, &[0.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
        }
    }

    #[test]
    fn a_change_glides_over_the_ramp_and_ends_on_the_new_balance() {
        let mut effect = prepared(0.0);
        effect.set_param(0, 1.0);

        let mut data = vec![1.0_f32; 2_000];
        run(&mut effect, &mut data, 2);
        let left: Vec<f32> = data.iter().step_by(2).copied().collect();
        let right: Vec<f32> = data.iter().skip(1).step_by(2).copied().collect();

        assert!(left[0] > 0.99, "jumped at once: {}", left[0]);
        assert!(left.windows(2).all(|w| w[1] <= w[0]), "not monotonic");
        assert_eq!(left[999], 0.0);
        assert!(right.iter().all(|&s| s == 1.0));
    }

    #[test]
    fn it_starts_at_the_given_balance_without_a_fade_in() {
        let mut effect = prepared(1.0);
        let mut data = [1.0_f32, 1.0];
        run(&mut effect, &mut data, 2);
        assert_eq!(data, [0.0, 1.0]);
    }

    #[test]
    fn set_param_limits_values_and_ignores_bad_input() {
        let mut effect = prepared(0.0);
        effect.set_param(0, 5.0);
        assert_eq!(effect.balance(), 1.0);
        effect.set_param(0, -5.0);
        assert_eq!(effect.balance(), -1.0);

        effect.set_param(0, 0.3);
        effect.set_param(0, f32::NAN);
        effect.set_param(0, f32::INFINITY);
        effect.set_param(1, 0.9);
        assert_eq!(effect.balance(), 0.3);
    }

    #[test]
    fn new_limits_the_starting_value() {
        assert_eq!(Balance::new(4.0).balance(), 1.0);
        assert_eq!(Balance::new(f32::NAN).balance(), 0.0);
    }

    #[test]
    fn params_describe_the_balance_and_keep_the_starting_value_as_default() {
        let mut effect = Balance::new(-0.5);
        effect.set_param(0, 0.5);
        let params = effect.params();
        assert_eq!(params.len(), 1);
        assert_eq!((params[0].min, params[0].max), BALANCE_RANGE);
        assert_eq!(params[0].default, -0.5);
    }

    #[test]
    fn silence_in_silence_out() {
        let mut effect = prepared(0.7);
        let mut data = vec![0.0_f32; 500];
        run(&mut effect, &mut data, 2);
        assert!(data.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_prepared_change_moves_the_balance_with_a_glide() {
        let mut effect = prepared(0.0);
        effect.apply_change(&crate::ParamChange::balance(0.5));
        let mut data = vec![1.0_f32; 2 * 960];
        run(&mut effect, &mut data, 2);
        assert!(data[0] > 0.9, "no jump: {}", data[0]);
        let last = data.len() - 2;
        assert!((data[last] - 0.5).abs() < 1e-3, "left is halved");
        assert_eq!(data[last + 1], 1.0, "right is untouched");
        assert_eq!(effect.balance(), 0.5);
    }

    #[test]
    fn a_change_meant_for_another_effect_is_ignored() {
        let mut effect = prepared(0.0);
        effect.apply_change(&crate::ParamChange::preamp(-20.0));
        let mut data = [1.0_f32; 4];
        run(&mut effect, &mut data, 2);
        assert_eq!(data, [1.0; 4]);
    }
}
