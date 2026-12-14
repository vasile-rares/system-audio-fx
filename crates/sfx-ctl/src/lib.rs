//! `sfx-ctl`: talks to the tray over the pipe.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::io::Write;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sfx_ipc::client::PipeClient;
use sfx_ipc::paths::PIPE_NAME;
use sfx_ipc::protocol::{EndpointStatus, EngineState, StatusResult};

#[derive(Debug, Parser)]
#[command(
    name = "sfx-ctl",
    version,
    about = "Controls the system-audio-fx tray service"
)]
pub struct Cli {
    /// The pipe the tray listens on.
    #[arg(long, default_value = PIPE_NAME)]
    pub pipe: String,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Shows every endpoint: engine state, stream, levels and live values.
    Status {
        /// Prints the tray's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Lists the parameters `set` accepts for the current config.
    Params,
    /// Sets a live parameter, e.g. `set pre.gain_db -6`. Not saved to the config file.
    Set {
        path: String,
        #[arg(allow_negative_numbers = true)]
        value: f32,
    },
    /// Forgets every live value; the config file shows again.
    Clear,
}

pub fn run(cli: Cli, out: &mut impl Write) -> Result<()> {
    let mut client = PipeClient::connect(&cli.pipe)?;
    match cli.command {
        Command::Status { json } => {
            let status = client.status()?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&status)?)?;
            } else {
                write!(out, "{}", render_status(&status))?;
            }
        }
        Command::Params => {
            for path in client.params()?.params {
                writeln!(out, "{path}")?;
            }
        }
        Command::Set { path, value } => {
            let set = client.set(&path, value).context("set was refused")?;
            writeln!(out, "{} = {}", set.path, set.value)?;
        }
        Command::Clear => {
            let cleared = client.clear()?;
            writeln!(
                out,
                "live values cleared (generation {})",
                cleared.generation
            )?;
        }
    }
    Ok(())
}

/// A level in dB full scale, one decimal; `-inf` for silence.
fn db(level: f32) -> String {
    if level <= 0.0 {
        "-inf".to_string()
    } else {
        format!("{:.1}", 20.0 * level.log10())
    }
}

fn db_list(levels: &[f32]) -> String {
    let items: Vec<String> = levels.iter().map(|&l| db(l)).collect();
    format!("{} dB", items.join(" "))
}

fn render_status(status: &StatusResult) -> String {
    let mut text = String::new();
    for endpoint in &status.endpoints {
        render_endpoint(&mut text, endpoint);
    }
    text
}

fn render_endpoint(text: &mut String, endpoint: &EndpointStatus) {
    let id = &endpoint.id;
    let state = match endpoint.engine {
        EngineState::NotRunning => {
            let _ = writeln!(text, "{id}: not running");
            return;
        }
        EngineState::Stopped => {
            let _ = writeln!(text, "{id}: stopped");
            return;
        }
        EngineState::Active => "active",
        EngineState::Bypass => "bypass",
        EngineState::Faulted => "faulted",
    };
    let _ = writeln!(
        text,
        "{id}: {state}, {} Hz, {} ch",
        endpoint.sample_rate, endpoint.channels
    );
    let _ = writeln!(
        text,
        "  heartbeat {}, blocks {}, swaps {}, live values seen {}",
        endpoint.heartbeat, endpoint.blocks, endpoint.swaps, endpoint.live_seen
    );
    if let Some(meters) = &endpoint.meters {
        let _ = writeln!(
            text,
            "  in  peak {}   rms {}",
            db_list(&meters.in_peak),
            db_list(&meters.in_rms)
        );
        let _ = writeln!(
            text,
            "  out peak {}   rms {}",
            db_list(&meters.out_peak),
            db_list(&meters.out_rms)
        );
    }
    for (index, value) in endpoint.live.iter().enumerate() {
        let name = value
            .path
            .clone()
            .unwrap_or_else(|| format!("{:#010x}", value.key));
        let label = if index == 0 { "  live:" } else { "      " };
        let _ = writeln!(text, "{label} {name} = {}", value.value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_ipc::protocol::{EndpointStatus, EngineState, LiveValue, Meters, StatusResult};

    fn running() -> EndpointStatus {
        EndpointStatus {
            id: "default".into(),
            engine: EngineState::Active,
            sample_rate: 48_000,
            channels: 2,
            heartbeat: 10,
            blocks: 1234,
            swaps: 1,
            live_seen: 2,
            meters: Some(Meters {
                in_peak: vec![0.5, 0.0],
                in_rms: vec![0.25, 0.0],
                out_peak: vec![1.0, 0.1],
                out_rms: vec![0.5, 0.05],
            }),
            live: vec![
                LiveValue {
                    key: 7,
                    path: Some("pre.gain_db".into()),
                    value: -6.0,
                },
                LiveValue {
                    key: 0xdead,
                    path: None,
                    value: 1.5,
                },
            ],
        }
    }

    #[test]
    fn levels_are_shown_in_decibels_full_scale() {
        assert_eq!(db(1.0), "0.0");
        assert_eq!(db(0.5), "-6.0");
        assert_eq!(db(0.0), "-inf");
    }

    #[test]
    fn a_running_engine_shows_its_stream_levels_and_live_values() {
        let text = render_status(&StatusResult {
            endpoints: vec![running()],
        });
        assert!(text.contains("default: active, 48000 Hz, 2 ch"), "{text}");
        assert!(text.contains("in  peak -6.0 -inf dB"), "{text}");
        assert!(text.contains("out peak 0.0 -20.0 dB"), "{text}");
        assert!(text.contains("pre.gain_db = -6"), "{text}");
        assert!(text.contains("0x0000dead = 1.5"), "{text}");
    }

    #[test]
    fn an_engine_that_is_not_running_is_one_short_line() {
        let text = render_status(&StatusResult {
            endpoints: vec![EndpointStatus::not_running("default")],
        });
        assert_eq!(text.trim(), "default: not running");
    }

    #[test]
    fn set_takes_a_negative_value() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["sfx-ctl", "set", "pre.gain_db", "-12"]).unwrap();
        assert!(
            matches!(cli.command, Command::Set { ref path, value } if path == "pre.gain_db" && value == -12.0)
        );
    }
}
