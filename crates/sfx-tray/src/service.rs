//! The commands the tray answers on the pipe, without any I/O of the pipe itself.
//!
//! Every command works on one endpoint, its **target** (D-60): the one the request names, else
//! the Windows default playback device if the tray manages it, else the only managed endpoint.
//! With no managed endpoint at all the target is `default`: the shared `config.json` and
//! `run\default.bin`, as before M4 step 4.
//!
//! `Service::handle` is blocking (it reads files and waits a few milliseconds to see whether an
//! engine's heartbeat moves), so the server runs it on a blocking-pool thread.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{AcqRel, Acquire};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use sfx_engine::{Config, StreamConfig, effect_types};
use sfx_ipc::layout::{
    COST_BLOCK_US_WORD, COST_LATENCY_WORD, COST_MAX_STAGES, COST_REQUEST_WORD, COST_SEQUENCE_WORD,
    COST_STAGE_COUNT_WORD, COST_STAGES_WORD, COST_TOTAL_PPM_WORD, COST_VERSION_WORD,
    COST_WORDS_PER_STAGE, COST_WORST_US_WORD, LiveCursor, METER_CHANNELS, MODE_ACTIVE, MODE_BYPASS,
    MODE_FAULTED, MODE_STOPPED, SPECTRUM_BANDS, SPECTRUM_INPUT_WORD, SPECTRUM_LOW_HZ,
    SPECTRUM_OUTPUT_WORD, SPECTRUM_PER_OCTAVE, SPECTRUM_REQUEST_WORD, SPECTRUM_SEQUENCE_WORD,
    SPECTRUM_VERSION_WORD, key_hash,
};
use sfx_ipc::own_config;
use sfx_ipc::paths::{self, DEFAULT_ENDPOINT, normalize_endpoint_id};
use sfx_ipc::protocol::{
    ClearResult, ConfigGetResult, ConfigSetParams, ConfigSetResult, CostResult, DeviceEntry,
    DeviceResetResult, DevicesResult, EffectTypesResult, EndpointStatus, EngineState, LiveValue,
    Meters, ParamsResult, PresetApplied, PresetEntry, PresetParams, PresetsResult, REVISION_NONE,
    Request, Response, SaveParams, SaveResult, SaveTarget, SetParams, SetResult, SpectrumResult,
    StageCostEntry, StatusResult, code, method,
};
use sfx_ipc::{IpcError, SharedFile};

use crate::devices::{Device, DeviceSource, NoDevices};
use crate::files::write_atomic;
use crate::presets::{PresetError, PresetStore};
use crate::state::{Hotkey, Rule, RuleBase, TrayState};

/// How long to watch a heartbeat before calling it frozen. The engine's control thread ticks
/// about every 15 ms, so this sees two or three beats from a live one.
const DEFAULT_PROBE: Duration = Duration::from_millis(40);

/// Where the tray's files are.
#[derive(Debug, Clone)]
pub struct Locations {
    /// `config`: `config.json` and one `<endpoint-id>.json` per endpoint that has its own.
    pub config_dir: PathBuf,
    /// `config.json`, the default of every endpoint without a file of its own.
    pub config: PathBuf,
    pub run_dir: PathBuf,
    pub presets_dir: PathBuf,
    /// `tray.json`.
    pub tray: PathBuf,
    /// `state\install-status.json`, written by the install service (D-69).
    pub install_status: PathBuf,
}

impl Locations {
    /// The real folders under `%ProgramData%\system-audio-fx`.
    pub fn system() -> Self {
        Self {
            config_dir: paths::config_dir(),
            config: paths::config_path(),
            run_dir: paths::run_dir(),
            presets_dir: paths::presets_dir(),
            tray: paths::tray_path(),
            install_status: paths::install_status_path(),
        }
    }

    /// The same layout under another root, for tests.
    pub fn under(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            config: root.join("config").join("config.json"),
            run_dir: root.join("run"),
            presets_dir: root.join("presets"),
            tray: root.join("tray.json"),
            install_status: root.join("state").join("install-status.json"),
        }
    }

    /// The config file that belongs to an endpoint alone; `default` is `config.json` itself.
    pub fn config_of(&self, endpoint: &str) -> PathBuf {
        if endpoint == DEFAULT_ENDPOINT {
            self.config.clone()
        } else {
            self.config_dir.join(format!("{endpoint}.json"))
        }
    }

    /// The shared memory file of an endpoint's engine.
    pub fn live_of(&self, endpoint: &str) -> PathBuf {
        self.run_dir.join(format!("{endpoint}.bin"))
    }
}

/// The endpoint a command works on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    id: String,
    name: Option<String>,
}

impl Target {
    fn shared() -> Self {
        Self {
            id: DEFAULT_ENDPOINT.to_string(),
            name: None,
        }
    }
}

impl From<Device> for Target {
    fn from(device: Device) -> Self {
        Self {
            id: device.id,
            name: Some(device.name),
        }
    }
}

#[derive(Debug)]
pub struct Service {
    locations: Locations,
    presets: PresetStore,
    probe: Duration,
    devices: Arc<dyn DeviceSource>,
    /// Held while `config_set` compares the revision and writes, so two of them cannot both pass.
    config_writes: Mutex<()>,
}

/// An error that goes back to the client as `{code, message}`.
type Failure = (&'static str, String);

impl Service {
    /// A service that knows no devices: every command works on the shared default files. The
    /// real tray adds `SystemDevices` with `with_devices`.
    pub fn new(locations: Locations) -> Self {
        Self {
            presets: PresetStore::new(locations.presets_dir.clone()),
            locations,
            probe: DEFAULT_PROBE,
            devices: Arc::new(NoDevices),
            config_writes: Mutex::new(()),
        }
    }

    #[must_use]
    pub fn with_probe(mut self, probe: Duration) -> Self {
        self.probe = probe;
        self
    }

    #[must_use]
    pub fn with_devices(mut self, devices: Arc<dyn DeviceSource>) -> Self {
        self.devices = devices;
        self
    }

    pub fn handle(&self, request: &Request) -> Response {
        let id = request.id;
        let endpoint = request.endpoint.as_deref();
        let params = &request.params;
        let outcome = match request.method.as_str() {
            method::STATUS => self.status(endpoint).map(|r| Response::success(id, &r)),
            method::SPECTRUM => self
                .target(endpoint)
                .and_then(|t| self.spectrum(&t))
                .map(|r| Response::success(id, &r)),
            method::COST => self
                .target(endpoint)
                .and_then(|t| self.cost(&t))
                .map(|r| Response::success(id, &r)),
            method::DEVICES => self.devices().map(|r| Response::success(id, &r)),
            method::PARAMS => self
                .target(endpoint)
                .and_then(|t| self.params(&t))
                .map(|r| Response::success(id, &r)),
            method::SET => self
                .target(endpoint)
                .and_then(|t| self.set(&t, params))
                .map(|r| Response::success(id, &r)),
            method::CLEAR => self
                .target(endpoint)
                .and_then(|t| self.clear(&t))
                .map(|r| Response::success(id, &r)),
            method::PRESETS => self
                .target(endpoint)
                .and_then(|t| self.presets(&t))
                .map(|r| Response::success(id, &r)),
            method::PRESET_APPLY => self
                .target(endpoint)
                .and_then(|t| self.preset_apply(&t, params))
                .map(|r| Response::success(id, &r)),
            method::SAVE => self
                .target(endpoint)
                .and_then(|t| self.save(&t, params))
                .map(|r| Response::success(id, &r)),
            method::EFFECT_TYPES => Ok(Response::success(id, &Self::effect_types())),
            method::CONFIG_GET => self
                .target(endpoint)
                .and_then(|t| self.config_get(&t))
                .map(|r| Response::success(id, &r)),
            method::CONFIG_SET => self
                .target(endpoint)
                .and_then(|t| self.config_set(&t, params))
                .map(|r| Response::success(id, &r)),
            method::DEVICE_RESET => self
                .target(endpoint)
                .and_then(|t| self.device_reset(&t))
                .map(|r| Response::success(id, &r)),
            other => Err((code::UNKNOWN_METHOD, format!("no method named {other:?}"))),
        };
        outcome.unwrap_or_else(|(code, message)| Response::failure(Some(id), code, &message))
    }

    /// The install service followed a device to a new endpoint: moves what `tray.json` holds for
    /// the old GUID to the new one (D-71). Safe to repeat.
    pub fn endpoint_moved(&self, from: &str, to: &str) {
        let mut state = TrayState::load(&self.locations.tray);
        if state.move_endpoint(from, to) {
            let _ = state.save(&self.locations.tray);
        }
    }

    /// Applies the rules of `tray.json` that can be applied now: the endpoint is managed (our
    /// APO is on it and it is plugged in), it has no config file of its own yet, and the preset
    /// is good. A rule is a starting point, not a law (D-60). One line per rule, for the log.
    pub fn apply_rules(&self) -> Vec<String> {
        let state = TrayState::load(&self.locations.tray);
        let managed = self.devices.managed();
        state
            .rules
            .iter()
            .filter(|rule| rule.app.is_none())
            .map(|rule| {
                let Some(device) = rule.device.as_deref() else {
                    return format!(
                        "rule {:?}: names neither a device nor an app; ignored",
                        rule.preset
                    );
                };
                let Some(id) = normalize_endpoint_id(device) else {
                    return format!("rule for {device:?}: not an endpoint GUID");
                };
                let Some(device) = managed.iter().find(|device| device.id == id) else {
                    return format!("rule for {id}: not managed here or not plugged in; skipped");
                };
                let label = format!("{} ({id})", device.name);
                if self.locations.config_of(&id).is_file() {
                    return format!(
                        "rule for {label}: it has a config file of its own; left alone"
                    );
                }
                match self.apply_preset_to(&Target::from(device.clone()), &rule.preset) {
                    Ok(()) => format!("rule: preset {:?} applied to {label}", rule.preset),
                    Err((code, message)) => format!(
                        "rule for {label}: preset {:?} not applied: {code}: {message}",
                        rule.preset
                    ),
                }
            })
            .collect()
    }

    /// The rules that name an application (D-61), as `tray.json` has them now.
    pub fn app_rules(&self) -> Vec<Rule> {
        let mut rules = TrayState::load(&self.locations.tray).rules;
        rules.retain(|rule| rule.app.is_some());
        rules
    }

    /// The shortcuts of `tray.json` (D-62), as they are now.
    pub fn hotkeys(&self) -> Vec<Hotkey> {
        TrayState::load(&self.locations.tray).hotkeys
    }

    /// The managed endpoints that are plugged in, by ID.
    pub fn managed_ids(&self) -> Vec<String> {
        self.devices.managed().into_iter().map(|d| d.id).collect()
    }

    /// The endpoints an application rule is in force on, with the rule's preset: what a tray
    /// that was restarted in the middle of a game finds in `tray.json`.
    pub fn resumable(&self) -> Vec<(String, String)> {
        TrayState::load(&self.locations.tray)
            .devices
            .into_iter()
            .filter_map(|(id, device)| Some((id, device.rule_base?.preset)))
            .collect()
    }

    fn label(&self, endpoint: &str) -> String {
        match self
            .devices
            .managed()
            .into_iter()
            .find(|d| d.id == endpoint)
        {
            Some(device) => format!("{} ({endpoint})", device.name),
            None => endpoint.to_string(),
        }
    }

    /// An application rule begins (or another one takes over) on the endpoint: writes the preset
    /// into its own config file. What was there before is saved in `tray.json` first, and kept
    /// as it is when a rule was already in force. One line for the log.
    pub fn begin_rule(&self, endpoint: &str, preset: &str) -> String {
        let label = self.label(endpoint);
        let (text, _) = match self.presets.read(preset) {
            Ok(read) => read,
            Err(error) => {
                let (code, message) = preset_failure(error);
                return format!(
                    "rule for {label}: preset {preset:?} not applied: {code}: {message}"
                );
            }
        };
        let path = self.locations.config_of(endpoint);
        let mut state = TrayState::load(&self.locations.tray);
        let device = state.devices.entry(endpoint.to_string()).or_default();
        let base = match device.rule_base.take() {
            Some(old) => RuleBase {
                written: text.clone(),
                preset: preset.to_string(),
                ..old
            },
            None => RuleBase {
                before: fs::read_to_string(&path).ok(),
                before_preset: device.current_preset.clone(),
                written: text.clone(),
                preset: preset.to_string(),
            },
        };
        device.rule_base = Some(base);
        device.current_preset = Some(preset.to_string());
        if let Err(error) = state.save(&self.locations.tray) {
            return format!("rule for {label}: cannot save tray.json, not applied: {error}");
        }
        if let Err(error) = write_atomic(&path, &text) {
            return format!("rule for {label}: cannot write the config: {error}");
        }
        self.clear_file(endpoint);
        format!("rule: preset {preset:?} applied to {label} while its application plays")
    }

    /// The application has been gone long enough: puts back what the endpoint had before the
    /// rule, unless its file was changed meanwhile (that choice stays). One line for the log.
    pub fn end_rule(&self, endpoint: &str) -> String {
        let label = self.label(endpoint);
        let mut state = TrayState::load(&self.locations.tray);
        let Some(device) = state.devices.get_mut(endpoint) else {
            return format!("rule for {label}: ended, nothing to put back");
        };
        let Some(base) = device.rule_base.take() else {
            return format!("rule for {label}: ended, nothing to put back");
        };
        let path = self.locations.config_of(endpoint);
        let untouched = fs::read_to_string(&path).is_ok_and(|now| now == base.written);
        let outcome = if !untouched {
            format!("rule for {label}: ended; its config was changed meanwhile, left as it is")
        } else {
            let put_back = match &base.before {
                Some(text) => write_atomic(&path, text),
                None => match fs::remove_file(&path) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                    _ => Ok(()),
                },
            };
            match put_back {
                Ok(()) => {
                    match &base.before_preset {
                        Some(name) => device.current_preset = Some(name.clone()),
                        None => device.current_preset = None,
                    }
                    format!("rule for {label}: ended; the config from before is back")
                }
                Err(error) => {
                    format!("rule for {label}: ended; cannot put the config back: {error}")
                }
            }
        };
        let _ = state.save(&self.locations.tray);
        self.clear_file(endpoint);
        outcome
    }

    /// The endpoint a request is about (see the module comment).
    fn target(&self, requested: Option<&str>) -> Result<Target, Failure> {
        let managed = self.devices.managed();
        if let Some(raw) = requested {
            if raw == DEFAULT_ENDPOINT {
                return Ok(Target::shared());
            }
            let id = normalize_endpoint_id(raw).ok_or_else(|| {
                (
                    code::UNKNOWN_ENDPOINT,
                    format!("{raw:?} is not an endpoint GUID (see `devices`)"),
                )
            })?;
            return managed
                .into_iter()
                .find(|device| device.id == id)
                .map(Target::from)
                .ok_or_else(|| {
                    (
                        code::UNKNOWN_ENDPOINT,
                        format!("endpoint {id} is not managed here (see `devices`)"),
                    )
                });
        }
        if managed.is_empty() {
            return Ok(Target::shared());
        }
        if let Some(default) = self.devices.default_id()
            && let Some(device) = managed.iter().find(|device| device.id == default)
        {
            return Ok(device.clone().into());
        }
        let mut managed = managed.into_iter();
        match (managed.next(), managed.next()) {
            (Some(only), None) => Ok(only.into()),
            _ => Err((
                code::NO_ENDPOINT,
                "several endpoints are managed and none is the Windows default; \
                 name one with --device (see `devices`)"
                    .into(),
            )),
        }
    }

    fn status(&self, requested: Option<&str>) -> Result<StatusResult, Failure> {
        let targets: Vec<Target> = if requested.is_some() {
            vec![self.target(requested)?]
        } else {
            let managed = self.devices.managed();
            if managed.is_empty() {
                vec![Target::shared()]
            } else {
                managed.into_iter().map(Target::from).collect()
            }
        };
        let opened: Vec<(Target, Option<SharedFile>)> = targets
            .into_iter()
            .map(|target| {
                let file = self.open(&target.id).ok();
                (target, file)
            })
            .collect();
        let beats = self.beats(opened.iter().filter_map(|(_, file)| file.as_ref()));
        let mut beats = beats.into_iter();
        let endpoints = opened
            .iter()
            .map(|(target, file)| match file {
                Some(file) => {
                    let names = self.live_names(target);
                    describe(target, file, beats.next().unwrap_or(false), &names)
                }
                None => EndpointStatus {
                    name: target.name.clone(),
                    ..EndpointStatus::not_running(&target.id)
                },
            })
            .collect();
        Ok(StatusResult { endpoints })
    }

    /// Asks the engine for the spectrum (bumping the request counter it watches) and returns
    /// what it wrote last. The first answers after a long pause are the old picture; the
    /// sequence number tells a client when the new one arrives.
    fn spectrum(&self, target: &Target) -> Result<SpectrumResult, Failure> {
        let file = self.open(&target.id).map_err(|_| {
            (
                code::ENGINE_NOT_RUNNING,
                "the audio engine has not started yet".to_string(),
            )
        })?;
        let words = &file.block().spectrum;
        words[SPECTRUM_REQUEST_WORD].fetch_add(1, AcqRel);
        let version = words[SPECTRUM_VERSION_WORD].load(Acquire);
        if version == 0 {
            return Ok(SpectrumResult {
                version: 0,
                sequence: 0,
                low_hz: SPECTRUM_LOW_HZ,
                bands_per_octave: SPECTRUM_PER_OCTAVE as u32,
                input_db: Vec::new(),
                output_db: Vec::new(),
            });
        }
        let bands = |first: usize| -> Vec<f32> {
            words[first..first + SPECTRUM_BANDS]
                .iter()
                .map(|word| f32::from_bits(word.load(Acquire)))
                .collect()
        };
        Ok(SpectrumResult {
            version,
            sequence: words[SPECTRUM_SEQUENCE_WORD].load(Acquire),
            low_hz: SPECTRUM_LOW_HZ,
            bands_per_octave: SPECTRUM_PER_OCTAVE as u32,
            input_db: bands(SPECTRUM_INPUT_WORD),
            output_db: bands(SPECTRUM_OUTPUT_WORD),
        })
    }

    /// Asks the engine to measure what the chain costs (bumping the request counter it watches)
    /// and returns the figures it wrote last, like `spectrum`.
    fn cost(&self, target: &Target) -> Result<CostResult, Failure> {
        let file = self.open(&target.id).map_err(|_| {
            (
                code::ENGINE_NOT_RUNNING,
                "the audio engine has not started yet".to_string(),
            )
        })?;
        let words = &file.block().spectrum;
        words[COST_REQUEST_WORD].fetch_add(1, AcqRel);
        let version = words[COST_VERSION_WORD].load(Acquire);
        let word = |index: usize| words[index].load(Acquire);
        if version == 0 {
            return Ok(CostResult {
                version: 0,
                sequence: 0,
                total_ppm: 0,
                worst_us: 0,
                block_us: 0,
                latency_frames: 0,
                stages: Vec::new(),
            });
        }
        let count = (word(COST_STAGE_COUNT_WORD) as usize).min(COST_MAX_STAGES);
        let stages = (0..count)
            .map(|index| {
                let first = COST_STAGES_WORD + index * COST_WORDS_PER_STAGE;
                StageCostEntry {
                    node: word(first).checked_sub(1),
                    ppm: word(first + 1),
                    latency_frames: word(first + 2),
                }
            })
            .collect();
        Ok(CostResult {
            version,
            sequence: word(COST_SEQUENCE_WORD),
            total_ppm: word(COST_TOTAL_PPM_WORD),
            worst_us: word(COST_WORST_US_WORD),
            block_us: word(COST_BLOCK_US_WORD),
            latency_frames: word(COST_LATENCY_WORD),
            stages,
        })
    }

    fn devices(&self) -> Result<DevicesResult, Failure> {
        let default = self.devices.default_id();
        let state = TrayState::load(&self.locations.tray);
        let devices = self
            .devices
            .managed()
            .into_iter()
            .map(|device| {
                let own_config = self.locations.config_of(&device.id).is_file();
                // Under a rule only while the file still holds what the rule wrote: a preset
                // chosen by hand since then is the owner's.
                let rule = state
                    .rule_base(&device.id)
                    .filter(|base| {
                        fs::read_to_string(self.locations.config_of(&device.id))
                            .is_ok_and(|text| text == base.written)
                    })
                    .map(|base| base.preset.clone());
                let preset = own_config
                    .then(|| self.current_preset(&Target::from(device.clone()), &state))
                    .flatten();
                DeviceEntry {
                    is_default: default.as_deref() == Some(device.id.as_str()),
                    id: device.id,
                    name: device.name,
                    own_config,
                    preset,
                    rule,
                }
            })
            .collect();
        Ok(DevicesResult { devices })
    }

    /// Gives the endpoint's own config file the starting text again (a copy of `config.json`, D-87),
    /// so the device keeps a file of its own and starts over.
    fn device_reset(&self, target: &Target) -> Result<DeviceResetResult, Failure> {
        if target.id == DEFAULT_ENDPOINT {
            return Err((
                code::BAD_PARAMS,
                "the shared default is config.json itself; there is no endpoint file to reset \
                 (name an endpoint with --device)"
                    .into(),
            ));
        }
        let replaced = own_config::reset(&self.locations.config_dir, &target.id).map_err(|e| {
            (
                code::INTERNAL,
                format!("cannot reset the endpoint's config: {e}"),
            )
        })?;
        let mut state = TrayState::load(&self.locations.tray);
        state.forget_preset(&target.id);
        state.forget_rule(&target.id);
        let _ = state.save(&self.locations.tray);
        self.clear_file(&target.id);
        Ok(DeviceResetResult {
            id: target.id.clone(),
            replaced,
        })
    }

    fn params(&self, target: &Target) -> Result<ParamsResult, Failure> {
        Ok(ParamsResult {
            params: self.read_config(target)?.live_paths(),
        })
    }

    fn set(&self, target: &Target, params: &serde_json::Value) -> Result<SetResult, Failure> {
        let SetParams { path, value } = parse_params(params)?;
        if !value.is_finite() {
            return Err((code::BAD_PARAMS, "the value must be a finite number".into()));
        }
        let paths = self.read_config(target)?.live_paths();
        if !paths.contains(&path) {
            return Err((
                code::UNKNOWN_PARAMETER,
                format!("the config has no live parameter {path:?} (see `params`)"),
            ));
        }
        let key = key_hash(&path);
        if let Some(other) = paths.iter().find(|p| **p != path && key_hash(p) == key) {
            return Err((
                code::KEY_COLLISION,
                format!("{path:?} and {other:?} share one key; rename a node id"),
            ));
        }

        let Some(file) = self.alive_file(target) else {
            return Err((
                code::ENGINE_NOT_RUNNING,
                "no engine is processing audio on this endpoint".into(),
            ));
        };
        file.block()
            .live
            .set(key, value)
            .map_err(|_| (code::TABLE_FULL, "the live table is full".to_string()))?;
        Ok(SetResult { path, value })
    }

    fn effect_types() -> EffectTypesResult {
        EffectTypesResult {
            effect_types: serde_json::to_value(effect_types()).unwrap_or_default(),
        }
    }

    /// The chain the engine plays: the endpoint's file with the live values laid over it, and the
    /// revision of the file for `config_set` to send back (D-75).
    fn config_get(&self, target: &Target) -> Result<ConfigGetResult, Failure> {
        let (text, config) = self.read_config_text(target)?;
        let (laid, values) = self.live_values(target, &config);
        let heard = config.with_values(&laid);
        Ok(ConfigGetResult {
            revision: revision_of(&text),
            own_config: target.id != DEFAULT_ENDPOINT
                && self.locations.config_of(&target.id).is_file(),
            config: serde_json::to_value(&heard)
                .map_err(|e| (code::INTERNAL, format!("cannot describe the config: {e}")))?,
            live_values: u32::try_from(values).unwrap_or(u32::MAX),
        })
    }

    /// Replaces the endpoint's config with a whole new one, if nothing else changed the file since
    /// the revision the client started from. The live values are dropped, as with a preset.
    fn config_set(
        &self,
        target: &Target,
        params: &serde_json::Value,
    ) -> Result<ConfigSetResult, Failure> {
        let ConfigSetParams { revision, config } = parse_params(params)?;
        let config =
            Config::parse(&config.to_string()).map_err(|e| (code::BAD_CONFIG, e.to_string()))?;
        let warnings = config.compile(StreamConfig::new(48_000, 2)).warnings;
        let text = config.to_json();
        if Config::parse(&text).is_err() {
            return Err((code::INTERNAL, "the config could not be written".into()));
        }

        let _writing = self
            .config_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = self.current_revision(target);
        if current != revision {
            return Err((
                code::CONFIG_CHANGED,
                format!("the config changed (it is now revision {current}); read it again"),
            ));
        }
        write_atomic(&self.locations.config_of(&target.id), &text)
            .map_err(|e| (code::INTERNAL, format!("cannot write the config: {e}")))?;
        self.clear_file(&target.id);
        Ok(ConfigSetResult {
            revision: revision_of(&text),
            warnings,
        })
    }

    /// The revision of the file the endpoint's engine reads, `none` when there is no such file.
    fn current_revision(&self, target: &Target) -> String {
        fs::read_to_string(self.config_file(target))
            .map(|text| revision_of(&text))
            .unwrap_or_else(|_| REVISION_NONE.to_string())
    }

    fn clear(&self, target: &Target) -> Result<ClearResult, Failure> {
        self.clear_file(&target.id)
            .map(|generation| ClearResult { generation })
            .ok_or((code::ENGINE_NOT_RUNNING, "no engine file exists".into()))
    }

    /// Empties the live table of the endpoint's file and raises its `generation`. Returns the
    /// new generation, or `None` when there is no file.
    fn clear_file(&self, endpoint: &str) -> Option<u32> {
        let file = self.open(endpoint).ok()?;
        // Empty the table first, then raise the generation: the engine drops the values it
        // holds when it sees the new generation (D-54).
        file.block().live.clear();
        Some(file.block().header.generation.fetch_add(1, AcqRel) + 1)
    }

    fn presets(&self, target: &Target) -> Result<PresetsResult, Failure> {
        let config = self.read_config(target).ok();
        let remembered = TrayState::load(&self.locations.tray)
            .current_preset(&target.id)
            .map(str::to_string);
        let presets = self
            .presets
            .list()
            .into_iter()
            .map(|listed| {
                let (ok, error) = match &listed.parsed {
                    Ok(_) => (true, None),
                    Err(why) => (false, Some(why.clone())),
                };
                // Current only while the config still means what the preset means.
                let current = remembered.as_deref() == Some(listed.name.as_str())
                    && matches!((&listed.parsed, &config), (Ok(preset), Some(config)) if preset == config);
                PresetEntry {
                    name: listed.name,
                    ok,
                    error,
                    current,
                }
            })
            .collect();
        Ok(PresetsResult { presets })
    }

    /// The preset last applied to the endpoint, while its own config still means it.
    fn current_preset(&self, target: &Target, state: &TrayState) -> Option<String> {
        let name = state.current_preset(&target.id)?;
        let config = self.read_config(target).ok()?;
        let (_, preset) = self.presets.read(name).ok()?;
        (preset == config).then(|| name.to_string())
    }

    fn preset_apply(
        &self,
        target: &Target,
        params: &serde_json::Value,
    ) -> Result<PresetApplied, Failure> {
        let PresetParams { name } = parse_params(params)?;
        self.apply_preset_to(target, &name)?;
        Ok(PresetApplied { name })
    }

    /// Writes the preset into the endpoint's own config file (making it if need be), remembers
    /// the name and drops the live values.
    fn apply_preset_to(&self, target: &Target, name: &str) -> Result<(), Failure> {
        let (text, _) = self.presets.read(name).map_err(preset_failure)?;
        write_atomic(&self.locations.config_of(&target.id), &text)
            .map_err(|e| (code::INTERNAL, format!("cannot write the config: {e}")))?;
        // Remembering the name is a convenience: losing it must not fail the apply.
        let mut state = TrayState::load(&self.locations.tray);
        state.set_current_preset(&target.id, name);
        let _ = state.save(&self.locations.tray);
        self.clear_file(&target.id);
        Ok(())
    }

    fn save(&self, target: &Target, params: &serde_json::Value) -> Result<SaveResult, Failure> {
        let SaveParams { name, force } = if params.is_null() {
            SaveParams {
                name: None,
                force: false,
            }
        } else {
            parse_params(params)?
        };
        if let Some(name) = &name {
            crate::presets::check_name(name).map_err(|m| (code::BAD_NAME, m))?;
        }
        let base = self.read_config(target)?;
        let (laid, values) = self.live_values(target, &base);
        let config = base.with_values(&laid);
        let text = config.to_json();
        if Config::parse(&text).is_err() {
            return Err((code::INTERNAL, "the config could not be written".into()));
        }
        let values = u32::try_from(values).unwrap_or(u32::MAX);
        match name {
            None => {
                write_atomic(&self.locations.config_of(&target.id), &text)
                    .map_err(|e| (code::INTERNAL, format!("cannot write the config: {e}")))?;
                self.clear_file(&target.id);
                Ok(SaveResult {
                    target: SaveTarget::Config,
                    name: None,
                    values,
                })
            }
            Some(name) => {
                self.presets
                    .write(&name, &text, force)
                    .map_err(preset_failure)?;
                Ok(SaveResult {
                    target: SaveTarget::Preset,
                    name: Some(name),
                    values,
                })
            }
        }
    }

    /// The live values of the endpoint's engine, by path, for the paths `config` has; and how
    /// many there are. None when the engine is not running.
    fn live_values(&self, target: &Target, config: &Config) -> (Vec<(String, f32)>, usize) {
        let Some(file) = self.alive_file(target) else {
            return (Vec::new(), 0);
        };
        let names = config.live_paths();
        let mut values = Vec::new();
        file.block()
            .live
            .changes(&mut LiveCursor::new(), |key, value| {
                if let Some(path) = names.iter().find(|name| key_hash(name) == key) {
                    values.push((path.clone(), value));
                }
            });
        let count = values.len();
        (values, count)
    }

    /// The endpoint's shared file when its engine is processing audio right now.
    fn alive_file(&self, target: &Target) -> Option<SharedFile> {
        let file = self.open(&target.id).ok()?;
        let moving = self.beats(std::iter::once(&file));
        moving[0].then_some(file)
    }

    /// The config the endpoint's engine reads: its own file if it has one, else `config.json`.
    fn config_file(&self, target: &Target) -> PathBuf {
        let own = self.locations.config_of(&target.id);
        if own.is_file() {
            own
        } else {
            self.locations.config.clone()
        }
    }

    fn read_config(&self, target: &Target) -> Result<Config, Failure> {
        self.read_config_text(target).map(|(_, config)| config)
    }

    /// The text of the endpoint's config file and what it parses to.
    fn read_config_text(&self, target: &Target) -> Result<(String, Config), Failure> {
        let path = self.config_file(target);
        let no_config = |why: String| (code::NO_CONFIG, why);
        let text = fs::read_to_string(&path)
            .map_err(|e| no_config(format!("cannot read {}: {e}", path.display())))?;
        let config =
            Config::parse(&text).map_err(|e| no_config(format!("the config is not valid: {e}")))?;
        Ok((text, config))
    }

    /// Paths of the endpoint's config, for naming keys; empty when there is no usable config.
    fn live_names(&self, target: &Target) -> Vec<String> {
        self.read_config(target)
            .map(|config| config.live_paths())
            .unwrap_or_default()
    }

    fn open(&self, endpoint: &str) -> Result<SharedFile, IpcError> {
        SharedFile::open_existing(&self.locations.live_of(endpoint))
    }

    /// For each file: did its heartbeat move while we looked (and is the engine not stopped)?
    /// One wait covers all files.
    fn beats<'a>(&self, files: impl Iterator<Item = &'a SharedFile> + Clone) -> Vec<bool> {
        let beat = |file: &SharedFile| file.block().status.heartbeat.load(Acquire);
        let before: Vec<u32> = files.clone().map(beat).collect();
        std::thread::sleep(self.probe);
        files
            .zip(before)
            .map(|(file, before)| {
                file.block().status.mode.load(Acquire) != MODE_STOPPED && beat(file) != before
            })
            .collect()
    }
}

/// A name for the text of a config file: FNV-1a over its bytes, in hex. It only has to tell one
/// text from another, so a hand edit of the file changes it as much as a write by the tray does.
fn revision_of(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

fn preset_failure(error: PresetError) -> Failure {
    match error {
        PresetError::BadName(message) => (code::BAD_NAME, message),
        PresetError::NotFound => (code::PRESET_NOT_FOUND, error.to_string()),
        PresetError::Bad(message) => (code::BAD_PRESET, message),
        PresetError::Exists => (code::PRESET_EXISTS, error.to_string()),
        PresetError::Io(e) => (code::INTERNAL, e.to_string()),
    }
}

fn parse_params<T: DeserializeOwned>(params: &serde_json::Value) -> Result<T, Failure> {
    serde_json::from_value(params.clone()).map_err(|e| (code::BAD_PARAMS, e.to_string()))
}

fn describe(target: &Target, file: &SharedFile, moving: bool, names: &[String]) -> EndpointStatus {
    let block = file.block();
    let status = &block.status;
    let engine = match (status.mode.load(Acquire), moving) {
        (MODE_STOPPED, _) => EngineState::Stopped,
        (_, false) => EngineState::NotRunning,
        (MODE_ACTIVE, true) => EngineState::Active,
        (MODE_BYPASS, true) => EngineState::Bypass,
        (MODE_FAULTED, true) => EngineState::Faulted,
        (_, true) => EngineState::NotRunning,
    };
    let channels = status.channels.load(Acquire);
    let shown = (channels as usize).min(METER_CHANNELS);
    let levels = |values: &[std::sync::atomic::AtomicU32]| {
        values[..shown]
            .iter()
            .map(|v| f32::from_bits(v.load(Acquire)))
            .collect::<Vec<f32>>()
    };
    let meters =
        (engine != EngineState::NotRunning && engine != EngineState::Stopped).then(|| Meters {
            in_peak: levels(&block.meters.in_peak),
            in_rms: levels(&block.meters.in_rms),
            out_peak: levels(&block.meters.out_peak),
            out_rms: levels(&block.meters.out_rms),
        });
    let mut live = Vec::new();
    block.live.changes(&mut LiveCursor::new(), |key, value| {
        let path = names.iter().find(|name| key_hash(name) == key).cloned();
        live.push(LiveValue { key, path, value });
    });
    EndpointStatus {
        id: target.id.clone(),
        name: target.name.clone(),
        engine,
        sample_rate: status.sample_rate.load(Acquire),
        channels,
        heartbeat: status.heartbeat.load(Acquire),
        blocks: status.blocks.load(Acquire),
        swaps: status.swaps.load(Acquire),
        live_seen: status.live_seen.load(Acquire),
        config_format: status.config_format.load(Acquire),
        meters,
        live,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{Device, FixedDevices};
    use serde_json::{Value, json};
    use sfx_ipc::SharedFile;
    use sfx_ipc::layout::{LIVE_ENTRIES, MODE_ACTIVE, MODE_STOPPED, key_hash};
    use sfx_ipc::protocol::{
        ClearResult, ConfigGetResult, ConfigSetResult, DeviceEntry, DeviceResetResult,
        DevicesResult, EngineState, ParamsResult, PresetApplied, PresetsResult, SaveResult,
        SaveTarget, SetResult, StatusResult, code,
    };
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    use std::time::Duration;

    const CONFIG: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -3 },
        { "type": "balance", "id": "bal", "balance": 0.0 }
    ] }"#;

    struct Fixture {
        dir: PathBuf,
        locations: Locations,
        service: Service,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-tray-tests")
                .join(format!("{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("run")).unwrap();
            let locations = Locations::under(&dir);
            let service = Service::new(locations.clone()).with_probe(Duration::from_millis(15));
            Self {
                dir,
                locations,
                service,
            }
        }

        fn with_config(self, text: &str) -> Self {
            fs::create_dir_all(self.locations.config.parent().unwrap()).unwrap();
            fs::write(&self.locations.config, text).unwrap();
            self
        }

        fn with_preset(self, name: &str, text: &str) -> Self {
            fs::create_dir_all(&self.locations.presets_dir).unwrap();
            fs::write(
                self.locations.presets_dir.join(format!("{name}.json")),
                text,
            )
            .unwrap();
            self
        }

        fn config_text(&self) -> String {
            fs::read_to_string(&self.locations.config).unwrap()
        }

        fn engine_file(&self) -> PathBuf {
            self.dir.join("run").join("default.bin")
        }

        fn call(&self, method: &str, params: Value) -> Response {
            self.call_for(None, method, params)
        }

        fn call_for(&self, endpoint: Option<&str>, method: &str, params: Value) -> Response {
            self.service
                .handle(&Request::new(9, method, params).for_endpoint(endpoint))
        }

        /// Makes the service know these devices (and which one Windows plays on).
        fn with_devices(mut self, names: &[(&str, &str)], default: Option<&str>) -> Self {
            let devices = FixedDevices {
                devices: names
                    .iter()
                    .map(|(id, name)| Device {
                        id: (*id).into(),
                        name: (*name).into(),
                    })
                    .collect(),
                default: default.map(str::to_string),
            };
            self.service = Service::new(self.locations.clone())
                .with_probe(Duration::from_millis(15))
                .with_devices(Arc::new(devices));
            self
        }

        fn endpoint_file_of(&self, id: &str) -> PathBuf {
            self.locations.config_of(id)
        }

        fn live_file_of(&self, id: &str) -> PathBuf {
            self.locations.live_of(id)
        }

        fn result<T: serde::de::DeserializeOwned>(&self, method: &str, params: Value) -> T {
            let response = self.call(method, params);
            assert!(response.ok, "{response:?}");
            assert_eq!(response.id, Some(9));
            serde_json::from_value(response.result.unwrap()).unwrap()
        }

        fn error_code(&self, method: &str, params: Value) -> String {
            let response = self.call(method, params);
            assert!(!response.ok, "{response:?}");
            assert_eq!(response.id, Some(9));
            response.error.unwrap().code
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Stands in for the APO: prepares the file, says "active" and keeps the heartbeat moving.
    struct FakeEngine {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeEngine {
        fn start(path: &std::path::Path) -> Self {
            let shared = SharedFile::open_or_create(path).unwrap();
            let status = &shared.block().status;
            status.sample_rate.store(48_000, Release);
            status.channels.store(2, Release);
            status.mode.store(MODE_ACTIVE, Release);
            status.config_format.store(2, Release);
            shared.block().meters.out_peak[0].store(0.5_f32.to_bits(), Release);
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                while !flag.load(Relaxed) {
                    shared.block().status.heartbeat.fetch_add(1, Release);
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for FakeEngine {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn an_unknown_method_is_answered_with_its_id() {
        let fixture = Fixture::new("unknown-method");
        assert_eq!(
            fixture.error_code("dance", Value::Null),
            code::UNKNOWN_METHOD
        );
    }

    #[test]
    fn cost_without_an_engine_file_says_the_engine_is_not_running() {
        let fixture = Fixture::new("cost-none");
        assert_eq!(
            fixture.error_code("cost", Value::Null),
            code::ENGINE_NOT_RUNNING
        );
    }

    #[test]
    fn cost_of_an_engine_without_it_has_version_zero_and_still_counts_the_request() {
        let fixture = Fixture::new("cost-old").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let result: CostResult = fixture.result("cost", Value::Null);
        assert_eq!(result.version, 0);
        assert!(result.stages.is_empty());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        assert_eq!(shared.block().spectrum[COST_REQUEST_WORD].load(Acquire), 1);
    }

    #[test]
    fn cost_returns_the_figures_the_engine_wrote_stage_by_stage() {
        let fixture = Fixture::new("cost-live").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        let words = &shared.block().spectrum;
        words[COST_VERSION_WORD].store(1, Release);
        words[COST_SEQUENCE_WORD].store(4, Release);
        words[COST_STAGE_COUNT_WORD].store(2, Release);
        words[COST_TOTAL_PPM_WORD].store(6_000, Release);
        words[COST_WORST_US_WORD].store(60, Release);
        words[COST_BLOCK_US_WORD].store(10_000, Release);
        words[COST_LATENCY_WORD].store(0, Release);
        // The first stage is the headroom (no node), the second comes from node 2.
        words[COST_STAGES_WORD + 1].store(1_000, Release);
        words[COST_STAGES_WORD + COST_WORDS_PER_STAGE].store(3, Release);
        words[COST_STAGES_WORD + COST_WORDS_PER_STAGE + 1].store(4_000, Release);
        words[COST_STAGES_WORD + COST_WORDS_PER_STAGE + 2].store(32, Release);

        let result: CostResult = fixture.result("cost", Value::Null);
        assert_eq!((result.version, result.sequence), (1, 4));
        assert_eq!(
            (result.total_ppm, result.worst_us, result.block_us),
            (6_000, 60, 10_000)
        );
        assert_eq!(
            result.stages,
            [
                StageCostEntry {
                    node: None,
                    ppm: 1_000,
                    latency_frames: 0
                },
                StageCostEntry {
                    node: Some(2),
                    ppm: 4_000,
                    latency_frames: 32
                },
            ]
        );
    }

    #[test]
    fn spectrum_without_an_engine_file_says_the_engine_is_not_running() {
        let fixture = Fixture::new("spectrum-none");
        assert_eq!(
            fixture.error_code("spectrum", Value::Null),
            code::ENGINE_NOT_RUNNING
        );
    }

    #[test]
    fn spectrum_of_an_engine_without_one_has_version_zero_and_still_counts_the_request() {
        let fixture = Fixture::new("spectrum-old").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let result: SpectrumResult = fixture.result("spectrum", Value::Null);
        assert_eq!(result.version, 0);
        assert!(result.input_db.is_empty() && result.output_db.is_empty());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        assert_eq!(
            shared.block().spectrum[SPECTRUM_REQUEST_WORD].load(Acquire),
            1
        );
    }

    #[test]
    fn spectrum_returns_the_bands_the_engine_wrote_and_bumps_the_request_counter() {
        let fixture = Fixture::new("spectrum-live").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        let words = &shared.block().spectrum;
        words[SPECTRUM_VERSION_WORD].store(1, Release);
        words[SPECTRUM_SEQUENCE_WORD].store(7, Release);
        words[SPECTRUM_INPUT_WORD].store((-30.0_f32).to_bits(), Release);
        words[SPECTRUM_OUTPUT_WORD + SPECTRUM_BANDS - 1].store((-12.5_f32).to_bits(), Release);
        let result: SpectrumResult = fixture.result("spectrum", Value::Null);
        assert_eq!((result.version, result.sequence), (1, 7));
        assert_eq!(result.input_db.len(), SPECTRUM_BANDS);
        assert_eq!(result.output_db.len(), SPECTRUM_BANDS);
        assert_eq!(result.input_db[0], -30.0);
        assert_eq!(result.output_db[SPECTRUM_BANDS - 1], -12.5);
        let _: SpectrumResult = fixture.result("spectrum", Value::Null);
        assert_eq!(words[SPECTRUM_REQUEST_WORD].load(Acquire), 2);
    }

    #[test]
    fn status_without_any_engine_file_lists_default_as_not_running() {
        let fixture = Fixture::new("status-none");
        let status: StatusResult = fixture.result("status", Value::Null);
        assert_eq!(status.endpoints.len(), 1);
        assert_eq!(status.endpoints[0].id, "default");
        assert_eq!(status.endpoints[0].engine, EngineState::NotRunning);
        assert!(status.endpoints[0].meters.is_none());
    }

    #[test]
    fn status_of_a_live_engine_has_its_stream_meters_and_named_live_values() {
        let fixture = Fixture::new("status-live").with_config(CONFIG);
        let engine = FakeEngine::start(&fixture.engine_file());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        shared
            .block()
            .live
            .set(key_hash("gone.gain_db"), 1.0)
            .unwrap();

        let status: StatusResult = fixture.result("status", Value::Null);
        drop(engine);

        let endpoint = &status.endpoints[0];
        assert_eq!(endpoint.engine, EngineState::Active);
        assert_eq!(endpoint.config_format, 2);
        assert_eq!((endpoint.sample_rate, endpoint.channels), (48_000, 2));
        let meters = endpoint.meters.as_ref().unwrap();
        assert_eq!(meters.out_peak, [0.5, 0.0]);
        assert_eq!(meters.in_peak.len(), 2);
        let named: Vec<_> = endpoint
            .live
            .iter()
            .map(|v| (v.path.as_deref(), v.value))
            .collect();
        assert!(named.contains(&(Some("pre.gain_db"), -9.0)), "{named:?}");
        assert!(named.contains(&(None, 1.0)), "{named:?}");
    }

    #[test]
    fn an_engine_whose_heartbeat_stands_still_is_not_running() {
        // audiodg.exe was killed: the file still says "active" but nothing moves.
        let fixture = Fixture::new("status-frozen");
        let shared = SharedFile::open_or_create(&fixture.engine_file()).unwrap();
        shared.block().status.mode.store(MODE_ACTIVE, Release);
        let status: StatusResult = fixture.result("status", Value::Null);
        assert_eq!(status.endpoints[0].engine, EngineState::NotRunning);
    }

    #[test]
    fn an_engine_that_stopped_cleanly_says_so() {
        let fixture = Fixture::new("status-stopped");
        let shared = SharedFile::open_or_create(&fixture.engine_file()).unwrap();
        shared.block().status.mode.store(MODE_STOPPED, Release);
        let status: StatusResult = fixture.result("status", Value::Null);
        assert_eq!(status.endpoints[0].engine, EngineState::Stopped);
    }

    #[test]
    fn params_list_the_live_paths_of_the_config() {
        let fixture = Fixture::new("params").with_config(CONFIG);
        let params: ParamsResult = fixture.result("params", Value::Null);
        assert_eq!(params.params, ["bal.balance", "pre.gain_db"]);
    }

    #[test]
    fn params_without_a_config_file_say_so() {
        let fixture = Fixture::new("params-none");
        assert_eq!(fixture.error_code("params", Value::Null), code::NO_CONFIG);
    }

    #[test]
    fn params_of_a_broken_config_say_so() {
        let fixture = Fixture::new("params-broken").with_config("{ not json");
        assert_eq!(fixture.error_code("params", Value::Null), code::NO_CONFIG);
    }

    #[test]
    fn set_writes_the_value_where_the_engine_reads_it() {
        let fixture = Fixture::new("set").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let result: SetResult =
            fixture.result("set", json!({"path": "pre.gain_db", "value": -6.5}));
        assert_eq!(result.path, "pre.gain_db");
        assert_eq!(result.value, -6.5);

        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), Some(-6.5));
    }

    #[test]
    fn set_of_a_path_the_config_does_not_have_is_refused() {
        let fixture = Fixture::new("set-unknown").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        assert_eq!(
            fixture.error_code("set", json!({"path": "nope.gain_db", "value": 1})),
            code::UNKNOWN_PARAMETER
        );
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        assert_eq!(shared.block().live.get(key_hash("nope.gain_db")), None);
    }

    #[test]
    fn set_without_a_running_engine_is_refused_and_writes_nothing() {
        let fixture = Fixture::new("set-no-engine").with_config(CONFIG);
        assert_eq!(
            fixture.error_code("set", json!({"path": "pre.gain_db", "value": 1})),
            code::ENGINE_NOT_RUNNING
        );
        assert!(!fixture.engine_file().exists());
    }

    #[test]
    fn set_with_a_frozen_engine_is_refused_too() {
        let fixture = Fixture::new("set-frozen").with_config(CONFIG);
        let shared = SharedFile::open_or_create(&fixture.engine_file()).unwrap();
        shared.block().status.mode.store(MODE_ACTIVE, Release);
        assert_eq!(
            fixture.error_code("set", json!({"path": "pre.gain_db", "value": 1})),
            code::ENGINE_NOT_RUNNING
        );
        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);
    }

    #[test]
    fn set_without_a_config_says_no_config() {
        let fixture = Fixture::new("set-no-config");
        assert_eq!(
            fixture.error_code("set", json!({"path": "pre.gain_db", "value": 1})),
            code::NO_CONFIG
        );
    }

    #[test]
    fn set_with_missing_or_huge_values_is_a_bad_request() {
        let fixture = Fixture::new("set-bad").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        assert_eq!(
            fixture.error_code("set", json!({"path": "pre.gain_db"})),
            code::BAD_PARAMS
        );
        assert_eq!(
            fixture.error_code("set", json!({"path": "pre.gain_db", "value": 1e39})),
            code::BAD_PARAMS
        );
        assert_eq!(fixture.error_code("set", Value::Null), code::BAD_PARAMS);
    }

    #[test]
    fn set_refuses_a_path_whose_key_collides_with_another_one() {
        // The shared table is keyed by a 32-bit hash; two paths with one hash would overwrite
        // each other. Find such a pair among made-up ids (about 80 000 tries on average).
        let mut seen = std::collections::HashMap::new();
        let (first, second) = (0..)
            .map(|n| format!("n{n}.gain_db"))
            .find_map(|path| {
                seen.insert(key_hash(&path), path.clone())
                    .map(|other| (other, path))
            })
            .unwrap();
        let (a, b) = (
            first.trim_end_matches(".gain_db"),
            second.trim_end_matches(".gain_db"),
        );
        let config = format!(
            r#"{{ "version": 1, "chain": [
                {{ "type": "preamp", "id": "{a}", "gain_db": 0 }},
                {{ "type": "preamp", "id": "{b}", "gain_db": 0 }} ] }}"#
        );
        let fixture = Fixture::new("set-collision").with_config(&config);
        let _engine = FakeEngine::start(&fixture.engine_file());
        assert_eq!(
            fixture.error_code("set", json!({"path": first, "value": 1})),
            code::KEY_COLLISION
        );
    }

    #[test]
    fn set_reports_a_full_table() {
        let ids: Vec<String> = (0..=LIVE_ENTRIES).map(|n| format!("p{n}")).collect();
        let chain: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{ "type": "preamp", "id": "{id}", "gain_db": 0 }}"#))
            .collect();
        let config = format!(r#"{{ "version": 1, "chain": [{}] }}"#, chain.join(","));
        let fixture = Fixture::new("set-full").with_config(&config);
        let _engine = FakeEngine::start(&fixture.engine_file());
        for id in &ids[..LIVE_ENTRIES] {
            let _: SetResult =
                fixture.result("set", json!({"path": format!("{id}.gain_db"), "value": 1}));
        }
        assert_eq!(
            fixture.error_code(
                "set",
                json!({"path": format!("{}.gain_db", ids[LIVE_ENTRIES]), "value": 1})
            ),
            code::TABLE_FULL
        );
    }

    #[test]
    fn clear_empties_the_table_and_raises_the_generation() {
        let fixture = Fixture::new("clear").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        let before = shared.block().header.generation.load(Acquire);

        let result: ClearResult = fixture.result("clear", Value::Null);

        assert_eq!(result.generation, before + 1);
        assert_eq!(shared.block().header.generation.load(Acquire), before + 1);
        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);
    }

    const LOUD: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": 6 },
        { "type": "balance", "id": "bal", "balance": 0.0 }
    ] }"#;

    /// An engine that is alive, with the shared file open for the test to look into.
    fn alive(fixture: &Fixture) -> (FakeEngine, SharedFile) {
        let engine = FakeEngine::start(&fixture.engine_file());
        let shared = SharedFile::open_existing(&fixture.engine_file()).unwrap();
        (engine, shared)
    }

    #[test]
    fn presets_of_a_missing_folder_is_an_empty_list() {
        let fixture = Fixture::new("presets-none");
        let list: PresetsResult = fixture.result("presets", Value::Null);
        assert!(list.presets.is_empty());
    }

    #[test]
    fn presets_lists_good_and_broken_files_and_marks_none_current_at_first() {
        let fixture = Fixture::new("presets-list")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Broken", "{ nope");
        let list: PresetsResult = fixture.result("presets", Value::Null);
        let names: Vec<_> = list
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p.ok, p.current))
            .collect();
        assert_eq!(names, [("Broken", false, false), ("Loud", true, false)]);
        assert!(list.presets[0].error.is_some());
        assert!(list.presets[1].error.is_none());
    }

    #[test]
    fn preset_apply_writes_the_preset_into_the_config_and_marks_it_current() {
        let fixture = Fixture::new("apply")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let applied: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        assert_eq!(applied.name, "Loud");
        assert_eq!(fixture.config_text(), LOUD);
        assert!(!fixture.locations.config.with_extension("json.tmp").exists());

        let list: PresetsResult = fixture.result("presets", Value::Null);
        assert!(list.presets[0].current);
    }

    #[test]
    fn a_hand_edit_of_the_config_removes_the_current_mark() {
        let fixture = Fixture::new("apply-edit")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        fs::write(&fixture.locations.config, CONFIG).unwrap();
        let list: PresetsResult = fixture.result("presets", Value::Null);
        assert!(!list.presets[0].current);
    }

    #[test]
    fn a_config_that_means_the_same_keeps_the_mark_even_when_written_differently() {
        let fixture = Fixture::new("apply-same")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        fs::write(&fixture.locations.config, LOUD.replace("  ", "")).unwrap();
        let list: PresetsResult = fixture.result("presets", Value::Null);
        assert!(list.presets[0].current);
    }

    #[test]
    fn preset_apply_of_a_missing_broken_or_badly_named_preset_changes_nothing() {
        let fixture = Fixture::new("apply-errors")
            .with_config(CONFIG)
            .with_preset("Broken", "{ nope");
        assert_eq!(
            fixture.error_code("preset_apply", json!({"name": "Nothing"})),
            code::PRESET_NOT_FOUND
        );
        assert_eq!(
            fixture.error_code("preset_apply", json!({"name": "Broken"})),
            code::BAD_PRESET
        );
        assert_eq!(
            fixture.error_code("preset_apply", json!({"name": "..\\x"})),
            code::BAD_NAME
        );
        assert_eq!(
            fixture.error_code("preset_apply", json!({})),
            code::BAD_PARAMS
        );
        assert_eq!(fixture.config_text(), CONFIG);
    }

    #[test]
    fn preset_apply_empties_the_live_table_and_raises_the_generation() {
        let fixture = Fixture::new("apply-clear")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let (_engine, shared) = alive(&fixture);
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        let before = shared.block().header.generation.load(Acquire);

        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));

        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);
        assert_eq!(shared.block().header.generation.load(Acquire), before + 1);
    }

    #[test]
    fn preset_apply_works_without_an_engine_and_makes_no_engine_file() {
        let fixture = Fixture::new("apply-no-engine")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.config_text(), LOUD);
        assert!(!fixture.engine_file().exists());
    }

    #[test]
    fn save_without_a_name_writes_the_live_values_into_the_config_and_clears() {
        let fixture = Fixture::new("save-config").with_config(CONFIG);
        let (_engine, shared) = alive(&fixture);
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        shared
            .block()
            .live
            .set(key_hash("gone.gain_db"), 1.0)
            .unwrap();
        let before = shared.block().header.generation.load(Acquire);

        let result: SaveResult = fixture.result("save", json!({}));

        assert_eq!(result.target, SaveTarget::Config);
        assert_eq!(result.name, None);
        assert_eq!(result.values, 1);
        let saved = sfx_engine::Config::parse(&fixture.config_text()).unwrap();
        assert_eq!(
            saved,
            sfx_engine::Config::parse(CONFIG)
                .unwrap()
                .with_values(&[("pre.gain_db".to_string(), -9.0)])
        );
        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);
        assert_eq!(shared.block().header.generation.load(Acquire), before + 1);
    }

    #[test]
    fn save_with_params_null_means_the_config() {
        let fixture = Fixture::new("save-null").with_config(CONFIG);
        let result: SaveResult = fixture.result("save", Value::Null);
        assert_eq!(result.target, SaveTarget::Config);
    }

    #[test]
    fn save_without_an_engine_writes_the_config_as_it_is() {
        let fixture = Fixture::new("save-no-engine").with_config(CONFIG);
        let result: SaveResult = fixture.result("save", json!({}));
        assert_eq!(result.values, 0);
        assert_eq!(
            sfx_engine::Config::parse(&fixture.config_text()).unwrap(),
            sfx_engine::Config::parse(CONFIG).unwrap()
        );
    }

    #[test]
    fn save_does_not_take_values_from_an_engine_that_is_not_moving() {
        let fixture = Fixture::new("save-frozen").with_config(CONFIG);
        let shared = SharedFile::open_or_create(&fixture.engine_file()).unwrap();
        shared.block().status.mode.store(MODE_ACTIVE, Release);
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        let result: SaveResult = fixture.result("save", json!({}));
        assert_eq!(result.values, 0);
    }

    #[test]
    fn save_without_a_config_says_no_config() {
        let fixture = Fixture::new("save-no-config");
        assert_eq!(fixture.error_code("save", json!({})), code::NO_CONFIG);
        assert!(!fixture.locations.config.exists());
    }

    #[test]
    fn save_with_a_name_makes_a_preset_and_leaves_config_and_live_values_alone() {
        let fixture = Fixture::new("save-preset").with_config(CONFIG);
        let (_engine, shared) = alive(&fixture);
        shared
            .block()
            .live
            .set(key_hash("pre.gain_db"), -9.0)
            .unwrap();
        let before = shared.block().header.generation.load(Acquire);

        let result: SaveResult = fixture.result("save", json!({"name": "Mine"}));

        assert_eq!(result.target, SaveTarget::Preset);
        assert_eq!(result.name.as_deref(), Some("Mine"));
        assert_eq!(result.values, 1);
        let text = fs::read_to_string(fixture.locations.presets_dir.join("Mine.json")).unwrap();
        let preset = sfx_engine::Config::parse(&text).unwrap();
        assert_eq!(
            preset,
            sfx_engine::Config::parse(CONFIG)
                .unwrap()
                .with_values(&[("pre.gain_db".to_string(), -9.0)])
        );
        assert_eq!(fixture.config_text(), CONFIG);
        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), Some(-9.0));
        assert_eq!(shared.block().header.generation.load(Acquire), before);
    }

    #[test]
    fn save_with_an_existing_name_needs_force() {
        let fixture = Fixture::new("save-force")
            .with_config(CONFIG)
            .with_preset("Mine", LOUD);
        assert_eq!(
            fixture.error_code("save", json!({"name": "Mine"})),
            code::PRESET_EXISTS
        );
        let result: SaveResult = fixture.result("save", json!({"name": "Mine", "force": true}));
        assert_eq!(result.target, SaveTarget::Preset);
        let text = fs::read_to_string(fixture.locations.presets_dir.join("Mine.json")).unwrap();
        assert_eq!(
            sfx_engine::Config::parse(&text).unwrap(),
            sfx_engine::Config::parse(CONFIG).unwrap()
        );
    }

    #[test]
    fn save_with_a_bad_name_writes_nothing() {
        let fixture = Fixture::new("save-bad-name").with_config(CONFIG);
        assert_eq!(
            fixture.error_code("save", json!({"name": "a/b"})),
            code::BAD_NAME
        );
        assert!(!fixture.locations.presets_dir.exists());
    }

    #[test]
    fn clear_without_an_engine_file_is_engine_not_running() {
        let fixture = Fixture::new("clear-none");
        assert_eq!(
            fixture.error_code("clear", Value::Null),
            code::ENGINE_NOT_RUNNING
        );
    }

    // --- a target per endpoint (M4 step 4, D-60) ---

    const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
    const ABSENT: &str = "11111111-2222-3333-4444-555555555555";
    const TWO: [(&str, &str); 2] = [(HYPERX, "HyperX Cloud 2"), (MONITOR, "VG248")];

    impl Fixture {
        fn result_for<T: serde::de::DeserializeOwned>(
            &self,
            endpoint: &str,
            method: &str,
            params: Value,
        ) -> T {
            let response = self.call_for(Some(endpoint), method, params);
            assert!(response.ok, "{response:?}");
            serde_json::from_value(response.result.unwrap()).unwrap()
        }

        fn error_code_for(&self, endpoint: Option<&str>, method: &str, params: Value) -> String {
            let response = self.call_for(endpoint, method, params);
            assert!(!response.ok, "{response:?}");
            response.error.unwrap().code
        }

        fn text_of(&self, id: &str) -> String {
            fs::read_to_string(self.endpoint_file_of(id)).unwrap()
        }
    }

    #[test]
    fn an_endpoint_that_is_not_managed_or_not_a_guid_is_refused() {
        let fixture = Fixture::new("t-unknown")
            .with_config(CONFIG)
            .with_devices(&TWO[..1], None);
        for bad in [MONITOR, ABSENT, "junk", "../../evil"] {
            assert_eq!(
                fixture.error_code_for(Some(bad), "params", Value::Null),
                code::UNKNOWN_ENDPOINT,
                "{bad}"
            );
        }
    }

    #[test]
    fn the_word_default_names_the_shared_files_even_when_endpoints_are_managed() {
        let fixture = Fixture::new("t-word-default")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, Some(HYPERX));
        let _: PresetApplied =
            fixture.result_for("default", "preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.config_text(), LOUD);
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
    }

    #[test]
    fn without_a_name_the_windows_default_device_is_the_target() {
        let fixture = Fixture::new("t-default")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, Some(MONITOR));
        let applied: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        assert_eq!(applied.name, "Loud");
        assert_eq!(fixture.text_of(MONITOR), LOUD);
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
        assert_eq!(
            fixture.config_text(),
            CONFIG,
            "the shared default is untouched"
        );
    }

    #[test]
    fn when_the_default_device_is_not_managed_the_only_managed_one_is_the_target() {
        let fixture = Fixture::new("t-only")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO[..1], Some(ABSENT));
        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.text_of(HYPERX), LOUD);
    }

    #[test]
    fn several_managed_endpoints_and_no_default_among_them_need_a_name() {
        let fixture = Fixture::new("t-ambiguous")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, Some(ABSENT));
        assert_eq!(
            fixture.error_code("preset_apply", json!({"name": "Loud"})),
            code::NO_ENDPOINT
        );
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
        assert!(!fixture.endpoint_file_of(MONITOR).exists());

        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.text_of(HYPERX), LOUD);
    }

    #[test]
    fn an_endpoint_may_be_named_with_braces_and_capitals() {
        let fixture = Fixture::new("t-braces")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        let named = format!("{{{}}}", HYPERX.to_ascii_uppercase());
        let _: PresetApplied = fixture.result_for(&named, "preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.text_of(HYPERX), LOUD);
    }

    #[test]
    fn each_endpoint_has_its_own_current_preset() {
        let fixture = Fixture::new("t-current")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Loud"}));
        let hyperx: PresetsResult = fixture.result_for(HYPERX, "presets", Value::Null);
        let monitor: PresetsResult = fixture.result_for(MONITOR, "presets", Value::Null);
        assert!(hyperx.presets[0].current);
        assert!(!monitor.presets[0].current);
    }

    #[test]
    fn params_follow_the_endpoints_own_file_and_the_default_otherwise() {
        let fixture = Fixture::new("t-params")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        fs::write(
            fixture.endpoint_file_of(HYPERX),
            r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "mine", "gain_db": 0 } ] }"#,
        )
        .unwrap();
        let own: ParamsResult = fixture.result_for(HYPERX, "params", Value::Null);
        let shared: ParamsResult = fixture.result_for(MONITOR, "params", Value::Null);
        assert_eq!(own.params, ["mine.gain_db"]);
        assert_eq!(shared.params, ["bal.balance", "pre.gain_db"]);
    }

    #[test]
    fn set_reaches_only_the_engine_of_the_target() {
        let fixture = Fixture::new("t-set")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let _hyperx = FakeEngine::start(&fixture.live_file_of(HYPERX));
        let _monitor = FakeEngine::start(&fixture.live_file_of(MONITOR));
        let _: SetResult =
            fixture.result_for(HYPERX, "set", json!({"path": "pre.gain_db", "value": -4.0}));
        let key = key_hash("pre.gain_db");
        let hyperx = SharedFile::open_existing(&fixture.live_file_of(HYPERX)).unwrap();
        let monitor = SharedFile::open_existing(&fixture.live_file_of(MONITOR)).unwrap();
        assert_eq!(hyperx.block().live.get(key), Some(-4.0));
        assert_eq!(monitor.block().live.get(key), None);
    }

    #[test]
    fn set_on_an_endpoint_without_a_running_engine_is_refused_even_if_another_runs() {
        let fixture = Fixture::new("t-set-idle")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let _monitor = FakeEngine::start(&fixture.live_file_of(MONITOR));
        assert_eq!(
            fixture.error_code_for(
                Some(HYPERX),
                "set",
                json!({"path": "pre.gain_db", "value": 1.0})
            ),
            code::ENGINE_NOT_RUNNING
        );
    }

    #[test]
    fn status_lists_every_managed_endpoint_with_its_name_and_marks_the_idle_ones() {
        let fixture = Fixture::new("t-status")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let _hyperx = FakeEngine::start(&fixture.live_file_of(HYPERX));
        let status: StatusResult = fixture.result("status", Value::Null);
        let seen: Vec<_> = status
            .endpoints
            .iter()
            .map(|e| (e.id.as_str(), e.name.as_deref(), e.engine))
            .collect();
        assert_eq!(
            seen,
            [
                (HYPERX, Some("HyperX Cloud 2"), EngineState::Active),
                (MONITOR, Some("VG248"), EngineState::NotRunning),
            ]
        );

        let one: StatusResult = fixture.result_for(MONITOR, "status", Value::Null);
        assert_eq!(one.endpoints.len(), 1);
        assert_eq!(one.endpoints[0].id, MONITOR);
    }

    #[test]
    fn devices_say_which_is_the_default_which_has_a_file_and_which_preset_it_holds() {
        let fixture = Fixture::new("t-devices")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, Some(MONITOR));
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Loud"}));
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(
            list.devices,
            [
                DeviceEntry {
                    id: HYPERX.into(),
                    name: "HyperX Cloud 2".into(),
                    is_default: false,
                    own_config: true,
                    preset: Some("Loud".into()),
                    rule: None,
                },
                DeviceEntry {
                    id: MONITOR.into(),
                    name: "VG248".into(),
                    is_default: true,
                    own_config: false,
                    preset: None,
                    rule: None,
                },
            ]
        );

        // A hand edit of the file means the preset no longer describes it.
        fs::write(fixture.endpoint_file_of(HYPERX), CONFIG).unwrap();
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].preset, None);
        assert!(list.devices[0].own_config);
    }

    #[test]
    fn with_no_managed_endpoint_there_are_no_devices_and_commands_use_the_shared_files() {
        let fixture = Fixture::new("t-none")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD);
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert!(list.devices.is_empty());
        let _: PresetApplied = fixture.result("preset_apply", json!({"name": "Loud"}));
        assert_eq!(fixture.config_text(), LOUD);
    }

    #[test]
    fn device_reset_gives_the_endpoint_a_fresh_copy_of_the_default_file() {
        let fixture = Fixture::new("t-reset")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Loud"}));
        let reset: DeviceResetResult = fixture.result_for(HYPERX, "device_reset", Value::Null);
        assert_eq!(
            reset,
            DeviceResetResult {
                id: HYPERX.into(),
                replaced: true
            }
        );
        assert_eq!(
            fs::read_to_string(fixture.endpoint_file_of(HYPERX)).unwrap(),
            CONFIG,
            "the device keeps a file of its own, now a copy of config.json"
        );

        let again: DeviceResetResult = fixture.result_for(HYPERX, "device_reset", Value::Null);
        assert!(again.replaced, "the file is there to be replaced again");
        let presets: PresetsResult = fixture.result_for(HYPERX, "presets", Value::Null);
        assert!(
            !presets.presets[0].current,
            "the remembered preset is forgotten"
        );
    }

    #[test]
    fn the_shared_default_cannot_be_reset() {
        let fixture = Fixture::new("t-reset-default").with_config(CONFIG);
        assert_eq!(
            fixture.error_code("device_reset", Value::Null),
            code::BAD_PARAMS
        );
        assert_eq!(fixture.config_text(), CONFIG);
    }

    #[test]
    fn save_writes_the_live_values_into_the_endpoints_own_file() {
        let fixture = Fixture::new("t-save")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let _engine = FakeEngine::start(&fixture.live_file_of(HYPERX));
        let _: SetResult =
            fixture.result_for(HYPERX, "set", json!({"path": "pre.gain_db", "value": -9.0}));
        let saved: SaveResult = fixture.result_for(HYPERX, "save", json!({}));
        assert_eq!(saved.target, SaveTarget::Config);
        assert_eq!(saved.values, 1);
        assert!(
            fixture.text_of(HYPERX).contains("-9"),
            "{}",
            fixture.text_of(HYPERX)
        );
        assert_eq!(
            fixture.config_text(),
            CONFIG,
            "the shared default is untouched"
        );
        assert!(!fixture.endpoint_file_of(MONITOR).exists());
    }

    // --- rules (D-60) ---

    fn with_rules(fixture: &Fixture, rules: &[(&str, &str)]) {
        let state = TrayState {
            rules: rules
                .iter()
                .map(|(device, preset)| crate::state::Rule {
                    device: Some((*device).into()),
                    app: None,
                    preset: (*preset).into(),
                    name: None,
                })
                .collect(),
            ..TrayState::default()
        };
        state.save(&fixture.locations.tray).unwrap();
    }

    #[test]
    fn a_rule_gives_a_new_endpoint_its_preset() {
        let fixture = Fixture::new("r-new")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        with_rules(
            &fixture,
            &[(&format!("{{{}}}", HYPERX.to_uppercase()), "Loud")],
        );
        let lines = fixture.service.apply_rules();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("applied"), "{lines:?}");
        assert_eq!(fixture.text_of(HYPERX), LOUD);
        assert!(!fixture.endpoint_file_of(MONITOR).exists());
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].preset.as_deref(), Some("Loud"));
    }

    #[test]
    fn a_rule_leaves_an_endpoint_that_has_a_file_alone() {
        let fixture = Fixture::new("r-file")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        fs::write(fixture.endpoint_file_of(HYPERX), CONFIG).unwrap();
        with_rules(&fixture, &[(HYPERX, "Loud")]);
        let lines = fixture.service.apply_rules();
        assert!(lines[0].contains("left alone"), "{lines:?}");
        assert_eq!(fixture.text_of(HYPERX), CONFIG);
    }

    #[test]
    fn the_first_rule_for_an_endpoint_wins() {
        let fixture = Fixture::new("r-first")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Quiet", CONFIG)
            .with_devices(&TWO, None);
        with_rules(&fixture, &[(HYPERX, "Loud"), (HYPERX, "Quiet")]);
        let lines = fixture.service.apply_rules();
        assert_eq!(lines.len(), 2);
        assert_eq!(fixture.text_of(HYPERX), LOUD);
    }

    #[test]
    fn a_rule_that_cannot_be_applied_says_why_and_changes_nothing() {
        let fixture = Fixture::new("r-bad")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO[..1], None);
        with_rules(
            &fixture,
            &[
                (ABSENT, "Loud"),
                ("not a guid", "Loud"),
                (HYPERX, "Gone"),
                (MONITOR, "Loud"),
            ],
        );
        let lines = fixture.service.apply_rules();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("not managed"), "{lines:?}");
        assert!(lines[1].contains("not an endpoint GUID"), "{lines:?}");
        assert!(lines[2].contains("preset_not_found"), "{lines:?}");
        assert!(lines[3].contains("not managed"), "{lines:?}");
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
    }

    // --- rules per application (D-61) ---

    fn rule_base_of(fixture: &Fixture, id: &str) -> Option<crate::state::RuleBase> {
        TrayState::load(&fixture.locations.tray)
            .rule_base(id)
            .cloned()
    }

    #[test]
    fn a_rule_that_begins_on_an_endpoint_without_a_file_makes_one_and_the_end_removes_it() {
        let fixture = Fixture::new("b-none")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        let line = fixture.service.begin_rule(HYPERX, "Loud");
        assert!(line.contains("applied"), "{line}");
        assert_eq!(fixture.text_of(HYPERX), LOUD);
        let base = rule_base_of(&fixture, HYPERX).unwrap();
        assert_eq!(base.before, None);
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].rule.as_deref(), Some("Loud"));
        assert_eq!(list.devices[1].rule, None);

        let line = fixture.service.end_rule(HYPERX);
        assert!(line.contains("back"), "{line}");
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
        assert!(rule_base_of(&fixture, HYPERX).is_none());
    }

    #[test]
    fn the_end_puts_back_the_text_that_was_there_and_the_preset_that_counted() {
        let fixture = Fixture::new("b-back")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Mine", CONFIG)
            .with_devices(&TWO, None);
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Mine"}));
        fixture.service.begin_rule(HYPERX, "Loud");
        assert_eq!(fixture.text_of(HYPERX), LOUD);
        fixture.service.end_rule(HYPERX);
        assert_eq!(fixture.text_of(HYPERX), CONFIG);
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].preset.as_deref(), Some("Mine"));
        assert_eq!(list.devices[0].rule, None);
    }

    #[test]
    fn a_second_rule_keeps_the_first_before_not_the_text_the_first_wrote() {
        let fixture = Fixture::new("b-switch")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Quiet", CONFIG)
            .with_devices(&TWO, None);
        fs::write(fixture.endpoint_file_of(HYPERX), "original").unwrap();
        fixture.service.begin_rule(HYPERX, "Loud");
        fixture.service.begin_rule(HYPERX, "Quiet");
        assert_eq!(fixture.text_of(HYPERX), CONFIG);
        fixture.service.end_rule(HYPERX);
        assert_eq!(fixture.text_of(HYPERX), "original");
    }

    #[test]
    fn a_preset_chosen_by_hand_during_a_rule_is_no_longer_called_the_rule() {
        let fixture = Fixture::new("b-label")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Mine", CONFIG)
            .with_devices(&TWO, None);
        fixture.service.begin_rule(HYPERX, "Loud");
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].rule.as_deref(), Some("Loud"));
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Mine"}));
        let list: DevicesResult = fixture.result("devices", Value::Null);
        assert_eq!(list.devices[0].rule, None);
        assert_eq!(list.devices[0].preset.as_deref(), Some("Mine"));
    }

    #[test]
    fn a_file_changed_during_the_rule_stays_as_it_is() {
        let fixture = Fixture::new("b-changed")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_preset("Mine", CONFIG)
            .with_devices(&TWO, None);
        fixture.service.begin_rule(HYPERX, "Loud");
        let _: PresetApplied = fixture.result_for(HYPERX, "preset_apply", json!({"name": "Mine"}));
        let line = fixture.service.end_rule(HYPERX);
        assert!(line.contains("left as it is"), "{line}");
        assert_eq!(fixture.text_of(HYPERX), CONFIG);
        assert!(rule_base_of(&fixture, HYPERX).is_none());
    }

    #[test]
    fn a_rule_with_a_missing_preset_changes_nothing() {
        let fixture = Fixture::new("b-gone")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let line = fixture.service.begin_rule(HYPERX, "Gone");
        assert!(line.contains("preset_not_found"), "{line}");
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
        assert!(rule_base_of(&fixture, HYPERX).is_none());
    }

    #[test]
    fn what_a_previous_run_left_is_found_again_and_a_reset_forgets_it() {
        let fixture = Fixture::new("b-resume")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        fixture.service.begin_rule(HYPERX, "Loud");
        assert_eq!(
            fixture.service.resumable(),
            [(HYPERX.to_string(), "Loud".to_string())]
        );
        let _: DeviceResetResult = fixture.result_for(HYPERX, "device_reset", Value::Null);
        assert!(fixture.service.resumable().is_empty());
        assert_eq!(
            fixture.text_of(HYPERX),
            CONFIG,
            "back to the default's text"
        );
    }

    #[test]
    fn the_end_of_a_rule_nobody_remembers_is_harmless() {
        let fixture = Fixture::new("b-nothing")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        assert!(
            fixture
                .service
                .end_rule(HYPERX)
                .contains("nothing to put back")
        );
    }

    #[test]
    fn rules_with_an_app_are_not_start_rules() {
        let fixture = Fixture::new("b-start")
            .with_config(CONFIG)
            .with_preset("Loud", LOUD)
            .with_devices(&TWO, None);
        let state = TrayState {
            rules: vec![
                crate::state::Rule {
                    device: None,
                    app: Some("game.exe".into()),
                    preset: "Loud".into(),
                    name: None,
                },
                crate::state::Rule {
                    device: None,
                    app: None,
                    preset: "Loud".into(),
                    name: None,
                },
            ],
            ..TrayState::default()
        };
        state.save(&fixture.locations.tray).unwrap();
        let lines = fixture.service.apply_rules();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("ignored"), "{lines:?}");
        assert_eq!(fixture.service.app_rules().len(), 1);
        assert!(!fixture.endpoint_file_of(HYPERX).exists());
    }

    #[test]
    fn without_rules_nothing_happens() {
        let fixture = Fixture::new("r-none")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        assert!(fixture.service.apply_rules().is_empty());
    }

    // --- config_get, config_set and effect_types (D-75) ---

    fn get(fixture: &Fixture) -> ConfigGetResult {
        fixture.result("config_get", Value::Null)
    }

    fn set_config(fixture: &Fixture, revision: &str, config: Value) -> Response {
        fixture.call(
            "config_set",
            json!({"revision": revision, "config": config}),
        )
    }

    const CHAIN: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -6 },
        { "type": "eq", "id": "eq1", "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 3, "q": 1.5 } ] }
    ] }"#;

    #[test]
    fn effect_types_lists_what_the_engine_can_build() {
        let fixture = Fixture::new("types");
        let result: sfx_ipc::protocol::EffectTypesResult =
            fixture.result("effect_types", Value::Null);
        let types: Vec<sfx_engine::EffectType> =
            serde_json::from_value(result.effect_types).unwrap();
        let kinds: Vec<_> = types.iter().map(|t| t.kind.as_str()).collect();
        assert_eq!(kinds, ["preamp", "eq", "balance"]);
    }

    #[test]
    fn config_get_gives_the_file_a_revision_and_says_whose_file_it_is() {
        let fixture = Fixture::new("cg").with_config(CONFIG);
        let got = get(&fixture);
        assert_eq!(got.config["chain"][0]["id"], "pre");
        assert_eq!(got.config["chain"][0]["gain_db"], -3.0);
        assert!(!got.own_config, "the endpoint follows config.json");
        assert_eq!(got.live_values, 0);
        assert_eq!(
            get(&fixture).revision,
            got.revision,
            "the same text, the same revision"
        );
    }

    #[test]
    fn config_get_lays_the_live_values_over_the_file() {
        let fixture = Fixture::new("cg-live").with_config(CONFIG);
        let _engine = FakeEngine::start(&fixture.engine_file());
        let before = get(&fixture).revision;
        let _: SetResult = fixture.result("set", json!({"path": "pre.gain_db", "value": -9.0}));
        let got = get(&fixture);
        assert_eq!(got.config["chain"][0]["gain_db"], -9.0);
        assert_eq!(got.live_values, 1);
        assert_eq!(got.revision, before, "the file did not change");
    }

    #[test]
    fn config_get_without_or_with_a_broken_config_says_no_config() {
        let fixture = Fixture::new("cg-none");
        assert_eq!(
            fixture.error_code("config_get", Value::Null),
            code::NO_CONFIG
        );
        let fixture = Fixture::new("cg-bad").with_config("{ not json");
        assert_eq!(
            fixture.error_code("config_get", Value::Null),
            code::NO_CONFIG
        );
    }

    #[test]
    fn config_set_with_the_current_revision_writes_the_file_and_gives_the_next_revision() {
        let fixture = Fixture::new("cs").with_config(CONFIG);
        let revision = get(&fixture).revision;
        let new: Value = serde_json::from_str(CHAIN).unwrap();

        let response = set_config(&fixture, &revision, new);
        assert!(response.ok, "{response:?}");
        let done: ConfigSetResult = serde_json::from_value(response.result.unwrap()).unwrap();

        assert_ne!(done.revision, revision);
        assert_eq!(get(&fixture).revision, done.revision);
        let written = Config::parse(&fixture.config_text()).unwrap();
        assert_eq!(written, Config::parse(CHAIN).unwrap());
    }

    #[test]
    fn config_set_after_another_change_is_refused_and_writes_nothing() {
        let fixture = Fixture::new("cs-stale").with_config(CONFIG);
        let revision = get(&fixture).revision;
        // Something else (a hand edit, an application rule, sfx-ctl) changed the file.
        fs::write(&fixture.locations.config, CHAIN).unwrap();

        let response = set_config(&fixture, &revision, serde_json::from_str(CONFIG).unwrap());

        assert!(!response.ok);
        assert_eq!(response.error.unwrap().code, code::CONFIG_CHANGED);
        assert_eq!(fixture.config_text(), CHAIN);
    }

    #[test]
    fn a_stale_config_set_cannot_be_repeated_with_the_revision_it_gave() {
        let fixture = Fixture::new("cs-twice").with_config(CONFIG);
        let revision = get(&fixture).revision;
        let new: Value = serde_json::from_str(CHAIN).unwrap();
        assert!(set_config(&fixture, &revision, new.clone()).ok);
        let again = set_config(&fixture, &revision, new);
        assert_eq!(again.error.unwrap().code, code::CONFIG_CHANGED);
    }

    #[test]
    fn config_set_refuses_a_config_the_engine_would_not_read() {
        let fixture = Fixture::new("cs-bad").with_config(CONFIG);
        let revision = get(&fixture).revision;
        for bad in [
            json!({"version": 1, "chain": [{"type": "reverb"}]}),
            json!({"version": 2, "chain": []}),
            json!({"version": 1, "chain": [
                {"type": "preamp", "id": "a b", "gain_db": 0}]}),
            json!({"version": 1, "chain": [
                {"type": "preamp", "id": "x", "gain_db": 0},
                {"type": "balance", "id": "x", "balance": 0}]}),
            json!("a string"),
        ] {
            let response = set_config(&fixture, &revision, bad.clone());
            assert!(!response.ok, "{bad}");
            assert_eq!(response.error.unwrap().code, code::BAD_CONFIG, "{bad}");
        }
        assert_eq!(fixture.config_text(), CONFIG);
        assert_eq!(
            fixture.error_code("config_set", json!({"revision": "x"})),
            code::BAD_PARAMS
        );
    }

    #[test]
    fn config_set_passes_on_the_warnings_of_the_compiler() {
        let fixture = Fixture::new("cs-warn").with_config(CONFIG);
        let revision = get(&fixture).revision;
        let loud = json!({"version": 1, "chain": [{"type": "preamp", "gain_db": 99}]});
        let done: ConfigSetResult =
            serde_json::from_value(set_config(&fixture, &revision, loud).result.unwrap()).unwrap();
        assert!(!done.warnings.is_empty(), "{done:?}");
    }

    #[test]
    fn config_set_can_make_the_first_config_but_only_when_there_is_none() {
        let fixture = Fixture::new("cs-first");
        let new: Value = serde_json::from_str(CHAIN).unwrap();
        assert!(set_config(&fixture, sfx_ipc::protocol::REVISION_NONE, new.clone()).ok);
        assert!(Config::parse(&fixture.config_text()).is_ok());
        // Now there is a file, so "none" is out of date.
        let again = set_config(&fixture, sfx_ipc::protocol::REVISION_NONE, new);
        assert_eq!(again.error.unwrap().code, code::CONFIG_CHANGED);
    }

    #[test]
    fn config_set_drops_the_live_values_and_raises_the_generation() {
        let fixture = Fixture::new("cs-live").with_config(CONFIG);
        let (_engine, shared) = alive(&fixture);
        let _: SetResult = fixture.result("set", json!({"path": "pre.gain_db", "value": -9.0}));
        let revision = get(&fixture).revision;
        let before = shared.block().header.generation.load(Acquire);

        let new: Value = serde_json::from_str(CHAIN).unwrap();
        assert!(set_config(&fixture, &revision, new).ok);

        assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);
        assert_eq!(shared.block().header.generation.load(Acquire), before + 1);
    }

    #[test]
    fn config_set_works_without_a_running_engine() {
        let fixture = Fixture::new("cs-idle").with_config(CONFIG);
        let revision = get(&fixture).revision;
        assert!(set_config(&fixture, &revision, serde_json::from_str(CHAIN).unwrap()).ok);
        assert!(!fixture.engine_file().exists(), "no engine file is made");
    }

    #[test]
    fn config_set_on_an_endpoint_writes_its_own_file_and_leaves_the_shared_one() {
        let fixture = Fixture::new("cs-device")
            .with_config(CONFIG)
            .with_devices(&TWO, None);
        let got: ConfigGetResult = fixture.result_for(HYPERX, "config_get", Value::Null);
        assert!(!got.own_config);

        let response = fixture.call_for(
            Some(HYPERX),
            "config_set",
            json!({"revision": got.revision, "config": serde_json::from_str::<Value>(CHAIN).unwrap()}),
        );
        assert!(response.ok, "{response:?}");

        assert_eq!(
            fixture.config_text(),
            CONFIG,
            "the shared default is untouched"
        );
        assert!(fixture.text_of(HYPERX).contains("eq1"));
        let after: ConfigGetResult = fixture.result_for(HYPERX, "config_get", Value::Null);
        assert!(after.own_config);
        assert!(!fixture.endpoint_file_of(MONITOR).exists());
    }
}
