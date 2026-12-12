/// Format of the audio stream an effect is about to process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    pub sample_rate: u32,
    pub channels: usize,
}

impl StreamConfig {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        Self {
            sample_rate,
            channels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_stores_fields() {
        let config = StreamConfig::new(48_000, 2);
        assert_eq!(config.sample_rate, 48_000);
        assert_eq!(config.channels, 2);
    }
}
