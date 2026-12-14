//! The commands the tray answers on the pipe, without any I/O of the pipe itself.
//!
//! `Service::handle` is blocking (it reads files and waits a few milliseconds to see whether an
//! engine's heartbeat moves), so the server runs it on a blocking-pool thread.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{AcqRel, Acquire};
use std::time::Duration;

use serde::de::DeserializeOwned;
use sfx_engine::Config;
use sfx_ipc::layout::{
    LiveCursor, METER_CHANNELS, MODE_ACTIVE, MODE_BYPASS, MODE_FAULTED, MODE_STOPPED, key_hash,
};
use sfx_ipc::paths::{self, DEFAULT_ENDPOINT};
use sfx_ipc::protocol::{
    ClearResult, EndpointStatus, EngineState, LiveValue, Meters, ParamsResult, PresetApplied,
    PresetEntry, PresetParams, PresetsResult, Request, Response, SaveParams, SaveResult,
    SaveTarget, SetParams, SetResult, StatusResult, code, method,
};
use sfx_ipc::{IpcError, SharedFile};

use crate::files::write_atomic;
use crate::presets::{PresetError, PresetStore};
use crate::state::TrayState;

/// How long to watch a heartbeat before calling it frozen. The engine's control thread ticks
/// about every 15 ms, so this sees two or three beats from a live one.
const DEFAULT_PROBE: Duration = Duration::from_millis(40);

/// Where the tray's files are.
#[derive(Debug, Clone)]
pub struct Locations {
    pub config: PathBuf,
    pub run_dir: PathBuf,
    pub presets_dir: PathBuf,
    /// `tray.json`.
    pub tray: PathBuf,
}

impl Locations {
    /// The real folders under `%ProgramData%\system-audio-fx`.
    pub fn system() -> Self {
        Self {
            config: paths::config_path(),
            run_dir: paths::run_dir(),
            presets_dir: paths::presets_dir(),
            tray: paths::tray_path(),
        }
    }

    /// The same layout under another root, for tests.
    pub fn under(root: &Path) -> Self {
        Self {
            config: root.join("config").join("config.json"),
            run_dir: root.join("run"),
            presets_dir: root.join("presets"),
            tray: root.join("tray.json"),
        }
    }
}

#[derive(Debug)]
pub struct Service {
    locations: Locations,
    presets: PresetStore,
    probe: Duration,
}

/// An error that goes back to the client as `{code, message}`.
type Failure = (&'static str, String);

impl Service {
    pub fn new(locations: Locations) -> Self {
        Self {
            presets: PresetStore::new(locations.presets_dir.clone()),
            locations,
            probe: DEFAULT_PROBE,
        }
    }

    #[must_use]
    pub fn with_probe(mut self, probe: Duration) -> Self {
        self.probe = probe;
        self
    }

    pub fn handle(&self, request: &Request) -> Response {
        let id = request.id;
        let outcome = match request.method.as_str() {
            method::STATUS => self.status().map(|r| Response::success(id, &r)),
            method::PARAMS => self.params().map(|r| Response::success(id, &r)),
            method::SET => self.set(&request.params).map(|r| Response::success(id, &r)),
            method::CLEAR => self.clear().map(|r| Response::success(id, &r)),
            method::PRESETS => self.presets().map(|r| Response::success(id, &r)),
            method::PRESET_APPLY => self
                .preset_apply(&request.params)
                .map(|r| Response::success(id, &r)),
            method::SAVE => self
                .save(&request.params)
                .map(|r| Response::success(id, &r)),
            other => Err((code::UNKNOWN_METHOD, format!("no method named {other:?}"))),
        };
        outcome.unwrap_or_else(|(code, message)| Response::failure(Some(id), code, &message))
    }

    fn status(&self) -> Result<StatusResult, Failure> {
        let names = self.live_names();
        let opened: Vec<(String, Option<SharedFile>)> = self
            .endpoint_ids()
            .into_iter()
            .map(|id| {
                let file = self.open(&id).ok();
                (id, file)
            })
            .collect();
        let beats = self.beats(opened.iter().filter_map(|(_, file)| file.as_ref()));
        let mut beats = beats.into_iter();
        let endpoints = opened
            .iter()
            .map(|(id, file)| match file {
                Some(file) => describe(id, file, beats.next().unwrap_or(false), &names),
                None => EndpointStatus::not_running(id),
            })
            .collect();
        Ok(StatusResult { endpoints })
    }

    fn params(&self) -> Result<ParamsResult, Failure> {
        Ok(ParamsResult {
            params: self.read_config()?.live_paths(),
        })
    }

    fn set(&self, params: &serde_json::Value) -> Result<SetResult, Failure> {
        let SetParams { path, value } = parse_params(params)?;
        if !value.is_finite() {
            return Err((code::BAD_PARAMS, "the value must be a finite number".into()));
        }
        let paths = self.read_config()?.live_paths();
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

        let files = self.alive_files();
        let alive: Vec<&SharedFile> = files.iter().collect();
        if alive.is_empty() {
            return Err((
                code::ENGINE_NOT_RUNNING,
                "no engine is processing audio".into(),
            ));
        }
        for file in alive {
            file.block()
                .live
                .set(key, value)
                .map_err(|_| (code::TABLE_FULL, "the live table is full".to_string()))?;
        }
        Ok(SetResult { path, value })
    }

    fn clear(&self) -> Result<ClearResult, Failure> {
        self.clear_files()
            .map(|generation| ClearResult { generation })
            .ok_or((code::ENGINE_NOT_RUNNING, "no engine file exists".into()))
    }

    /// Empties the live table of every existing file and raises its `generation`. Returns the
    /// highest new generation, or `None` when there is no file.
    fn clear_files(&self) -> Option<u32> {
        let mut generation = None;
        for id in self.endpoint_ids() {
            let Ok(file) = self.open(&id) else { continue };
            // Empty the table first, then raise the generation: the engine drops the values it
            // holds when it sees the new generation (D-54).
            file.block().live.clear();
            let new = file.block().header.generation.fetch_add(1, AcqRel) + 1;
            generation = generation.max(Some(new));
        }
        generation
    }

    fn presets(&self) -> Result<PresetsResult, Failure> {
        let config = self.read_config().ok();
        let remembered = TrayState::load(&self.locations.tray).current_preset;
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

    fn preset_apply(&self, params: &serde_json::Value) -> Result<PresetApplied, Failure> {
        let PresetParams { name } = parse_params(params)?;
        let (text, _) = self.presets.read(&name).map_err(preset_failure)?;
        write_atomic(&self.locations.config, &text)
            .map_err(|e| (code::INTERNAL, format!("cannot write the config: {e}")))?;
        // Remembering the name is a convenience: losing it must not fail the apply.
        let state = TrayState {
            current_preset: Some(name.clone()),
            ..TrayState::load(&self.locations.tray)
        };
        let _ = state.save(&self.locations.tray);
        self.clear_files();
        Ok(PresetApplied { name })
    }

    fn save(&self, params: &serde_json::Value) -> Result<SaveResult, Failure> {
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
        let base = self.read_config()?;
        let (laid, values) = self.live_values(&base);
        let config = base.with_values(&laid);
        let text = config.to_json();
        if Config::parse(&text).is_err() {
            return Err((code::INTERNAL, "the config could not be written".into()));
        }
        let values = u32::try_from(values).unwrap_or(u32::MAX);
        match name {
            None => {
                write_atomic(&self.locations.config, &text)
                    .map_err(|e| (code::INTERNAL, format!("cannot write the config: {e}")))?;
                self.clear_files();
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

    /// The live values of the first engine that is alive, by path, for the paths `config`
    /// has; and how many there are.
    fn live_values(&self, config: &Config) -> (Vec<(String, f32)>, usize) {
        let files = self.alive_files();
        let Some(file) = files.first() else {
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

    /// The endpoint files whose engine is processing audio right now.
    fn alive_files(&self) -> Vec<SharedFile> {
        let files: Vec<SharedFile> = self
            .endpoint_ids()
            .iter()
            .filter_map(|id| self.open(id).ok())
            .collect();
        let moving = self.beats(files.iter());
        files
            .into_iter()
            .zip(moving)
            .filter_map(|(file, moving)| moving.then_some(file))
            .collect()
    }

    fn read_config(&self) -> Result<Config, Failure> {
        let no_config = |why: String| (code::NO_CONFIG, why);
        let text = fs::read_to_string(&self.locations.config).map_err(|e| {
            no_config(format!(
                "cannot read {}: {e}",
                self.locations.config.display()
            ))
        })?;
        Config::parse(&text).map_err(|e| no_config(format!("the config is not valid: {e}")))
    }

    /// Paths of the current config, for naming keys; empty when there is no usable config.
    fn live_names(&self) -> Vec<String> {
        self.read_config()
            .map(|config| config.live_paths())
            .unwrap_or_default()
    }

    /// The endpoints that have a file in the run folder, and `default` always.
    fn endpoint_ids(&self) -> Vec<String> {
        let mut ids = vec![DEFAULT_ENDPOINT.to_string()];
        if let Ok(entries) = fs::read_dir(&self.locations.run_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "bin")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    && !ids.iter().any(|id| id == stem)
                {
                    ids.push(stem.to_string());
                }
            }
        }
        ids.sort();
        ids
    }

    fn open(&self, id: &str) -> Result<SharedFile, IpcError> {
        SharedFile::open_existing(&self.locations.run_dir.join(format!("{id}.bin")))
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

fn describe(id: &str, file: &SharedFile, moving: bool, names: &[String]) -> EndpointStatus {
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
        id: id.to_string(),
        engine,
        sample_rate: status.sample_rate.load(Acquire),
        channels,
        heartbeat: status.heartbeat.load(Acquire),
        blocks: status.blocks.load(Acquire),
        swaps: status.swaps.load(Acquire),
        live_seen: status.live_seen.load(Acquire),
        meters,
        live,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use sfx_ipc::SharedFile;
    use sfx_ipc::layout::{LIVE_ENTRIES, MODE_ACTIVE, MODE_STOPPED, key_hash};
    use sfx_ipc::protocol::{
        ClearResult, EngineState, ParamsResult, PresetApplied, PresetsResult, SaveResult,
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
            self.service.handle(&Request {
                id: 9,
                method: method.into(),
                params,
            })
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
}
