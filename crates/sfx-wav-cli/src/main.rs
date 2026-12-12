use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use sfx_wav_cli::{Options, Report};

/// Applies an EQ preset (JSON) to a WAV file and writes the result.
///
/// The chain is: preamp (automatic headroom plus --gain), the EQ, then --balance.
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
    /// Extra volume in dB, added to the preamp (for example 6 to win back the headroom)
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    gain: f32,
    /// Left/right balance from -1 (all left) to 1 (all right); 0 is the centre
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    balance: f32,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let options = Options {
        headroom: !args.no_headroom,
        gain_db: args.gain,
        balance: args.balance,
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
    println!("preamp: {}", describe_preamp(&report, options));
    if report.balance != 0.0 {
        println!("balance: {:+.2}", report.balance);
    }
    if stats.clipped > 0 {
        eprintln!(
            "warning: {} samples were above full scale and were clipped; lower the gain \
             of the boosted bands{}",
            stats.clipped,
            if options.headroom {
                " or --gain"
            } else {
                ", or remove --no-headroom"
            }
        );
    }
    Ok(())
}

fn describe_preamp(report: &Report, options: Options) -> String {
    match (options.headroom, options.gain_db != 0.0) {
        (true, false) => format!(
            "{:.1} dB (automatic headroom for the EQ's boosts)",
            report.preamp_db
        ),
        (true, true) => format!(
            "{:.1} dB (headroom {:.1} dB, gain {:+.1} dB)",
            report.preamp_db, report.headroom_db, options.gain_db
        ),
        (false, true) => format!(
            "{:.1} dB (gain {:+.1} dB, no headroom)",
            report.preamp_db, options.gain_db
        ),
        (false, false) => "off (--no-headroom)".to_string(),
    }
}
