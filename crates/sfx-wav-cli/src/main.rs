use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

/// Applies an effect chain (a JSON config) to a WAV file and writes the result.
///
/// The config is the same file the system-wide engine reads: a `chain` of `preamp`, `eq` and
/// `balance` nodes, processed in order, with `"headroom": "auto"` making room for the EQ's
/// boosts.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// WAV file to read (16, 24 or 32-bit integer, or 32-bit float)
    input: PathBuf,
    /// WAV file to write, in the same format as the input
    output: PathBuf,
    /// The effect chain, a JSON config file
    #[arg(long)]
    config: PathBuf,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let report = sfx_wav_cli::run(&args.input, &args.output, &args.config)?;

    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    let stats = &report.stats;
    let seconds = stats.frames as f64 / f64::from(stats.spec.sample_rate);
    println!(
        "{} written: {} Hz, {} ch, {} frames ({seconds:.1} s), peak {:.1} dBFS",
        args.output.display(),
        stats.spec.sample_rate,
        stats.spec.channels,
        stats.frames,
        20.0 * f64::from(stats.peak).log10(),
    );
    println!("chain: {}", report.summary);
    if report.headroom_db != 0.0 {
        println!(
            "headroom: {:.1} dB (automatic, for the EQ's boosts)",
            report.headroom_db
        );
    }
    if stats.clipped > 0 {
        eprintln!(
            "warning: {} samples were above full scale and were clipped; lower the gain \
             of the boosted bands or the preamp, or use \"headroom\": \"auto\"",
            stats.clipped
        );
    }
    Ok(())
}
