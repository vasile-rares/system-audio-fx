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
    pub engine: EngineState,
    pub sample_rate: u32,
    pub channels: u32,
    pub heartbeat: u32,
    pub blocks: u64,
    pub swaps: u32,
    pub live_seen: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meters: Option<Meters>,
    #[serde(default)]
    pub live: Vec<LiveValue>,
}

impl EndpointStatus {
    pub fn not_running(id: &str) -> Self {
        Self {
            id: id.into(),
            engine: EngineState::NotRunning,
            sample_rate: 0,
            channels: 0,
            heartbeat: 0,
            blocks: 0,
            swaps: 0,
            live_seen: 0,
            meters: None,
            live: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub endpoints: Vec<EndpointStatus>,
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
    fn a_request_without_params_is_accepted() {
        let request: Request = serde_json::from_str(r#"{"id":3,"method":"status"}"#).unwrap();
        assert_eq!(request.id, 3);
        assert_eq!(request.method, "status");
        assert_eq!(request.params, Value::Null);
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
                engine: EngineState::Active,
                sample_rate: 48_000,
                channels: 2,
                heartbeat: 10,
                blocks: 1234,
                swaps: 1,
                live_seen: 2,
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
    fn a_stopped_engine_has_no_meters_in_the_json() {
        let endpoint = EndpointStatus::not_running("default");
        let value = serde_json::to_value(&endpoint).unwrap();
        assert_eq!(value["engine"], "not_running");
        assert!(value.get("meters").is_none());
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
