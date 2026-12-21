//! The messages on the pipe: one JSON object per line (D-48).
//!
//! After connecting, the server sends a `Hello` line. Then the client sends `Request`s and
//! reads one `Response` with the same `id` for each. Server-pushed events (meters, preset
//! changes) will arrive as extra lines with an `event` field; clients skip lines they do not
//! know.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;

/// The longest line either side accepts; a longer one is a broken or hostile peer.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

pub mod method {
    pub const STATUS: &str = "status";
    pub const PARAMS: &str = "params";
    pub const SET: &str = "set";
    pub const CLEAR: &str = "clear";
    pub const PRESETS: &str = "presets";
    pub const PRESET_APPLY: &str = "preset_apply";
    pub const SAVE: &str = "save";
    pub const DEVICES: &str = "devices";
    pub const DEVICE_RESET: &str = "device_reset";
    pub const CONFIG_GET: &str = "config_get";
    pub const CONFIG_SET: &str = "config_set";
    pub const EFFECT_TYPES: &str = "effect_types";
    pub const SPECTRUM: &str = "spectrum";
    pub const COST: &str = "cost";
}

pub mod code {
    pub const BAD_REQUEST: &str = "bad_request";
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    pub const BAD_PARAMS: &str = "bad_params";
    pub const ENGINE_NOT_RUNNING: &str = "engine_not_running";
    pub const NO_CONFIG: &str = "no_config";
    pub const UNKNOWN_PARAMETER: &str = "unknown_parameter";
    pub const KEY_COLLISION: &str = "key_collision";
    pub const TABLE_FULL: &str = "table_full";
    pub const BAD_NAME: &str = "bad_name";
    pub const PRESET_NOT_FOUND: &str = "preset_not_found";
    pub const PRESET_EXISTS: &str = "preset_exists";
    /// The request names an endpoint the tray does not manage.
    pub const UNKNOWN_ENDPOINT: &str = "unknown_endpoint";
    /// No endpoint was named and the tray cannot tell which one is meant (D-60).
    pub const NO_ENDPOINT: &str = "no_endpoint";
    pub const BAD_PRESET: &str = "bad_preset";
    /// `config_set` sent a config that is not valid (the message says why).
    pub const BAD_CONFIG: &str = "bad_config";
    /// `config_set` started from a revision that is no longer the current one (D-75).
    pub const CONFIG_CHANGED: &str = "config_changed";
    pub const INTERNAL: &str = "internal";
}

/// The first line the server sends on every connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub event: String,
    pub app: String,
    pub protocol_version: u32,
}

impl Hello {
    pub fn new() -> Self {
        Self {
            event: "hello".into(),
            app: "sfx-tray".into(),
            protocol_version: PROTOCOL_VERSION,
        }
    }
}

impl Default for Hello {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    /// The endpoint (its GUID) the command is for. Without it the tray picks one: the Windows
    /// default device if it is managed, else the only managed one (D-60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

impl Request {
    pub fn new(id: u64, method: &str, params: Value) -> Self {
        Self {
            id,
            method: method.into(),
            params,
            endpoint: None,
        }
    }

    #[must_use]
    pub fn for_endpoint(mut self, endpoint: Option<&str>) -> Self {
        self.endpoint = endpoint.map(str::to_string);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// `None` only when the request was too broken to read its `id`.
    pub id: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RemoteError>,
}

impl Response {
    pub fn success(id: u64, result: &impl Serialize) -> Self {
        match serde_json::to_value(result) {
            Ok(result) => Self {
                id: Some(id),
                ok: true,
                result: Some(result),
                error: None,
            },
            Err(error) => Self::failure(Some(id), code::INTERNAL, &error.to_string()),
        }
    }

    pub fn failure(id: Option<u64>, code: &str, message: &str) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(RemoteError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Active,
    Bypass,
    Faulted,
    Stopped,
    /// No shared file, or its heartbeat does not move: no APO is processing audio.
    NotRunning,
}

/// Peaks and RMS per channel, only as many channels as the stream has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meters {
    pub in_peak: Vec<f32>,
    pub in_rms: Vec<f32>,
    pub out_peak: Vec<f32>,
    pub out_rms: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveValue {
    pub key: u32,
    /// The parameter path when the config still has one hashing to `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub value: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndpointStatus {
    pub id: String,
    /// The device's name in Windows, when the tray knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub engine: EngineState,
    pub sample_rate: u32,
    pub channels: u32,
    pub heartbeat: u32,
    pub blocks: u64,
    pub swaps: u32,
    pub live_seen: u32,
    /// The config format the engine understands (`sfx_engine::CONFIG_FORMAT`); 0 when it is older
    /// than the field, or has not run on this endpoint.
    #[serde(default)]
    pub config_format: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meters: Option<Meters>,
    #[serde(default)]
    pub live: Vec<LiveValue>,
}

impl EndpointStatus {
    pub fn not_running(id: &str) -> Self {
        Self {
            id: id.into(),
            name: None,
            engine: EngineState::NotRunning,
            sample_rate: 0,
            channels: 0,
            heartbeat: 0,
            blocks: 0,
            swaps: 0,
            live_seen: 0,
            config_format: 0,
            meters: None,
            live: Vec::new(),
        }
    }
}

/// One endpoint the tray manages (it has our APO registered).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    /// The Windows default playback device.
    pub is_default: bool,
    /// The endpoint has a config file of its own; otherwise it follows `config.json`.
    pub own_config: bool,
    /// The preset the last `preset_apply` put in its file, while the file still means it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The preset an application rule has put on this endpoint right now (D-61).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicesResult {
    pub devices: Vec<DeviceEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceResetResult {
    pub id: String,
    /// `false` when the endpoint had no file of its own before the reset.
    pub replaced: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub endpoints: Vec<EndpointStatus>,
}

/// The spectrum of the whole chain, before and after (D-83). Asking for it is also what tells
/// the engine to compute it, so a client polls it only while it shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectrumResult {
    /// 0: the engine has no spectrum (an older audio engine, or none running); no bands then.
    pub version: u32,
    /// Counts up each time the engine computes new bands; equal values mean the same picture.
    pub sequence: u32,
    pub low_hz: f32,
    pub bands_per_octave: u32,
    /// Level of each band in dBFS (amplitude of a sine in the band), before the chain.
    pub input_db: Vec<f32>,
    /// The same after the chain.
    pub output_db: Vec<f32>,
}

/// What the chain costs, as the engine measured it over the last half second (D-85). Asking for
/// it is also what tells the engine to measure, so a client polls it only while it shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostResult {
    /// 0: the engine cannot say what the chain costs (an older audio engine); nothing else is set.
    pub version: u32,
    /// Counts up each time the engine writes new figures.
    pub sequence: u32,
    /// The whole chain's share of one core, in parts per million (1_000_000 is a full core).
    pub total_ppm: u32,
    /// The longest block, in microseconds.
    pub worst_us: u32,
    /// How long a block of audio lasts, in microseconds: what one block may take at most.
    pub block_us: u32,
    /// The latency the chain adds, in frames.
    pub latency_frames: u32,
    /// One entry for each effect the engine runs, in order.
    pub stages: Vec<StageCostEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCostEntry {
    /// The node of the config this effect comes from; `None` for one the engine added (the
    /// automatic headroom).
    pub node: Option<u32>,
    pub ppm: u32,
    pub latency_frames: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamsResult {
    /// Every path `set` accepts for the current config, sorted.
    pub params: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetParams {
    pub path: String,
    pub value: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetResult {
    pub path: String,
    pub value: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearResult {
    /// The shared block's generation after the clear.
    pub generation: u32,
}

/// One file of the presets folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetEntry {
    pub name: String,
    /// `false` when the file does not parse as a config; `error` says why.
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The last preset applied, and `config.json` still means the same as it.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetsResult {
    pub presets: Vec<PresetEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetParams {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetApplied {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveParams {
    /// A new preset's name; without it the config file is written.
    #[serde(default)]
    pub name: Option<String>,
    /// Overwrite a preset of that name.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveTarget {
    Config,
    Preset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveResult {
    pub target: SaveTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// How many live values were laid over the config before it was written.
    pub values: u32,
}

/// What `config_get` answers: the chain the engine plays, for the interface to edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigGetResult {
    /// Names the file text this config was read from; `config_set` must send it back (D-75).
    pub revision: String,
    /// The endpoint has a config file of its own; otherwise it follows `config.json`.
    pub own_config: bool,
    /// The config as the engine hears it: the file with the live values laid over it. The
    /// format is the engine's (`sfx_engine::Config`), opaque to this crate.
    pub config: Value,
    /// How many live values were laid over the file's values.
    pub live_values: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigSetParams {
    /// The `revision` of the `config_get` the new config started from, or [`REVISION_NONE`]
    /// when the endpoint had no config at all.
    pub revision: String,
    pub config: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigSetResult {
    /// The revision of the file just written.
    pub revision: String,
    /// Things the engine will not do exactly as written (values limited, options without effect).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// What `effect_types` answers: the effects the engine can build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectTypesResult {
    /// A list of `sfx_engine::EffectType`, opaque to this crate.
    pub effect_types: Value,
}

/// The revision of "no config file at all".
pub const REVISION_NONE: &str = "none";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn the_greeting_names_the_app_and_the_protocol_version() {
        let line = serde_json::to_string(&Hello::new()).unwrap();
        assert_eq!(
            parse(&line),
            json!({"event": "hello", "app": "sfx-tray", "protocol_version": PROTOCOL_VERSION})
        );
    }

    #[test]
    fn config_messages_round_trip_and_keep_the_config_as_it_is() {
        let result = ConfigGetResult {
            revision: "00ff".into(),
            own_config: true,
            config: json!({"version": 1, "chain": []}),
            live_values: 2,
        };
        let line = serde_json::to_string(&result).unwrap();
        assert_eq!(
            serde_json::from_str::<ConfigGetResult>(&line).unwrap(),
            result
        );

        let params: ConfigSetParams =
            serde_json::from_value(json!({"revision": "none", "config": {"version": 1}})).unwrap();
        assert_eq!(params.revision, REVISION_NONE);
        let done: ConfigSetResult = serde_json::from_value(json!({"revision": "ab"})).unwrap();
        assert!(done.warnings.is_empty());
    }

    #[test]
    fn a_request_without_params_is_accepted() {
        let request: Request = serde_json::from_str(r#"{"id":3,"method":"status"}"#).unwrap();
        assert_eq!(request.id, 3);
        assert_eq!(request.method, "status");
        assert_eq!(request.params, Value::Null);
    }

    #[test]
    fn a_request_may_name_an_endpoint_and_leaves_it_out_when_it_does_not() {
        let request: Request =
            serde_json::from_str(r#"{"id":3,"method":"status","endpoint":"c9e8"}"#).unwrap();
        assert_eq!(request.endpoint.as_deref(), Some("c9e8"));
        let plain = serde_json::to_value(Request::new(1, "status", Value::Null)).unwrap();
        assert!(plain.get("endpoint").is_none());
        let named = Request::new(1, "set", Value::Null).for_endpoint(Some("abc"));
        assert_eq!(serde_json::to_value(&named).unwrap()["endpoint"], "abc");
    }

    #[test]
    fn a_request_without_an_id_is_refused() {
        assert!(serde_json::from_str::<Request>(r#"{"method":"status"}"#).is_err());
    }

    #[test]
    fn a_success_carries_the_id_and_no_error_field() {
        let line = serde_json::to_string(&Response::success(7, &json!({"a": 1}))).unwrap();
        assert_eq!(
            parse(&line),
            json!({"id": 7, "ok": true, "result": {"a": 1}})
        );
    }

    #[test]
    fn a_failure_carries_a_code_and_a_message_and_no_result_field() {
        let response = Response::failure(Some(7), code::UNKNOWN_PARAMETER, "no such parameter");
        let line = serde_json::to_string(&response).unwrap();
        assert_eq!(
            parse(&line),
            json!({"id": 7, "ok": false, "error": {"code": "unknown_parameter", "message": "no such parameter"}})
        );
    }

    #[test]
    fn a_failure_to_read_the_request_has_a_null_id() {
        let line = serde_json::to_string(&Response::failure(None, code::BAD_REQUEST, "x")).unwrap();
        assert_eq!(parse(&line)["id"], Value::Null);
    }

    #[test]
    fn engine_states_are_written_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&EngineState::NotRunning).unwrap(),
            r#""not_running""#
        );
        assert_eq!(
            serde_json::to_string(&EngineState::Active).unwrap(),
            r#""active""#
        );
    }

    #[test]
    fn a_status_result_survives_a_round_trip() {
        let status = StatusResult {
            endpoints: vec![EndpointStatus {
                id: "default".into(),
                name: Some("Headphones".into()),
                engine: EngineState::Active,
                sample_rate: 48_000,
                channels: 2,
                heartbeat: 10,
                blocks: 1234,
                swaps: 1,
                live_seen: 2,
                config_format: 2,
                meters: Some(Meters {
                    in_peak: vec![0.5, 0.4],
                    in_rms: vec![0.1, 0.1],
                    out_peak: vec![0.6, 0.5],
                    out_rms: vec![0.2, 0.2],
                }),
                live: vec![LiveValue {
                    key: 42,
                    path: Some("pre.gain_db".into()),
                    value: -3.0,
                }],
            }],
        };
        let text = serde_json::to_string(&status).unwrap();
        assert_eq!(serde_json::from_str::<StatusResult>(&text).unwrap(), status);
    }

    #[test]
    fn an_older_tray_answer_without_a_format_reads_as_zero() {
        let old = r#"{ "id": "default", "engine": "active", "sample_rate": 48000, "channels": 2,
            "heartbeat": 1, "blocks": 2, "swaps": 0, "live_seen": 0 }"#;
        let endpoint: EndpointStatus = serde_json::from_str(old).unwrap();
        assert_eq!(endpoint.config_format, 0);
    }

    #[test]
    fn a_stopped_engine_has_no_meters_in_the_json() {
        let endpoint = EndpointStatus::not_running("default");
        let value = serde_json::to_value(&endpoint).unwrap();
        assert_eq!(value["engine"], "not_running");
        assert!(value.get("meters").is_none());
    }

    #[test]
    fn a_device_without_a_preset_has_no_preset_field() {
        let device = DeviceEntry {
            id: "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into(),
            name: "HyperX Cloud 2".into(),
            is_default: true,
            own_config: false,
            preset: None,
            rule: None,
        };
        let value = serde_json::to_value(&device).unwrap();
        assert!(value.get("preset").is_none());
        assert!(value.get("rule").is_none());
        assert_eq!(value["is_default"], true);
        let text = serde_json::to_string(&device).unwrap();
        assert_eq!(serde_json::from_str::<DeviceEntry>(&text).unwrap(), device);
    }

    #[test]
    fn a_good_preset_has_no_error_field_and_a_bad_one_has_the_reason() {
        let good = PresetEntry {
            name: "Flat".into(),
            ok: true,
            error: None,
            current: true,
        };
        assert_eq!(
            serde_json::to_value(&good).unwrap(),
            json!({"name": "Flat", "ok": true, "current": true})
        );
        let bad = PresetEntry {
            name: "Broken".into(),
            ok: false,
            error: Some("not json".into()),
            current: false,
        };
        let text = serde_json::to_string(&bad).unwrap();
        assert_eq!(serde_json::from_str::<PresetEntry>(&text).unwrap(), bad);
    }

    #[test]
    fn save_params_can_be_empty_and_mean_the_config_without_force() {
        let params: SaveParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(params.name, None);
        assert!(!params.force);
        let params: SaveParams =
            serde_json::from_value(json!({"name": "Mine", "force": true})).unwrap();
        assert_eq!(params.name.as_deref(), Some("Mine"));
        assert!(params.force);
        // Null params (what the client sends for "no params") are the same as none.
        assert!(serde_json::from_value::<SaveParams>(Value::Null).is_err());
    }

    #[test]
    fn a_save_result_names_what_was_written() {
        let result = SaveResult {
            target: SaveTarget::Preset,
            name: Some("Mine".into()),
            values: 2,
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({"target": "preset", "name": "Mine", "values": 2})
        );
        let config = SaveResult {
            target: SaveTarget::Config,
            name: None,
            values: 0,
        };
        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            json!({"target": "config", "values": 0})
        );
    }

    #[test]
    fn set_params_need_a_path_and_a_finite_looking_number() {
        let params: SetParams =
            serde_json::from_value(json!({"path": "pre.gain_db", "value": -6})).unwrap();
        assert_eq!(params.path, "pre.gain_db");
        assert_eq!(params.value, -6.0);
        assert!(serde_json::from_value::<SetParams>(json!({"path": "x"})).is_err());
    }
}
