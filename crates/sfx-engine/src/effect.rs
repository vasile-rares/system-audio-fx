use crate::{AudioBuffer, StreamConfig};

/// Describes one parameter of an effect, for the interface and for validation.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamInfo {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

impl ParamInfo {
    pub fn new(name: impl Into<String>, min: f32, max: f32, default: f32) -> Self {
        Self {
            name: name.into(),
            min,
            max,
            default,
        }
    }

    /// Limits `value` to `min..=max`; NaN becomes the default.
    pub fn clamp(&self, value: f32) -> f32 {
        if value.is_nan() {
            self.default
        } else {
            value.clamp(self.min, self.max)
        }
    }
}

/// The one interface every effect implements, built-in or external.
///
/// Only `process` and `set_param` may be called on the audio thread; they must follow the
/// audio-thread rules in `crates/CLAUDE.md`. The rest run on other threads.
pub trait Effect: Send {
    /// Called before processing starts and whenever the stream format changes.
    /// May allocate; recompute coefficients and size buffers here.
    fn prepare(&mut self, config: StreamConfig);

    /// Clears internal state (filter memory, delay lines) without changing parameters.
    fn reset(&mut self) {}

    /// Called when the stream stops. The effect may free what only streaming needs (threads,
    /// big buffers); `prepare` is called again before anything is processed.
    fn release(&mut self) {}

    fn params(&self) -> Vec<ParamInfo>;

    /// Sets parameter `index`. Out-of-range values are clamped, unknown indexes ignored.
    fn set_param(&mut self, index: usize, value: f32);

    /// Latency this effect adds, in frames. The engine sums these and reports the total.
    fn latency_samples(&self) -> usize {
        0
    }

    /// Processes the block in place.
    fn process(&mut self, buf: &mut AudioBuffer<'_>);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Gain {
        info: ParamInfo,
        factor: f32,
    }

    impl Gain {
        fn new() -> Self {
            Self {
                info: ParamInfo::new("factor", 0.0, 4.0, 1.0),
                factor: 1.0,
            }
        }
    }

    impl Effect for Gain {
        fn prepare(&mut self, _config: StreamConfig) {}

        fn params(&self) -> Vec<ParamInfo> {
            vec![self.info.clone()]
        }

        fn set_param(&mut self, index: usize, value: f32) {
            if index == 0 {
                self.factor = self.info.clamp(value);
            }
        }

        fn process(&mut self, buf: &mut AudioBuffer<'_>) {
            for s in buf.samples_mut() {
                *s *= self.factor;
            }
        }
    }

    #[test]
    fn clamp_limits_to_range_and_replaces_nan() {
        let p = ParamInfo::new("x", -1.0, 1.0, 0.25);
        assert_eq!(p.clamp(5.0), 1.0);
        assert_eq!(p.clamp(-5.0), -1.0);
        assert_eq!(p.clamp(0.5), 0.5);
        assert_eq!(p.clamp(f32::NAN), 0.25);
    }

    #[test]
    fn effect_works_through_a_trait_object() {
        let mut fx: Box<dyn Effect> = Box::new(Gain::new());
        fx.prepare(StreamConfig::new(48_000, 2));
        fx.set_param(0, 2.0);

        let mut data = [0.5_f32, -0.5, 0.25, -0.25];
        let mut buf = AudioBuffer::new(&mut data, 2).unwrap();
        fx.process(&mut buf);

        assert_eq!(data, [1.0, -1.0, 0.5, -0.5]);
    }

    #[test]
    fn set_param_clamps_and_ignores_unknown_index() {
        let mut fx = Gain::new();
        fx.set_param(0, 100.0);
        fx.set_param(7, 0.0);
        assert_eq!(fx.factor, 4.0);
    }

    #[test]
    fn default_latency_is_zero() {
        assert_eq!(Gain::new().latency_samples(), 0);
    }

    #[test]
    fn silence_in_silence_out() {
        let mut fx = Gain::new();
        let mut data = [0.0_f32; 16];
        let mut buf = AudioBuffer::new(&mut data, 2).unwrap();
        fx.process(&mut buf);
        assert!(data.iter().all(|&s| s == 0.0));
    }
}
