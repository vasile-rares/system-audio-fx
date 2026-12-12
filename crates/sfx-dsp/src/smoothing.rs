/// A value that glides to its target along a straight line instead of jumping.
///
/// Changing a parameter (gain, for example) in one step makes an audible click ("zipper
/// noise"). Reading the parameter through this type once per sample avoids it. The ramp
/// has a fixed length and ends exactly on the target, so there is no tail to decay.
///
/// Nothing here allocates or panics, so it is safe to use on the audio thread.
#[derive(Debug, Clone)]
pub struct SmoothedValue {
    current: f32,
    target: f32,
    step: f32,
    steps_left: u32,
    ramp_samples: u32,
}

impl SmoothedValue {
    /// Starts at `initial`, with ramps of `ramp_ms` milliseconds at `sample_rate`.
    pub fn new(initial: f32, sample_rate: f64, ramp_ms: f64) -> Self {
        let mut value = Self {
            current: initial,
            target: initial,
            step: 0.0,
            steps_left: 0,
            ramp_samples: 0,
        };
        value.set_ramp_time(sample_rate, ramp_ms);
        value
    }

    /// Changes the ramp length, e.g. when the sample rate changes. Does not affect a ramp
    /// already in progress.
    pub fn set_ramp_time(&mut self, sample_rate: f64, ramp_ms: f64) {
        // `as` saturates: NaN and negative values become 0, which means "no smoothing".
        self.ramp_samples = (sample_rate * ramp_ms / 1000.0).round() as u32;
    }

    /// Starts a ramp from the current value to `target`. A non-finite target is ignored.
    pub fn set_target(&mut self, target: f32) {
        if !target.is_finite() {
            return;
        }
        self.target = target;
        if self.ramp_samples == 0 {
            self.current = target;
            self.steps_left = 0;
        } else {
            self.step = (target - self.current) / self.ramp_samples as f32;
            self.steps_left = self.ramp_samples;
        }
    }

    /// Jumps to `value` without a ramp, e.g. after `prepare` or `reset`.
    pub fn set_immediate(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.current = value;
        self.target = value;
        self.steps_left = 0;
    }

    /// Returns the value for the next sample and advances the ramp by one sample.
    pub fn next_value(&mut self) -> f32 {
        if self.steps_left > 0 {
            self.steps_left -= 1;
            if self.steps_left == 0 {
                self.current = self.target;
            } else {
                self.current += self.step;
            }
        }
        self.current
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn is_smoothing(&self) -> bool {
        self.steps_left > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const SR: f64 = 48_000.0;

    #[test]
    fn holds_its_initial_value() {
        let mut v = SmoothedValue::new(0.75, SR, 10.0);
        assert!(!v.is_smoothing());
        for _ in 0..100 {
            assert_eq!(v.next_value(), 0.75);
        }
    }

    #[test]
    fn ramps_linearly_and_ends_exactly_on_target() {
        // 10 ms at 48 kHz = 480 samples.
        let mut v = SmoothedValue::new(0.0, SR, 10.0);
        v.set_target(1.0);
        assert!(v.is_smoothing());

        let values: Vec<f32> = (0..480).map(|_| v.next_value()).collect();
        assert!((values[239] - 0.5).abs() < 1e-3, "midpoint {}", values[239]);
        assert!(values.windows(2).all(|w| w[1] > w[0]), "not increasing");
        assert_eq!(values[479], 1.0);
        assert!(!v.is_smoothing());
        assert_eq!(v.next_value(), 1.0);
    }

    #[test]
    fn ramps_downwards_too() {
        let mut v = SmoothedValue::new(1.0, SR, 10.0);
        v.set_target(0.25);
        let values: Vec<f32> = (0..480).map(|_| v.next_value()).collect();
        assert!(values.windows(2).all(|w| w[1] < w[0]));
        assert_eq!(values[479], 0.25);
    }

    #[test]
    fn zero_ramp_time_jumps_immediately() {
        let mut v = SmoothedValue::new(0.0, SR, 0.0);
        v.set_target(0.5);
        assert!(!v.is_smoothing());
        assert_eq!(v.next_value(), 0.5);
    }

    #[test]
    fn retargeting_mid_ramp_continues_from_the_current_value() {
        let mut v = SmoothedValue::new(0.0, SR, 10.0);
        v.set_target(1.0);
        for _ in 0..240 {
            v.next_value();
        }
        let before = v.current();
        v.set_target(0.0);
        let after = v.next_value();
        assert!((after - before).abs() < 0.01, "jumped {before} -> {after}");
        for _ in 0..480 {
            v.next_value();
        }
        assert_eq!(v.current(), 0.0);
    }

    #[test]
    fn ignores_non_finite_values() {
        let mut v = SmoothedValue::new(0.5, SR, 10.0);
        v.set_target(f32::NAN);
        v.set_target(f32::INFINITY);
        v.set_immediate(f32::NEG_INFINITY);
        assert!(!v.is_smoothing());
        assert_eq!(v.target(), 0.5);
        assert_eq!(v.next_value(), 0.5);
    }

    #[test]
    fn set_immediate_cancels_a_ramp() {
        let mut v = SmoothedValue::new(0.0, SR, 10.0);
        v.set_target(1.0);
        v.next_value();
        v.set_immediate(0.3);
        assert!(!v.is_smoothing());
        assert_eq!(v.next_value(), 0.3);
    }

    #[test]
    fn invalid_ramp_time_means_no_smoothing() {
        for (sr, ms) in [(SR, -5.0), (SR, f64::NAN), (f64::NAN, 10.0), (0.0, 10.0)] {
            let mut v = SmoothedValue::new(0.0, sr, ms);
            v.set_target(1.0);
            assert_eq!(v.next_value(), 1.0, "sr {sr}, ms {ms}");
        }
    }

    #[test]
    fn smoothing_removes_the_click_of_a_gain_jump() {
        // A 1 kHz sine whose gain drops from 1.0 to 0.5 right at a peak (sample 1068).
        let switch_at = 1068;
        let sine = |n: usize| (2.0 * PI * 1_000.0 * n as f64 / SR).sin() as f32;
        let largest_step = |smooth: bool| {
            let mut gain = SmoothedValue::new(1.0, SR, if smooth { 10.0 } else { 0.0 });
            let mut previous = 0.0_f32;
            let mut largest = 0.0_f32;
            for n in 0..3000 {
                if n == switch_at {
                    gain.set_target(0.5);
                }
                let out = sine(n) * gain.next_value();
                largest = largest.max((out - previous).abs());
                previous = out;
            }
            largest
        };

        // The sine alone changes by at most about 0.131 per sample.
        assert!(
            largest_step(false) > 0.4,
            "expected a click without smoothing"
        );
        assert!(largest_step(true) < 0.15, "click despite smoothing");
    }
}
