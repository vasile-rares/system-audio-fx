//! `sfx-wav-cli`: applies an EQ preset to a WAV file, offline.
//!
//! The logic lives here so it can be tested; `main.rs` only reads the command line and
//! prints the result.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod preset;
pub mod wav;

use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::Path;

use anyhow::{Context, Result, bail};
use sfx_engine::{Effect, ParametricEq, Preamp};

use preset::{Preset, limit_warnings};
use wav::Stats;

/// What to do besides applying the EQ.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Lower the volume before the EQ by the EQ's largest boost, so boosted bands do not
    /// clip. On by default in the command line.
    pub headroom: bool,
}

/// The outcome of [`run`].
#[derive(Debug)]
pub struct Report {
    pub stats: Stats,
    /// Preset values that were outside the allowed range and had to be limited.
    pub warnings: Vec<String>,
    /// The preamp gain that was applied before the EQ, in dB (0 when headroom is off or
    /// the EQ does not boost).
    pub preamp_db: f32,
}

/// Reads `input`, applies the EQ described by `preset` and writes `output`.
///
/// If processing fails, the half-written output file is removed.
pub fn run(input: &Path, output: &Path, preset: &Path, options: Options) -> Result<Report> {
    let bands = Preset::load(preset)?.eq_bands();
    let eq = ParametricEq::new(bands.clone());
    let warnings = limit_warnings(&bands, &eq.params());

    if is_same_file(input, output) {
        bail!("the output must be a different file from the input");
    }
    let file = File::open(input).with_context(|| format!("cannot open {}", input.display()))?;
    let reader = wav::open(BufReader::new(file))?;

    // The EQ's response depends slightly on the sample rate, so the preamp is set once the
    // file's header has been read.
    let preamp = Preamp::new(if options.headroom {
        eq.headroom_db(f64::from(reader.spec().sample_rate))
    } else {
        0.0
    });
    let preamp_db = preamp.gain_db();
    let mut effects: Vec<Box<dyn Effect>> = vec![Box::new(preamp), Box::new(eq)];

    let writer = BufWriter::new(
        File::create(output).with_context(|| format!("cannot create {}", output.display()))?,
    );
    match wav::process(reader, writer, &mut effects) {
        Ok(stats) => Ok(Report {
            stats,
            warnings,
            preamp_db,
        }),
        Err(err) => {
            let _ = fs::remove_file(output);
            Err(err)
        }
    }
}

/// True when both paths point to the same existing file (so creating the output would
/// erase the input).
fn is_same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
