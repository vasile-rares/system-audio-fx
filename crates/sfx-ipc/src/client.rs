//! A blocking client for the tray's pipe. Used by `sfx-ctl` and by the tests; the GUI talks to
//! the tray in-process and does not need it.
//!
//! A named pipe opens like a file, so this is plain `std::fs` and `std::io`: no async needed
//! on this side, one request at a time.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

use crate::protocol::{
    ClearResult, ConfigGetResult, ConfigSetParams, ConfigSetResult, CostResult, DeviceResetResult,
    DevicesResult, EffectTypesResult, Hello, MAX_LINE_BYTES, PROTOCOL_VERSION, ParamsResult,
    PresetApplied, PresetParams, PresetsResult, Request, Response, SaveParams, SaveResult,
    SetParams, SetResult, SpectrumResult, StatusResult, method,
};

/// Windows says this when every instance of the pipe is serving someone; the server makes a new
/// instance within microseconds, so waiting a little is enough.
const ERROR_PIPE_BUSY: i32 = 231;
const BUSY_PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("the tray is not running (no pipe {0})")]
    NotRunning(String),
    #[error("pipe error: {0}")]
    Io(#[from] io::Error),
    #[error("the tray sent something unexpected: {0}")]
    Protocol(String),
    #[error("the tray speaks protocol {server}, this client speaks {client}")]
    VersionMismatch { server: u32, client: u32 },
    #[error("{code}: {message}")]
    Remote { code: String, message: String },
}

#[derive(Debug)]
pub struct PipeClient {
    reader: BufReader<File>,
    next_id: u64,
    server_version: u32,
    /// The endpoint every request names; none lets the tray choose (D-60).
    endpoint: Option<String>,
}

impl PipeClient {
    /// Connects and reads the greeting.
    pub fn connect(pipe: &str) -> Result<Self, ClientError> {
        let file = open_pipe(pipe)?;
        let mut client = Self {
            reader: BufReader::new(file),
            next_id: 1,
            server_version: 0,
            endpoint: None,
        };
        let line = client
            .read_line()?
            .ok_or_else(|| ClientError::Protocol("closed before the greeting".into()))?;
        let hello: Hello = serde_json::from_str(&line)
            .map_err(|e| ClientError::Protocol(format!("bad greeting: {e}")))?;
        if hello.event != "hello" {
            return Err(ClientError::Protocol(format!(
                "expected a hello, got {:?}",
                hello.event
            )));
        }
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::VersionMismatch {
                server: hello.protocol_version,
                client: PROTOCOL_VERSION,
            });
        }
        client.server_version = hello.protocol_version;
        Ok(client)
    }

    pub fn server_protocol_version(&self) -> u32 {
        self.server_version
    }

    /// Makes every later request name this endpoint (a GUID); `None` leaves the choice to the
    /// tray.
    #[must_use]
    pub fn with_endpoint(mut self, endpoint: Option<&str>) -> Self {
        self.endpoint = endpoint.map(str::to_string);
        self
    }

    /// Sends one request and waits for its answer. Lines that are not an answer to it (server
    /// events) are skipped.
    pub fn call<R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: &impl Serialize,
    ) -> Result<R, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = Request::new(
            id,
            method,
            serde_json::to_value(params).map_err(|e| ClientError::Protocol(e.to_string()))?,
        )
        .for_endpoint(self.endpoint.as_deref());
        let mut line =
            serde_json::to_string(&request).map_err(|e| ClientError::Protocol(e.to_string()))?;
        line.push('\n');
        let writer = self.reader.get_mut();
        writer.write_all(line.as_bytes())?;
        writer.flush()?;

        loop {
            let text = self
                .read_line()?
                .ok_or_else(|| ClientError::Protocol("the tray closed the connection".into()))?;
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| ClientError::Protocol(format!("bad line: {e}")))?;
            if value.get("event").is_some() {
                continue;
            }
            let response: Response = serde_json::from_value(value)
                .map_err(|e| ClientError::Protocol(format!("bad answer: {e}")))?;
            // An answer with no id is the tray saying it could not even read our request.
            if response.id.is_some() && response.id != Some(id) {
                continue;
            }
            return into_result(response);
        }
    }

    pub fn status(&mut self) -> Result<StatusResult, ClientError> {
        self.call(method::STATUS, &Value::Null)
    }

    pub fn cost(&mut self) -> Result<CostResult, ClientError> {
        self.call(method::COST, &Value::Null)
    }

    pub fn spectrum(&mut self) -> Result<SpectrumResult, ClientError> {
        self.call(method::SPECTRUM, &Value::Null)
    }

    pub fn params(&mut self) -> Result<ParamsResult, ClientError> {
        self.call(method::PARAMS, &Value::Null)
    }

    pub fn set(&mut self, path: &str, value: f32) -> Result<SetResult, ClientError> {
        self.call(
            method::SET,
            &SetParams {
                path: path.into(),
                value,
            },
        )
    }

    pub fn clear(&mut self) -> Result<ClearResult, ClientError> {
        self.call(method::CLEAR, &Value::Null)
    }

    pub fn presets(&mut self) -> Result<PresetsResult, ClientError> {
        self.call(method::PRESETS, &Value::Null)
    }

    pub fn preset_apply(&mut self, name: &str) -> Result<PresetApplied, ClientError> {
        self.call(method::PRESET_APPLY, &PresetParams { name: name.into() })
    }

    /// The endpoints the tray manages.
    pub fn devices(&mut self) -> Result<DevicesResult, ClientError> {
        self.call(method::DEVICES, &Value::Null)
    }

    /// Deletes the endpoint's own config file, so it follows `config.json` again.
    pub fn device_reset(&mut self) -> Result<DeviceResetResult, ClientError> {
        self.call(method::DEVICE_RESET, &Value::Null)
    }

    /// The chain the engine plays and the revision to send back to `config_set` (D-75).
    pub fn config_get(&mut self) -> Result<ConfigGetResult, ClientError> {
        self.call(method::CONFIG_GET, &Value::Null)
    }

    /// Replaces the whole chain, if the file is still at `revision`; otherwise the tray answers
    /// `config_changed`.
    pub fn config_set(
        &mut self,
        revision: &str,
        config: &Value,
    ) -> Result<ConfigSetResult, ClientError> {
        self.call(
            method::CONFIG_SET,
            &ConfigSetParams {
                revision: revision.to_string(),
                config: config.clone(),
            },
        )
    }

    /// The effects the engine can build, as a list of `sfx_engine::EffectType`.
    pub fn effect_types(&mut self) -> Result<EffectTypesResult, ClientError> {
        self.call(method::EFFECT_TYPES, &Value::Null)
    }

    /// Without a name the config file is written; with one, a new preset.
    pub fn save(&mut self, name: Option<&str>, force: bool) -> Result<SaveResult, ClientError> {
        self.call(
            method::SAVE,
            &SaveParams {
                name: name.map(str::to_string),
                force,
            },
        )
    }

    fn read_line(&mut self) -> Result<Option<String>, ClientError> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_LINE_BYTES {
            return Err(ClientError::Protocol("a line is too long".into()));
        }
        Ok(Some(line))
    }
}

fn into_result<R: DeserializeOwned>(response: Response) -> Result<R, ClientError> {
    if !response.ok {
        let error = response
            .error
            .ok_or_else(|| ClientError::Protocol("a failure without an error".into()))?;
        return Err(ClientError::Remote {
            code: error.code,
            message: error.message,
        });
    }
    let result = response.result.unwrap_or(Value::Null);
    serde_json::from_value(result).map_err(|e| ClientError::Protocol(format!("bad result: {e}")))
}

fn open_pipe(pipe: &str) -> Result<File, ClientError> {
    let started = Instant::now();
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe) {
            Ok(file) => return Ok(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(ClientError::NotRunning(pipe.into()));
            }
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    && started.elapsed() < BUSY_PATIENCE =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
}
