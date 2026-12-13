//! `sfx-wav-cli`: applies an effect chain (the engine's JSON config) to a WAV file, offline.
//!
//! The logic lives here so it can be tested; `main.rs` only reads the command line and
//! prints the result.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod wav;

use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::Path;

use anyhow::{Context, Result, bail};
use sfx_engine::{Compiled, Config, StreamConfig};

use wav::Stats;

/// The outcome of [`run`].
#[derive(Debug)]
pub struct Report {
    pub stats: Stats,
    /// Things that were not done exactly as asked (values limited, options without effect).
    pub warnings: Vec<String>,
    /// The automatic headroom, in dB (0 when it is off or the EQs do not boost).
    pub headroom_db: f32,
    /// The chain that ran, in one line (see `Compiled::summary`).
    pub summary: String,
}

/// Reads `input`, applies the chain described by the config file `config` and writes
/// `output`.
///
/// The chain is built for the file's sample rate and channel count, so the config is checked
/// and compiled before the output file is created. If processing fails, the half-written
/// output file is removed.
pub fn run(input: &Path, output: &Path, config: &Path) -> Result<Report> {
    let text = fs::read_to_string(config)
        .with_context(|| format!("cannot read the config {}", config.display()))?;
    let config =
        Config::parse(&text).with_context(|| format!("invalid config {}", config.display()))?;

    if is_same_file(input, output) {
        bail!("the output must be a different file from the input");
    }
    let file = File::open(input).with_context(|| format!("cannot open {}", input.display()))?;
    let reader = wav::open(BufReader::new(file))?;
    let spec = reader.spec();
    if spec.channels == 0 {
        bail!("the input has no channels");
    }

    // The EQ's response (and so the headroom) depends slightly on the sample rate, so the
    // chain is built once the file's header has been read.
    let stream = StreamConfig::new(spec.sample_rate, usize::from(spec.channels));
    let Compiled {
        mut graph,
        warnings,
        headroom_db,
        summary,
    } = config.compile(stream);

    let writer = BufWriter::new(
        File::create(output).with_context(|| format!("cannot create {}", output.display()))?,
    );
    match wav::process(reader, writer, &mut graph) {
        Ok(stats) => Ok(Report {
            stats,
            warnings,
            headroom_db,
            summary,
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
