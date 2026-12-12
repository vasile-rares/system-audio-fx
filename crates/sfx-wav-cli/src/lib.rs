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
use sfx_engine::{Balance, Effect, ParametricEq, Preamp};

use preset::{Preset, limit_warnings};
use wav::Stats;

/// What to do besides applying the EQ.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Lower the volume before the EQ by the EQ's largest boost, so boosted bands do not
    /// clip. On by default in the command line.
    pub headroom: bool,
    /// Extra volume in dB, added to the preamp (so it can win back what headroom took).
    pub gain_db: f32,
    /// Left/right balance, -1 (left) to +1 (right).
    pub balance: f32,
}

/// The outcome of [`run`].
#[derive(Debug)]
pub struct Report {
    pub stats: Stats,
    /// Things that were not done exactly as asked (values limited, options without effect).
    pub warnings: Vec<String>,
    /// The automatic headroom, in dB (0 when it is off or the EQ does not boost).
    pub headroom_db: f32,
    /// The preamp gain that was applied before the EQ: headroom plus `Options::gain_db`.
    pub preamp_db: f32,
    /// The balance that was applied after the EQ.
    pub balance: f32,
}

/// Reads `input`, applies the EQ described by `preset` and writes `output`.
///
/// The chain is preamp, EQ, balance. If processing fails, the half-written output file is
/// removed.
pub fn run(input: &Path, output: &Path, preset: &Path, options: Options) -> Result<Report> {
    let bands = Preset::load(preset)?.eq_bands();
    let eq = ParametricEq::new(bands.clone());
    let mut warnings = limit_warnings(&bands, &eq.params());

    if is_same_file(input, output) {
        bail!("the output must be a different file from the input");
    }
    let file = File::open(input).with_context(|| format!("cannot open {}", input.display()))?;
    let reader = wav::open(BufReader::new(file))?;
    let spec = reader.spec();

    // The EQ's response depends slightly on the sample rate, so the preamp is set once the
    // file's header has been read.
    let headroom_db = if options.headroom {
        eq.headroom_db(f64::from(spec.sample_rate))
    } else {
        0.0
    };
    let preamp = Preamp::new(headroom_db + options.gain_db);
    let balance = Balance::new(options.balance);
    let (preamp_db, balance_value) = (preamp.gain_db(), balance.balance());

    if (headroom_db + options.gain_db - preamp_db).abs() > 1e-3 {
        warnings.push(format!(
            "preamp: {:.1} dB is outside the allowed range, using {preamp_db:.1} dB",
            headroom_db + options.gain_db
        ));
    }
    if (options.balance - balance_value).abs() > 1e-6 {
        warnings.push(format!(
            "balance: {} is outside -1..1, using {balance_value}",
            options.balance
        ));
    }
    if balance_value != 0.0 && spec.channels < 2 {
        warnings.push("balance has no effect on a mono file".to_string());
    }

    let mut effects: Vec<Box<dyn Effect>> = vec![Box::new(preamp), Box::new(eq), Box::new(balance)];
    let writer = BufWriter::new(
        File::create(output).with_context(|| format!("cannot create {}", output.display()))?,
    );
    match wav::process(reader, writer, &mut effects) {
        Ok(stats) => Ok(Report {
            stats,
            warnings,
            headroom_db,
            preamp_db,
            balance: balance_value,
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
