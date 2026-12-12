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
use sfx_engine::{Effect, ParametricEq};

use preset::{Preset, limit_warnings};
use wav::Stats;

/// The outcome of [`run`].
#[derive(Debug)]
pub struct Report {
    pub stats: Stats,
    /// Preset values that were outside the allowed range and had to be limited.
    pub warnings: Vec<String>,
}

/// Reads `input`, applies the EQ described by `preset` and writes `output`.
///
/// If processing fails, the half-written output file is removed.
pub fn run(input: &Path, output: &Path, preset: &Path) -> Result<Report> {
    let bands = Preset::load(preset)?.eq_bands();
    let mut eq = ParametricEq::new(bands.clone());
    let warnings = limit_warnings(&bands, &eq.params());

    if is_same_file(input, output) {
        bail!("the output must be a different file from the input");
    }
    let reader = BufReader::new(
        File::open(input).with_context(|| format!("cannot open {}", input.display()))?,
    );
    let writer = BufWriter::new(
        File::create(output).with_context(|| format!("cannot create {}", output.display()))?,
    );

    match wav::process(reader, writer, &mut eq) {
        Ok(stats) => Ok(Report { stats, warnings }),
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
