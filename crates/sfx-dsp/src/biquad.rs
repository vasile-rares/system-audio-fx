use std::f64::consts::PI;

/// When the whole filter state is below this, it is cleared so it never decays into
/// denormals (very slow on x86). -600 dB: inaudible.
const DENORMAL_FLOOR: f64 = 1e-30;

/// Which response a filter has. `q` is the quality factor, `gain_db` the boost or cut.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterKind {
    LowPass { q: f64 },
    HighPass { q: f64 },
    Peaking { gain_db: f64, q: f64 },
    LowShelf { gain_db: f64, q: f64 },
    HighShelf { gain_db: f64, q: f64 },
}

/// Normalised biquad coefficients (`a0 == 1`), from the RBJ Audio EQ Cookbook.
///
/// Transfer function: `H(z) = (b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl Coefficients {
    /// Passes the signal through unchanged.
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Computes the coefficients. Never panics: the frequency and `q` are clamped to a
    /// usable range, and any invalid input (NaN, non-positive sample rate) gives
    /// [`Coefficients::IDENTITY`] instead of a broken filter.
    pub fn new(kind: FilterKind, freq_hz: f64, sample_rate: f64) -> Self {
        if !(sample_rate.is_finite() && sample_rate > 0.0) {
            return Self::IDENTITY;
        }
        let freq = freq_hz.clamp(sample_rate * 1e-4, sample_rate * 0.49);
        let w0 = 2.0 * PI * freq / sample_rate;
        let (sin, cos) = w0.sin_cos();

        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::LowPass { q } => {
                let alpha = alpha(sin, q);
                (
                    (1.0 - cos) / 2.0,
                    1.0 - cos,
                    (1.0 - cos) / 2.0,
                    1.0 + alpha,
                    -2.0 * cos,
                    1.0 - alpha,
                )
            }
            FilterKind::HighPass { q } => {
                let alpha = alpha(sin, q);
                (
                    (1.0 + cos) / 2.0,
                    -(1.0 + cos),
                    (1.0 + cos) / 2.0,
                    1.0 + alpha,
                    -2.0 * cos,
                    1.0 - alpha,
                )
            }
            FilterKind::Peaking { gain_db, q } => {
                let a = amplitude(gain_db);
                let alpha = alpha(sin, q);
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            FilterKind::LowShelf { gain_db, q } => {
                let a = amplitude(gain_db);
                let t = 2.0 * a.sqrt() * alpha(sin, q);
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + t),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - t),
                    (a + 1.0) + (a - 1.0) * cos + t,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - t,
                )
            }
            FilterKind::HighShelf { gain_db, q } => {
                let a = amplitude(gain_db);
                let t = 2.0 * a.sqrt() * alpha(sin, q);
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + t),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - t),
                    (a + 1.0) - (a - 1.0) * cos + t,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - t,
                )
            }
        };

        let normalised = Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        };
        if normalised.is_finite() {
            normalised
        } else {
            Self::IDENTITY
        }
    }

    /// Gain of the filter at `freq_hz`, in dB. Used by tests and by the EQ curve display.
    pub fn magnitude_db(&self, freq_hz: f64, sample_rate: f64) -> f64 {
        let w = 2.0 * PI * freq_hz / sample_rate;
        let (sin1, cos1) = (-w).sin_cos();
        let (sin2, cos2) = (-2.0 * w).sin_cos();
        let num_re = self.b0 + self.b1 * cos1 + self.b2 * cos2;
        let num_im = self.b1 * sin1 + self.b2 * sin2;
        let den_re = 1.0 + self.a1 * cos1 + self.a2 * cos2;
        let den_im = self.a1 * sin1 + self.a2 * sin2;
        let num_power = num_re * num_re + num_im * num_im;
        let den_power = den_re * den_re + den_im * den_im;
        10.0 * (num_power / den_power).log10()
    }

    fn is_finite(&self) -> bool {
        [self.b0, self.b1, self.b2, self.a1, self.a2]
            .iter()
            .all(|c| c.is_finite())
    }

    /// `(to - self) / steps`, coefficient by coefficient: the per-sample change of a ramp.
    fn step_towards(&self, to: &Self, steps: f64) -> Self {
        Self {
            b0: (to.b0 - self.b0) / steps,
            b1: (to.b1 - self.b1) / steps,
            b2: (to.b2 - self.b2) / steps,
            a1: (to.a1 - self.a1) / steps,
            a2: (to.a2 - self.a2) / steps,
        }
    }

    fn add(&mut self, step: &Self) {
        self.b0 += step.b0;
        self.b1 += step.b1;
        self.b2 += step.b2;
        self.a1 += step.a1;
        self.a2 += step.a2;
    }
}

fn alpha(sin_w0: f64, q: f64) -> f64 {
    sin_w0 / (2.0 * q.clamp(0.05, 50.0))
}

/// `A = 10^(dB / 40)`: the square root of the linear gain, as the cookbook defines it.
fn amplitude(gain_db: f64) -> f64 {
    10.0_f64.powf(gain_db / 40.0)
}

/// One biquad filter for one channel, Direct Form II Transposed.
///
/// Coefficients and state are `f64`: low-frequency filters at 48 kHz lose precision in `f32`.
/// `process_sample` allocates nothing and cannot panic, so it is safe on the audio thread.
///
/// A parameter change is applied with [`Biquad::glide_to`]: the coefficients move in a
/// straight line to the new ones, which costs five additions per sample and no trigonometry.
/// The stability region of a biquad (`|a2| < 1`, `|a1| < 1 + a2`) is a triangle, so every
/// point on the line between two stable filters is stable too.
#[derive(Debug, Clone)]
pub struct Biquad {
    coeffs: Coefficients,
    target: Coefficients,
    step: Coefficients,
    steps_left: u32,
    z1: f64,
    z2: f64,
}

impl Biquad {
    pub fn new(coeffs: Coefficients) -> Self {
        Self {
            coeffs,
            target: coeffs,
            step: Coefficients::IDENTITY,
            steps_left: 0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Swaps the coefficients at once, cancels any glide and keeps the state.
    pub fn set_coefficients(&mut self, coeffs: Coefficients) {
        self.coeffs = coeffs;
        self.target = coeffs;
        self.steps_left = 0;
    }

    /// Moves the coefficients to `target` in a straight line over `ramp_samples` samples,
    /// starting from where they are now. With 0 samples it is an immediate swap. A target
    /// that is not finite is ignored.
    pub fn glide_to(&mut self, target: Coefficients, ramp_samples: u32) {
        if !target.is_finite() {
            return;
        }
        if ramp_samples == 0 {
            self.set_coefficients(target);
            return;
        }
        self.step = self.coeffs.step_towards(&target, f64::from(ramp_samples));
        self.target = target;
        self.steps_left = ramp_samples;
    }

    pub fn coefficients(&self) -> &Coefficients {
        &self.coeffs
    }

    pub fn is_gliding(&self) -> bool {
        self.steps_left > 0
    }

    /// Clears the filter memory. Coefficients and any glide in progress are kept.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Filters one sample. If the result is not finite (NaN or infinity in, or overflow),
    /// the state is cleared and silence is returned, so one bad sample cannot poison the
    /// filter forever.
    pub fn process_sample(&mut self, input: f32) -> f32 {
        self.process_sample_f64(f64::from(input)) as f32
    }

    /// Same as [`Biquad::process_sample`] in `f64`, so a chain of filters does not round to
    /// `f32` between stages.
    pub fn process_sample_f64(&mut self, x: f64) -> f64 {
        if self.steps_left > 0 {
            self.steps_left -= 1;
            if self.steps_left == 0 {
                self.coeffs = self.target;
            } else {
                self.coeffs.add(&self.step);
            }
        }
        let c = &self.coeffs;
        let y = c.b0 * x + self.z1;
        let z1 = c.b1 * x - c.a1 * y + self.z2;
        let z2 = c.b2 * x - c.a2 * y;

        if !(y.is_finite() && z1.is_finite() && z2.is_finite()) {
            self.reset();
            return 0.0;
        }
        // Both at once: clearing one alone at a zero crossing re-excites the resonance and
        // leaves a tiny limit cycle that never dies.
        if z1.abs() < DENORMAL_FLOOR && z2.abs() < DENORMAL_FLOOR {
            self.reset();
        } else {
            self.z1 = z1;
            self.z2 = z2;
        }
        y
    }

    /// Filters a block of one channel in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for s in samples {
            *s = self.process_sample(*s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;
    const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

    fn assert_close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected} +/- {tolerance}, got {actual}"
        );
    }

    fn coeffs(kind: FilterKind, freq: f64) -> Coefficients {
        Coefficients::new(kind, freq, SR)
    }

    #[test]
    fn identity_is_flat_and_transparent() {
        let c = Coefficients::IDENTITY;
        for f in [0.0, 100.0, 1_000.0, 20_000.0, 24_000.0] {
            assert_close(c.magnitude_db(f, SR), 0.0, 1e-12);
        }
        let mut filter = Biquad::new(c);
        let mut data = [0.5_f32, -0.25, 1.0, 0.0];
        filter.process(&mut data);
        assert_eq!(data, [0.5, -0.25, 1.0, 0.0]);
    }

    #[test]
    fn low_pass_response() {
        let c = coeffs(FilterKind::LowPass { q: BUTTERWORTH_Q }, 1_000.0);
        assert_close(c.magnitude_db(0.0, SR), 0.0, 1e-9);
        assert_close(c.magnitude_db(1_000.0, SR), -3.0103, 0.01);
        assert!(c.magnitude_db(20_000.0, SR) < -40.0);
    }

    #[test]
    fn high_pass_response() {
        let c = coeffs(FilterKind::HighPass { q: BUTTERWORTH_Q }, 1_000.0);
        assert_close(c.magnitude_db(1_000.0, SR), -3.0103, 0.01);
        assert!(c.magnitude_db(20.0, SR) < -40.0);
        assert_close(c.magnitude_db(10_000.0, SR), 0.0, 0.1);
    }

    #[test]
    fn peaking_hits_its_gain_at_the_centre_and_is_flat_at_the_ends() {
        for gain_db in [-12.0, 6.0, 12.0] {
            let c = coeffs(FilterKind::Peaking { gain_db, q: 1.0 }, 1_000.0);
            assert_close(c.magnitude_db(1_000.0, SR), gain_db, 1e-9);
            assert_close(c.magnitude_db(0.0, SR), 0.0, 1e-9);
            assert_close(c.magnitude_db(SR / 2.0, SR), 0.0, 1e-9);
        }
    }

    #[test]
    fn peaking_with_zero_gain_is_flat() {
        let c = coeffs(
            FilterKind::Peaking {
                gain_db: 0.0,
                q: 2.0,
            },
            3_000.0,
        );
        for f in [50.0, 1_000.0, 3_000.0, 15_000.0] {
            assert_close(c.magnitude_db(f, SR), 0.0, 1e-9);
        }
    }

    #[test]
    fn low_shelf_boosts_the_bottom() {
        let c = coeffs(
            FilterKind::LowShelf {
                gain_db: 6.0,
                q: BUTTERWORTH_Q,
            },
            200.0,
        );
        assert_close(c.magnitude_db(0.0, SR), 6.0, 1e-9);
        assert_close(c.magnitude_db(200.0, SR), 3.0, 0.05);
        assert_close(c.magnitude_db(SR / 2.0, SR), 0.0, 1e-9);
    }

    #[test]
    fn high_shelf_boosts_the_top() {
        let c = coeffs(
            FilterKind::HighShelf {
                gain_db: -6.0,
                q: BUTTERWORTH_Q,
            },
            8_000.0,
        );
        assert_close(c.magnitude_db(SR / 2.0, SR), -6.0, 1e-9);
        assert_close(c.magnitude_db(8_000.0, SR), -3.0, 0.05);
        assert_close(c.magnitude_db(0.0, SR), 0.0, 1e-9);
    }

    #[test]
    fn coefficients_are_finite_and_stable_everywhere() {
        let rates = [44_100.0, 48_000.0, 96_000.0];
        let freqs = [1.0, 20.0, 100.0, 1_000.0, 5_000.0, 20_000.0, 1e9];
        let qs = [0.0, 0.1, BUTTERWORTH_Q, 1.0, 5.0, 100.0];
        let gains = [-40.0, -6.0, 0.0, 6.0, 40.0];
        for sr in rates {
            for f in freqs {
                for q in qs {
                    let mut kinds = vec![FilterKind::LowPass { q }, FilterKind::HighPass { q }];
                    for gain_db in gains {
                        kinds.push(FilterKind::Peaking { gain_db, q });
                        kinds.push(FilterKind::LowShelf { gain_db, q });
                        kinds.push(FilterKind::HighShelf { gain_db, q });
                    }
                    for kind in kinds {
                        let c = Coefficients::new(kind, f, sr);
                        assert!(c.is_finite(), "{kind:?} {f} Hz @ {sr}");
                        // Poles inside the unit circle (stability triangle).
                        assert!(c.a2.abs() < 1.0, "{kind:?} {f} Hz @ {sr}: a2 = {}", c.a2);
                        assert!(
                            c.a1.abs() < 1.0 + c.a2,
                            "{kind:?} {f} Hz @ {sr}: a1 = {}",
                            c.a1
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn invalid_input_gives_identity() {
        let kind = FilterKind::Peaking {
            gain_db: 6.0,
            q: 1.0,
        };
        assert_eq!(
            Coefficients::new(kind, f64::NAN, SR),
            Coefficients::IDENTITY
        );
        assert_eq!(
            Coefficients::new(kind, 1_000.0, 0.0),
            Coefficients::IDENTITY
        );
        assert_eq!(
            Coefficients::new(kind, 1_000.0, f64::NAN),
            Coefficients::IDENTITY
        );
        let nan_gain = FilterKind::Peaking {
            gain_db: f64::NAN,
            q: 1.0,
        };
        assert_eq!(
            Coefficients::new(nan_gain, 1_000.0, SR),
            Coefficients::IDENTITY
        );
    }

    #[test]
    fn silence_in_silence_out() {
        let mut filter = Biquad::new(coeffs(
            FilterKind::Peaking {
                gain_db: 12.0,
                q: 1.0,
            },
            1_000.0,
        ));
        let mut data = [0.0_f32; 1024];
        filter.process(&mut data);
        assert!(data.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_sine_at_the_centre_is_amplified_by_the_gain() {
        let mut filter = Biquad::new(coeffs(
            FilterKind::Peaking {
                gain_db: 6.0,
                q: 1.0,
            },
            1_000.0,
        ));
        let mut data: Vec<f32> = (0..48_000)
            .map(|n| (2.0 * PI * 1_000.0 * f64::from(n) / SR).sin() as f32 * 0.5)
            .collect();
        filter.process(&mut data);

        let peak = data[43_200..].iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        let measured_db = 20.0 * f64::from(peak / 0.5).log10();
        assert_close(measured_db, 6.0, 0.05);
    }

    #[test]
    fn impulse_response_decays_and_state_is_flushed_to_zero() {
        let mut filter = Biquad::new(coeffs(
            FilterKind::Peaking {
                gain_db: 6.0,
                q: 1.0,
            },
            100.0,
        ));
        filter.process_sample(1.0);
        for _ in 0..200_000 {
            filter.process_sample(0.0);
        }
        assert_eq!(filter.z1, 0.0);
        assert_eq!(filter.z2, 0.0);
    }

    #[test]
    fn a_nan_sample_does_not_poison_the_filter() {
        let mut filter = Biquad::new(coeffs(FilterKind::LowPass { q: BUTTERWORTH_Q }, 1_000.0));
        filter.process_sample(0.7);
        assert_eq!(filter.process_sample(f32::NAN), 0.0);
        let after = filter.process_sample(0.5);
        assert!(after.is_finite());
        assert!(after != 0.0);
    }

    #[test]
    fn changing_coefficients_keeps_the_state() {
        let mut filter = Biquad::new(coeffs(FilterKind::LowPass { q: BUTTERWORTH_Q }, 1_000.0));
        filter.process_sample(1.0);
        let (z1, z2) = (filter.z1, filter.z2);
        filter.set_coefficients(coeffs(FilterKind::LowPass { q: BUTTERWORTH_Q }, 2_000.0));
        assert_eq!((filter.z1, filter.z2), (z1, z2));
        filter.reset();
        assert_eq!((filter.z1, filter.z2), (0.0, 0.0));
    }

    fn peaking(gain_db: f64, freq: f64) -> Coefficients {
        coeffs(FilterKind::Peaking { gain_db, q: 1.0 }, freq)
    }

    #[test]
    fn glide_is_linear_and_ends_exactly_on_the_target() {
        let from = peaking(0.0, 1_000.0);
        let to = peaking(12.0, 1_000.0);
        let mut filter = Biquad::new(from);
        filter.glide_to(to, 100);
        assert!(filter.is_gliding());

        for _ in 0..50 {
            filter.process_sample(0.0);
        }
        let mid = filter.coefficients();
        assert_close(mid.b0, (from.b0 + to.b0) / 2.0, 1e-12);
        assert_close(mid.a2, (from.a2 + to.a2) / 2.0, 1e-12);

        for _ in 0..50 {
            filter.process_sample(0.0);
        }
        assert!(!filter.is_gliding());
        assert_eq!(filter.coefficients(), &to);
    }

    #[test]
    fn every_step_of_a_glide_between_stable_filters_is_stable() {
        let extremes = [
            peaking(-24.0, 20.0),
            peaking(24.0, 20.0),
            peaking(24.0, 20_000.0),
            coeffs(FilterKind::LowPass { q: 20.0 }, 30.0),
            coeffs(FilterKind::HighPass { q: 20.0 }, 20_000.0),
        ];
        for from in extremes {
            for to in extremes {
                let mut filter = Biquad::new(from);
                filter.glide_to(to, 480);
                for _ in 0..480 {
                    filter.process_sample(0.1);
                    let c = filter.coefficients();
                    assert!(c.a2.abs() < 1.0, "a2 = {}", c.a2);
                    assert!(c.a1.abs() < 1.0 + c.a2, "a1 = {}, a2 = {}", c.a1, c.a2);
                }
            }
        }
    }

    #[test]
    fn glide_retargeted_midway_starts_from_the_current_coefficients() {
        let mut filter = Biquad::new(peaking(0.0, 1_000.0));
        filter.glide_to(peaking(12.0, 1_000.0), 100);
        for _ in 0..40 {
            filter.process_sample(0.0);
        }
        let before = *filter.coefficients();
        filter.glide_to(peaking(0.0, 1_000.0), 100);
        filter.process_sample(0.0);
        assert_close(filter.coefficients().b0, before.b0, 0.01);
    }

    #[test]
    fn glide_with_zero_samples_is_immediate_and_set_coefficients_cancels_it() {
        let to = peaking(6.0, 500.0);
        let mut filter = Biquad::new(Coefficients::IDENTITY);
        filter.glide_to(to, 0);
        assert_eq!(filter.coefficients(), &to);

        filter.glide_to(peaking(-6.0, 500.0), 100);
        filter.set_coefficients(to);
        assert!(!filter.is_gliding());
        filter.process_sample(0.0);
        assert_eq!(filter.coefficients(), &to);
    }

    #[test]
    fn glide_ignores_a_non_finite_target() {
        let mut filter = Biquad::new(Coefficients::IDENTITY);
        let broken = Coefficients {
            b0: f64::NAN,
            ..Coefficients::IDENTITY
        };
        filter.glide_to(broken, 100);
        assert!(!filter.is_gliding());
        assert_eq!(filter.coefficients(), &Coefficients::IDENTITY);
    }
}
