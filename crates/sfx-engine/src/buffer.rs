use std::fmt;

/// Why an [`AudioBuffer`] could not be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferError {
    ZeroChannels,
    PartialFrame { len: usize, channels: usize },
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroChannels => write!(f, "a buffer needs at least one channel"),
            Self::PartialFrame { len, channels } => {
                write!(
                    f,
                    "{len} samples do not fill whole frames of {channels} channels"
                )
            }
        }
    }
}

impl std::error::Error for BufferError {}

/// A block of interleaved `f32` samples (`L R L R ...`), borrowed from the host.
///
/// It owns nothing and never allocates: the APO hands us a slice, we wrap it and process it
/// in place. A *frame* is one sample per channel.
#[derive(Debug)]
pub struct AudioBuffer<'a> {
    samples: &'a mut [f32],
    channels: usize,
}

impl<'a> AudioBuffer<'a> {
    pub fn new(samples: &'a mut [f32], channels: usize) -> Result<Self, BufferError> {
        if channels == 0 {
            return Err(BufferError::ZeroChannels);
        }
        if !samples.chunks_exact(channels).remainder().is_empty() {
            return Err(BufferError::PartialFrame {
                len: samples.len(),
                channels,
            });
        }
        Ok(Self { samples, channels })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }

    pub fn samples(&self) -> &[f32] {
        self.samples
    }

    pub fn samples_mut(&mut self) -> &mut [f32] {
        self.samples
    }

    /// Iterates over frames; each item has exactly `channels()` samples.
    pub fn frames_iter(&self) -> impl Iterator<Item = &[f32]> {
        self.samples.chunks_exact(self.channels)
    }

    pub fn frames_iter_mut(&mut self) -> impl Iterator<Item = &mut [f32]> {
        self.samples.chunks_exact_mut(self.channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_frames_and_channels() {
        let mut data = [0.0_f32; 8];
        let buf = AudioBuffer::new(&mut data, 2).unwrap();
        assert_eq!(buf.channels(), 2);
        assert_eq!(buf.frames(), 4);
    }

    #[test]
    fn empty_buffer_has_no_frames() {
        let mut data: [f32; 0] = [];
        let buf = AudioBuffer::new(&mut data, 2).unwrap();
        assert_eq!(buf.frames(), 0);
        assert_eq!(buf.frames_iter().count(), 0);
    }

    #[test]
    fn rejects_zero_channels() {
        let mut data = [0.0_f32; 4];
        assert_eq!(
            AudioBuffer::new(&mut data, 0).unwrap_err(),
            BufferError::ZeroChannels
        );
    }

    #[test]
    fn rejects_partial_frame() {
        let mut data = [0.0_f32; 5];
        assert_eq!(
            AudioBuffer::new(&mut data, 2).unwrap_err(),
            BufferError::PartialFrame {
                len: 5,
                channels: 2
            }
        );
    }

    #[test]
    fn frames_are_interleaved_groups() {
        let mut data = [1.0, 2.0, 3.0, 4.0];
        let buf = AudioBuffer::new(&mut data, 2).unwrap();
        let frames: Vec<&[f32]> = buf.frames_iter().collect();
        assert_eq!(frames, [&[1.0, 2.0][..], &[3.0, 4.0][..]]);
    }

    #[test]
    fn frames_iter_mut_edits_the_original_slice() {
        let mut data = [1.0, 2.0, 3.0, 4.0];
        {
            let mut buf = AudioBuffer::new(&mut data, 2).unwrap();
            for frame in buf.frames_iter_mut() {
                frame[1] = 0.0;
            }
        }
        assert_eq!(data, [1.0, 0.0, 3.0, 0.0]);
    }
}
