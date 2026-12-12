use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use sfx_wav_cli::Options;

/// Applies an EQ preset (JSON) to a WAV file and writes the result.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// WAV file to read (16, 24 or 32-bit integer, or 32-bit float)
    input: PathBuf,
    /// WAV file to write, in the same format as the input
    output: PathBuf,
    /// EQ preset, a JSON file
    #[arg(long)]
    preset: PathBuf,
    /// Do not lower the volume to make room for the EQ's boosts (boosted audio may clip)
    #[arg(long)]
    no_headroom: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let options = Options {
        headroom: !args.no_headroom,
    };
    let report = sfx_wav_cli::run(&args.input, &args.output, &args.preset, options)?;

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
    if options.headroom {
        println!(
            "preamp: {:.1} dB (automatic headroom for the EQ's boosts)",
            report.preamp_db
        );
    } else {
        println!("preamp: off (--no-headroom)");
    }
    if stats.clipped > 0 {
        eprintln!(
            "warning: {} samples were above full scale and were clipped; lower the gain \
             of the boosted bands{}",
            stats.clipped,
            if options.headroom {
                ""
            } else {
                ", or remove --no-headroom"
            }
        );
    }
    Ok(())
}
