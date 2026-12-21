//! `sfx-ctl`: talks to the tray over the pipe.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fmt::Write as _;
use std::io::Write;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sfx_ipc::client::PipeClient;
use sfx_ipc::paths::PIPE_NAME;
use sfx_ipc::protocol::{
    DevicesResult, EndpointStatus, EngineState, PresetsResult, SaveTarget, StatusResult,
};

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
    /// The endpoint a command is for: its GUID from `device list`. Without it the Windows
    /// default playback device is used if it is managed, else the only managed one.
    #[arg(long, global = true)]
    pub device: Option<String>,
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
    /// Presets: files in `%ProgramData%\system-audio-fx\presets`.
    #[command(subcommand)]
    Preset(PresetCommand),
    /// The endpoints the tray manages (the ones that have our APO registered).
    #[command(subcommand)]
    Device(DeviceCommand),
    /// The chain the engine plays, as the interface reads and writes it (D-75).
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Lists the effect types the engine can build, with their parameters and ranges.
    EffectTypes {
        /// Prints the tray's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Saves the sound as it is now. Without a name: into the config file (the live values
    /// become part of it). With a name: as a new preset, leaving the config and the live
    /// values as they are.
    Save {
        name: Option<String>,
        /// Replaces a preset of that name.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PresetCommand {
    /// Lists the presets: `*` is the current one, `!` a file that is not usable.
    List,
    /// Writes a preset into the config file and forgets the live values.
    Apply { name: String },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Prints the revision, then the config with the live values laid over it.
    Get,
    /// Replaces the whole config with the JSON in a file, if the file is still at `--revision`
    /// (from `config get`; `none` when the endpoint has no config).
    Set {
        file: std::path::PathBuf,
        #[arg(long)]
        revision: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeviceCommand {
    /// Lists the endpoints: `*` is the Windows default, then each one's config and preset.
    List,
    /// Removes the endpoint's own config file, so it follows `config.json` again.
    Reset,
}

pub fn run(cli: Cli, out: &mut impl Write) -> Result<()> {
    let mut client = PipeClient::connect(&cli.pipe)?.with_endpoint(cli.device.as_deref());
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
        Command::Preset(PresetCommand::List) => {
            write!(out, "{}", render_presets(&client.presets()?))?;
        }
        Command::Preset(PresetCommand::Apply { name }) => {
            let applied = client.preset_apply(&name).context("apply was refused")?;
            writeln!(out, "preset {} applied", applied.name)?;
        }
        Command::Config(ConfigCommand::Get) => {
            let got = client.config_get()?;
            writeln!(out, "revision {}", got.revision)?;
            writeln!(
                out,
                "{}",
                if got.own_config {
                    "own config file"
                } else {
                    "follows config.json"
                }
            )?;
            writeln!(out, "{} live values laid over the file", got.live_values)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&got.config)?)?;
        }
        Command::Config(ConfigCommand::Set { file, revision }) => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let config: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("{} is not JSON", file.display()))?;
            let done = client
                .config_set(&revision, &config)
                .context("config set was refused")?;
            writeln!(out, "config written, revision {}", done.revision)?;
            for warning in done.warnings {
                writeln!(out, "warning: {warning}")?;
            }
        }
        Command::EffectTypes { json } => {
            let types = client.effect_types()?.effect_types;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&types)?)?;
            } else {
                let types: Vec<sfx_engine::EffectType> = serde_json::from_value(types)
                    .context("the tray's answer is not a list of effect types")?;
                write!(out, "{}", render_effect_types(&types))?;
            }
        }
        Command::Device(DeviceCommand::List) => {
            write!(out, "{}", render_devices(&client.devices()?))?;
        }
        Command::Device(DeviceCommand::Reset) => {
            let reset = client.device_reset().context("reset was refused")?;
            if reset.replaced {
                writeln!(out, "{} got a fresh copy of config.json", reset.id)?;
            } else {
                writeln!(out, "{} had no config file of its own; made one", reset.id)?;
            }
        }
        Command::Save { name, force } => {
            let saved = client
                .save(name.as_deref(), force)
                .context("save was refused")?;
            match (saved.target, saved.name) {
                (SaveTarget::Preset, Some(name)) => {
                    writeln!(out, "preset {name} saved ({} live values)", saved.values)?;
                }
                _ => writeln!(
                    out,
                    "config saved ({} live values), live values cleared",
                    saved.values
                )?,
            }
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

fn render_effect_types(types: &[sfx_engine::EffectType]) -> String {
    let spec = |p: &sfx_engine::ParamSpec| {
        format!(
            "{} {}..{} {} (default {})",
            p.key, p.min, p.max, p.unit, p.default
        )
    };
    let mut text = String::new();
    for effect in types {
        let _ = writeln!(text, "{}  ({})", effect.kind, effect.name);
        for param in &effect.params {
            let _ = writeln!(text, "    {}", spec(param));
        }
        for band in &effect.band_types {
            let _ = writeln!(text, "    band {}  ({})", band.kind, band.name);
            for param in &band.params {
                let _ = writeln!(text, "        {}", spec(param));
            }
        }
    }
    text
}

fn render_presets(list: &PresetsResult) -> String {
    if list.presets.is_empty() {
        return "no presets\n".to_string();
    }
    let mut text = String::new();
    for preset in &list.presets {
        let line = match (&preset.error, preset.current) {
            (Some(why), _) => format!("! {} (not usable: {why})", preset.name),
            (None, true) => format!("* {}", preset.name),
            (None, false) => format!("  {}", preset.name),
        };
        let _ = writeln!(text, "{line}");
    }
    text
}

fn render_devices(list: &DevicesResult) -> String {
    if list.devices.is_empty() {
        return "no managed endpoints (is the APO registered?)\n".to_string();
    }
    let mut text = String::new();
    for device in &list.devices {
        let mark = if device.is_default { '*' } else { ' ' };
        let config = match (device.own_config, &device.rule, &device.preset) {
            (true, Some(rule), _) => format!("own config, rule: {rule}"),
            (true, None, Some(preset)) => format!("own config, preset {preset}"),
            (true, None, None) => "own config".to_string(),
            (false, ..) => "follows config.json".to_string(),
        };
        let _ = writeln!(text, "{mark} {}  {}  [{config}]", device.id, device.name);
    }
    text
}

fn render_status(status: &StatusResult) -> String {
    let mut text = String::new();
    for endpoint in &status.endpoints {
        render_endpoint(&mut text, endpoint);
    }
    text
}

fn render_endpoint(text: &mut String, endpoint: &EndpointStatus) {
    let id = &match &endpoint.name {
        Some(name) => format!("{} ({name})", endpoint.id),
        None => endpoint.id.clone(),
    };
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
            name: None,
            engine: EngineState::Active,
            sample_rate: 48_000,
            channels: 2,
            heartbeat: 10,
            blocks: 1234,
            swaps: 1,
            live_seen: 2,
            config_format: 2,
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
    fn presets_are_listed_with_a_mark_for_the_current_and_the_broken_ones() {
        use sfx_ipc::protocol::{PresetEntry, PresetsResult};
        let text = render_presets(&PresetsResult {
            presets: vec![
                PresetEntry {
                    name: "Broken".into(),
                    ok: false,
                    error: Some("not json".into()),
                    current: false,
                },
                PresetEntry {
                    name: "Flat".into(),
                    ok: true,
                    error: None,
                    current: false,
                },
                PresetEntry {
                    name: "Loud".into(),
                    ok: true,
                    error: None,
                    current: true,
                },
            ],
        });
        assert_eq!(text, "! Broken (not usable: not json)\n  Flat\n* Loud\n");
    }

    #[test]
    fn no_presets_say_so() {
        use sfx_ipc::protocol::PresetsResult;
        let text = render_presets(&PresetsResult { presets: vec![] });
        assert_eq!(text, "no presets\n");
    }

    #[test]
    fn save_takes_an_optional_name_and_force() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["sfx-ctl", "save"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Save {
                name: None,
                force: false
            }
        ));
        let cli = Cli::try_parse_from(["sfx-ctl", "save", "Mine", "--force"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Save { name: Some(ref n), force: true } if n == "Mine"
        ));
    }

    #[test]
    fn a_named_endpoint_shows_its_name_next_to_its_id() {
        let mut endpoint = running();
        endpoint.id = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into();
        endpoint.name = Some("HyperX Cloud 2".into());
        let text = render_status(&StatusResult {
            endpoints: vec![
                endpoint,
                EndpointStatus {
                    name: Some("VG248".into()),
                    ..EndpointStatus::not_running("35393ece-fd95-4e26-a094-a91b634e9e10")
                },
            ],
        });
        assert!(
            text.contains("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7 (HyperX Cloud 2): active"),
            "{text}"
        );
        assert!(
            text.contains("35393ece-fd95-4e26-a094-a91b634e9e10 (VG248): not running"),
            "{text}"
        );
    }

    #[test]
    fn devices_are_listed_with_the_default_marked_and_what_their_config_is() {
        use sfx_ipc::protocol::{DeviceEntry, DevicesResult};
        let text = render_devices(&DevicesResult {
            devices: vec![
                DeviceEntry {
                    id: "aaaa".into(),
                    name: "HyperX".into(),
                    is_default: true,
                    own_config: true,
                    preset: Some("Loud".into()),
                    rule: None,
                },
                DeviceEntry {
                    id: "bbbb".into(),
                    name: "VG248".into(),
                    is_default: false,
                    own_config: false,
                    preset: None,
                    rule: None,
                },
                DeviceEntry {
                    id: "cccc".into(),
                    name: "Speakers".into(),
                    is_default: false,
                    own_config: true,
                    preset: Some("Game".into()),
                    rule: Some("Game".into()),
                },
            ],
        });
        assert_eq!(
            text,
            "* aaaa  HyperX  [own config, preset Loud]\n  bbbb  VG248  [follows config.json]\n  cccc  Speakers  [own config, rule: Game]\n"
        );
        assert!(render_devices(&DevicesResult { devices: vec![] }).starts_with("no managed"));
    }

    #[test]
    fn the_device_option_comes_before_or_after_the_command() {
        use clap::Parser;
        let before = Cli::try_parse_from(["sfx-ctl", "--device", "abc", "status"]).unwrap();
        let after = Cli::try_parse_from(["sfx-ctl", "status", "--device", "abc"]).unwrap();
        assert_eq!(before.device.as_deref(), Some("abc"));
        assert_eq!(after.device.as_deref(), Some("abc"));
        let none = Cli::try_parse_from(["sfx-ctl", "status"]).unwrap();
        assert_eq!(none.device, None);
        let reset = Cli::try_parse_from(["sfx-ctl", "device", "reset", "--device", "abc"]).unwrap();
        assert!(matches!(
            reset.command,
            Command::Device(DeviceCommand::Reset)
        ));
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
