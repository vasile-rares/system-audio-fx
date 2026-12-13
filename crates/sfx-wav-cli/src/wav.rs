use std::io::{Read, Seek, Write};

use anyhow::{Context, Result, bail, ensure};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use sfx_engine::{AudioBuffer, Graph, StreamConfig};

/// Frames processed at a time. The file is streamed, so its size does not matter.
const BLOCK_FRAMES: usize = 512;

/// The sample formats this tool reads and writes (the output keeps the input's format).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Int16,
    Int24,
    Int32,
    Float32,
}

impl Format {
    fn from_spec(spec: &WavSpec) -> Result<Self> {
        match (spec.sample_format, spec.bits_per_sample) {
            (SampleFormat::Int, 16) => Ok(Self::Int16),
            (SampleFormat::Int, 24) => Ok(Self::Int24),
            (SampleFormat::Int, 32) => Ok(Self::Int32),
            (SampleFormat::Float, 32) => Ok(Self::Float32),
            (format, bits) => bail!(
                "unsupported WAV format: {bits}-bit {format:?} \
                 (supported: 16, 24 and 32-bit integer, 32-bit float)"
            ),
        }
    }
}

/// What happened while processing a file.
#[derive(Debug, Clone)]
pub struct Stats {
    pub spec: WavSpec,
    pub frames: u64,
    /// Largest absolute sample after the effects, as a fraction of full scale.
    pub peak: f32,
    /// Samples that did not fit the integer output format and were limited to its range.
    pub clipped: u64,
}

/// Opens `input` as a WAV file (reads its header).
pub fn open<R: Read>(input: R) -> Result<WavReader<R>> {
    WavReader::new(input).context("the input is not a valid WAV file")
}

/// Runs the audio of `reader` through `graph` and writes the result to `output` in the same
/// sample format. The graph must have been prepared for the file's sample rate and channels.
pub fn process<R: Read, W: Write + Seek>(
    mut reader: WavReader<R>,
    output: W,
    graph: &mut Graph,
) -> Result<Stats> {
    let spec = reader.spec();
    let format = Format::from_spec(&spec)?;
    let channels = usize::from(spec.channels);
    ensure!(channels > 0, "the input has no channels");

    ensure!(
        graph.stream() == StreamConfig::new(spec.sample_rate, channels),
        "the effect chain was built for another sample rate or channel count than the file"
    );
    let mut writer = WavWriter::new(output, spec).context("cannot start the output WAV")?;
    let mut stats = Stats {
        spec,
        frames: 0,
        peak: 0.0,
        clipped: 0,
    };

    let mut block: Vec<f32> = Vec::with_capacity(BLOCK_FRAMES * channels);
    let mut source = sample_source(&mut reader, format);
    loop {
        block.clear();
        for sample in source.by_ref().take(BLOCK_FRAMES * channels) {
            block.push(sample.context("error while reading samples")?);
        }
        if block.is_empty() {
            break;
        }
        ensure!(
            block.len().is_multiple_of(channels),
            "the input ends in the middle of a frame"
        );

        let mut buf = AudioBuffer::new(&mut block, channels)?;
        graph.process(&mut buf);

        stats.frames += (block.len() / channels) as u64;
        write_block(&mut writer, &block, format, &mut stats)?;
    }
    writer.finalize().context("cannot finish the output WAV")?;
    Ok(stats)
}

/// The input samples as `f32` in -1.0..1.0, whatever the file's format.
fn sample_source<R: Read>(
    reader: &mut WavReader<R>,
    format: Format,
) -> Box<dyn Iterator<Item = hound::Result<f32>> + '_> {
    match format {
        Format::Float32 => Box::new(reader.samples::<f32>()),
        Format::Int16 => Box::new(
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| f32::from(v) / 32_768.0)),
        ),
        Format::Int24 => Box::new(
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / 8_388_608.0)),
        ),
        Format::Int32 => Box::new(
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| (f64::from(v) / 2_147_483_648.0) as f32)),
        ),
    }
}

fn write_block<W: Write + Seek>(
    writer: &mut WavWriter<W>,
    block: &[f32],
    format: Format,
    stats: &mut Stats,
) -> Result<()> {
    for &sample in block {
        stats.peak = stats.peak.max(sample.abs());
        match format {
            Format::Float32 => writer.write_sample(sample)?,
            Format::Int16 => {
                writer.write_sample(quantize(sample, 32_768.0, &mut stats.clipped) as i16)?;
            }
            Format::Int24 => {
                writer.write_sample(quantize(sample, 8_388_608.0, &mut stats.clipped))?;
            }
            Format::Int32 => {
                writer.write_sample(quantize(sample, 2_147_483_648.0, &mut stats.clipped))?;
            }
        }
    }
    Ok(())
}

/// Converts -1.0..1.0 to an integer with `scale` as full scale, limiting values that do not
/// fit (and counting them). Not-a-number becomes 0.
fn quantize(sample: f32, scale: f64, clipped: &mut u64) -> i32 {
    let value = (f64::from(sample) * scale).round();
    let (min, max) = (-scale, scale - 1.0);
    if value < min || value > max {
        *clipped += 1;
    }
    value.clamp(min, max) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{Effect, EqBand, ParametricEq, Preamp};
    use std::f64::consts::PI;
    use std::io::Cursor;

    fn spec(channels: u16, bits: u16, format: SampleFormat) -> WavSpec {
        WavSpec {
            channels,
            sample_rate: 48_000,
            bits_per_sample: bits,
            sample_format: format,
        }
    }

    fn sine(frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .map(|n| (2.0 * PI * 1_000.0 * n as f64 / 48_000.0).sin() as f32 * amplitude)
            .collect()
    }

    /// Same mono signal on both channels of a stereo float WAV.
    fn float_stereo_wav(mono: &[f32]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let mut writer = WavWriter::new(&mut out, spec(2, 32, SampleFormat::Float)).unwrap();
        for &s in mono {
            writer.write_sample(s).unwrap();
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();
        out.into_inner()
    }

    fn int_wav<S: hound::Sample + Copy>(spec: WavSpec, samples: &[S]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let mut writer = WavWriter::new(&mut out, spec).unwrap();
        for &s in samples {
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();
        out.into_inner()
    }

    fn run_chain(wav: &[u8], effects: Vec<Box<dyn Effect>>) -> (Vec<u8>, Stats) {
        let mut out = Cursor::new(Vec::new());
        let reader = open(Cursor::new(wav)).unwrap();
        let spec = reader.spec();
        let stream = StreamConfig::new(spec.sample_rate, usize::from(spec.channels));
        let mut graph = Graph::from_effects(effects, stream);
        let stats = process(reader, &mut out, &mut graph).unwrap();
        (out.into_inner(), stats)
    }

    fn run(wav: &[u8], effect: impl Effect + 'static) -> (Vec<u8>, Stats) {
        run_chain(wav, vec![Box::new(effect)])
    }

    fn read_f32(wav: &[u8]) -> Vec<f32> {
        WavReader::new(Cursor::new(wav))
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect()
    }

    fn read_i16(wav: &[u8]) -> Vec<i16> {
        WavReader::new(Cursor::new(wav))
            .unwrap()
            .samples::<i16>()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn an_empty_eq_leaves_a_float_file_unchanged() {
        let wav = float_stereo_wav(&sine(1_000, 0.5));
        let (out, stats) = run(&wav, ParametricEq::new(Vec::new()));
        assert_eq!(read_f32(&out), read_f32(&wav));
        assert_eq!(stats.frames, 1_000);
        assert_eq!(stats.clipped, 0);
    }

    #[test]
    fn the_eq_changes_the_level() {
        let wav = float_stereo_wav(&sine(48_000, 0.25));
        let eq = ParametricEq::new(vec![EqBand::peaking(1_000.0, 6.0, 1.0)]);
        let (out, stats) = run(&wav, eq);

        let samples = read_f32(&out);
        assert_eq!(samples.len(), 96_000);
        let tail_peak = samples[90_000..]
            .iter()
            .fold(0.0_f32, |m, s| m.max(s.abs()));
        let gain_db = 20.0 * f64::from(tail_peak / 0.25).log10();
        assert!((gain_db - 6.0).abs() < 0.05, "gain {gain_db} dB");
        assert!((stats.peak - tail_peak).abs() < 0.01, "peak {}", stats.peak);
    }

    #[test]
    fn blocks_do_not_change_the_result() {
        // 2000 frames is several blocks plus a partial one; the filter state must carry over.
        let mono = sine(2_000, 0.5);
        let bands = vec![
            EqBand::peaking(1_000.0, 9.0, 2.0),
            EqBand::low_shelf(200.0, 4.0),
        ];

        let (out, _) = run(&float_stereo_wav(&mono), ParametricEq::new(bands.clone()));
        let from_file = read_f32(&out);

        let mut whole: Vec<f32> = mono.iter().flat_map(|&s| [s, s]).collect();
        let mut eq = ParametricEq::new(bands);
        eq.prepare(StreamConfig::new(48_000, 2));
        eq.process(&mut AudioBuffer::new(&mut whole, 2).unwrap());

        assert_eq!(from_file, whole);
    }

    #[test]
    fn int16_round_trips_exactly_through_a_flat_eq() {
        let samples: Vec<i16> = (-500..500).map(|n| n * 60).collect();
        let wav = int_wav(spec(2, 16, SampleFormat::Int), &samples);
        let (out, stats) = run(&wav, ParametricEq::new(Vec::new()));
        assert_eq!(read_i16(&out), samples);
        assert_eq!(stats.clipped, 0);
        assert_eq!(stats.spec.bits_per_sample, 16);
    }

    #[test]
    fn int24_round_trips_exactly_through_a_flat_eq() {
        let samples: Vec<i32> = (-500..500).map(|n| n * 16_000).collect();
        let wav = int_wav(spec(2, 24, SampleFormat::Int), &samples);
        let (out, _) = run(&wav, ParametricEq::new(Vec::new()));
        let back: Vec<i32> = WavReader::new(Cursor::new(out))
            .unwrap()
            .samples::<i32>()
            .map(Result::unwrap)
            .collect();
        assert_eq!(back, samples);
    }

    #[test]
    fn samples_that_do_not_fit_are_limited_and_counted() {
        let loud: Vec<i16> = (0..4_800)
            .map(|n| (30_000.0 * (2.0 * PI * 1_000.0 * f64::from(n) / 48_000.0).sin()) as i16)
            .collect();
        let wav = int_wav(spec(1, 16, SampleFormat::Int), &loud);
        let eq = ParametricEq::new(vec![EqBand::peaking(1_000.0, 12.0, 1.0)]);
        let (out, stats) = run(&wav, eq);

        assert!(stats.clipped > 0);
        assert!(stats.peak > 1.0);
        let samples = read_i16(&out);
        assert!(samples.contains(&i16::MAX) || samples.contains(&i16::MIN));
    }

    #[test]
    fn unsupported_formats_are_reported_by_name() {
        let wav = int_wav(spec(1, 8, SampleFormat::Int), &[0_i8, 1, 2]);
        let reader = open(Cursor::new(wav)).unwrap();
        let mut graph = Graph::from_effects(Vec::new(), StreamConfig::new(48_000, 1));
        let err = process(reader, Cursor::new(Vec::new()), &mut graph).unwrap_err();
        assert!(err.to_string().contains("8-bit"), "{err}");
    }

    #[test]
    fn a_graph_built_for_another_stream_is_refused() {
        let wav = float_stereo_wav(&sine(100, 0.5));
        let reader = open(Cursor::new(wav)).unwrap();
        let mut graph = Graph::from_effects(Vec::new(), StreamConfig::new(44_100, 2));
        let err = process(reader, Cursor::new(Vec::new()), &mut graph).unwrap_err();
        assert!(err.to_string().contains("another sample rate"), "{err}");
    }

    #[test]
    fn something_that_is_not_a_wav_is_rejected() {
        let err = open(Cursor::new(b"definitely not a wav file".to_vec()))
            .err()
            .unwrap();
        assert!(err.to_string().contains("not a valid WAV"), "{err}");
    }

    #[test]
    fn effects_run_in_order_one_after_the_other() {
        // Preamp -6.02 dB then an empty EQ: every sample is halved.
        let mono = sine(1_000, 0.8);
        let (out, _) = run_chain(
            &float_stereo_wav(&mono),
            vec![
                Box::new(Preamp::new(-6.0206)),
                Box::new(ParametricEq::new(Vec::new())),
            ],
        );
        for (got, original) in read_f32(&out).iter().zip(mono.iter().flat_map(|&s| [s, s])) {
            assert!((got - original * 0.5).abs() < 1e-4, "{got} vs {original}");
        }
    }

    #[test]
    fn a_preamp_with_headroom_removes_the_clipping() {
        let loud: Vec<i16> = (0..4_800)
            .map(|n| (30_000.0 * (2.0 * PI * 1_000.0 * f64::from(n) / 48_000.0).sin()) as i16)
            .collect();
        let wav = int_wav(spec(1, 16, SampleFormat::Int), &loud);
        let bands = vec![EqBand::peaking(1_000.0, 12.0, 1.0)];

        let (_, bare) = run(&wav, ParametricEq::new(bands.clone()));
        assert!(bare.clipped > 0);

        let eq = ParametricEq::new(bands);
        let preamp = Preamp::new(eq.headroom_db(48_000.0));
        let (_, protected) = run_chain(&wav, vec![Box::new(preamp), Box::new(eq)]);
        assert_eq!(protected.clipped, 0);
        assert!(protected.peak <= 1.0, "peak {}", protected.peak);
    }

    #[test]
    fn quantize_limits_and_counts() {
        let mut clipped = 0;
        assert_eq!(quantize(0.5, 32_768.0, &mut clipped), 16_384);
        assert_eq!(quantize(1.0, 32_768.0, &mut clipped), 32_767);
        assert_eq!(quantize(-1.0, 32_768.0, &mut clipped), -32_768);
        assert_eq!(clipped, 1);
        assert_eq!(quantize(f32::NAN, 32_768.0, &mut clipped), 0);
    }
}
