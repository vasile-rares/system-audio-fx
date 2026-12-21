//! The real server on a real named pipe, talked to by the real blocking client.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::time::Duration;

use serde_json::{Value, json};
use sfx_ipc::SharedFile;
use sfx_ipc::client::{ClientError, PipeClient};
use sfx_ipc::layout::{MODE_ACTIVE, key_hash};
use sfx_ipc::protocol::{EngineState, PROTOCOL_VERSION, code};
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};

const CONFIG: &str = r#"{ "version": 1, "chain": [
    { "type": "preamp", "id": "pre", "gain_db": -3 } ] }"#;

struct Setup {
    dir: PathBuf,
    pipe: String,
}

impl Setup {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir()
            .join("sfx-tray-pipe-tests")
            .join(format!("{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("run")).unwrap();
        let locations = Locations::under(&dir);
        fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
        fs::write(&locations.config, CONFIG).unwrap();
        let pipe = format!(r"\\.\pipe\sfx-test-{}-{name}", std::process::id());
        Self { dir, pipe }
    }

    fn service(&self) -> Service {
        Service::new(Locations::under(&self.dir)).with_probe(Duration::from_millis(15))
    }

    fn start(&self) -> ServerHandle {
        ServerHandle::spawn(&self.pipe, self.service()).unwrap()
    }

    fn client(&self) -> PipeClient {
        PipeClient::connect(&self.pipe).unwrap()
    }

    fn raw(&self) -> (BufReader<File>, String) {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.pipe)
            .unwrap();
        let mut reader = BufReader::new(file);
        let mut hello = String::new();
        reader.read_line(&mut hello).unwrap();
        (reader, hello)
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_client_gets_the_greeting_and_a_status_answer() {
    let setup = Setup::new("status");
    let server = setup.start();
    let mut client = setup.client();
    assert_eq!(client.server_protocol_version(), PROTOCOL_VERSION);

    let status = client.status().unwrap();
    assert_eq!(status.endpoints[0].engine, EngineState::NotRunning);
    server.stop();
}

#[test]
fn params_and_a_failing_set_come_back_as_typed_answers() {
    let setup = Setup::new("params");
    let server = setup.start();
    let mut client = setup.client();

    assert_eq!(client.params().unwrap().params, ["pre.gain_db"]);
    let error = client.set("pre.gain_db", -6.0).unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote { code: c, .. } if c == code::ENGINE_NOT_RUNNING),
        "{error}"
    );
    server.stop();
}

#[test]
fn set_through_the_pipe_reaches_the_shared_file() {
    let setup = Setup::new("set");
    let server = setup.start();
    let path = setup.dir.join("run").join("default.bin");
    let shared = SharedFile::open_or_create(&path).unwrap();
    shared.block().status.mode.store(MODE_ACTIVE, Release);
    let stop = Arc::new(AtomicBool::new(false));
    let beating = {
        let (stop, path) = (Arc::clone(&stop), path.clone());
        std::thread::spawn(move || {
            let shared = SharedFile::open_existing(&path).unwrap();
            while !stop.load(Relaxed) {
                shared.block().status.heartbeat.fetch_add(1, Release);
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let mut client = setup.client();
    let result = client.set("pre.gain_db", -6.5).unwrap();
    assert_eq!((result.path.as_str(), result.value), ("pre.gain_db", -6.5));
    assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), Some(-6.5));
    let status = client.status().unwrap();
    assert_eq!(status.endpoints[0].engine, EngineState::Active);

    stop.store(true, Relaxed);
    beating.join().unwrap();
    server.stop();
}

#[test]
fn several_clients_can_be_connected_at_once() {
    let setup = Setup::new("many");
    let server = setup.start();
    let mut clients: Vec<PipeClient> = (0..4).map(|_| setup.client()).collect();
    for client in &mut clients {
        assert_eq!(client.params().unwrap().params, ["pre.gain_db"]);
    }
    server.stop();
}

#[test]
fn a_second_server_on_the_same_pipe_is_refused() {
    let setup = Setup::new("twice");
    let first = setup.start();
    let error = ServerHandle::spawn(&setup.pipe, setup.service()).unwrap_err();
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::AddrInUse
        ),
        "{error:?}"
    );
    // The first one is not disturbed.
    assert!(setup.client().params().is_ok());
    first.stop();
}

#[test]
fn a_broken_line_gets_an_error_and_the_connection_stays_usable() {
    let setup = Setup::new("broken");
    let server = setup.start();
    let (mut reader, hello) = setup.raw();
    assert!(hello.contains(r#""event":"hello""#), "{hello}");

    reader.get_mut().write_all(b"this is not json\n").unwrap();
    let mut answer = String::new();
    reader.read_line(&mut answer).unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["id"], Value::Null);
    assert_eq!(answer["error"]["code"], code::BAD_REQUEST);

    reader
        .get_mut()
        .write_all(b"{\"id\":5,\"method\":\"dance\"}\n")
        .unwrap();
    let mut answer = String::new();
    reader.read_line(&mut answer).unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["id"], 5);
    assert_eq!(answer["error"]["code"], code::UNKNOWN_METHOD);
    server.stop();
}

#[test]
fn a_line_that_is_too_long_ends_the_connection() {
    let setup = Setup::new("long");
    let server = setup.start();
    let (mut reader, _) = setup.raw();

    let mut line = vec![b'x'; sfx_ipc::protocol::MAX_LINE_BYTES + 10];
    line.push(b'\n');
    // The server may close while we are still writing; that is the expected outcome too.
    let _ = reader.get_mut().write_all(&line);
    let mut answer = String::new();
    let read = reader.read_line(&mut answer);
    if let Ok(n) = read
        && n > 0
    {
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], code::BAD_REQUEST);
    }
    // Then the connection is closed: end of file or an error, never another answer.
    let mut rest = String::new();
    assert!(matches!(reader.read_line(&mut rest), Ok(0) | Err(_)));
    // And the server still serves others.
    assert!(setup.client().params().is_ok());
    server.stop();
}

#[test]
fn an_unknown_method_reaches_the_client_as_a_remote_error() {
    let setup = Setup::new("unknown");
    let server = setup.start();
    let mut client = setup.client();
    let error = client.call::<Value>("dance", &json!({})).unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote { code: c, .. } if c == code::UNKNOWN_METHOD),
        "{error}"
    );
    // The connection works after an error.
    assert!(client.params().is_ok());
    server.stop();
}

#[test]
fn connecting_to_a_pipe_nobody_listens_on_says_the_tray_is_not_running() {
    let setup = Setup::new("nobody");
    let error = PipeClient::connect(&setup.pipe).unwrap_err();
    assert!(matches!(error, ClientError::NotRunning(_)), "{error}");
}

#[test]
fn stopping_the_server_closes_the_pipe() {
    let setup = Setup::new("stop");
    let server = setup.start();
    let mut client = setup.client();
    assert!(client.params().is_ok());
    server.stop();

    assert!(matches!(
        PipeClient::connect(&setup.pipe),
        Err(ClientError::NotRunning(_))
    ));
    // The connection that was open is gone too.
    assert!(client.params().is_err());
}

#[test]
fn presets_can_be_listed_applied_and_saved_through_the_pipe() {
    let setup = Setup::new("presets");
    let locations = Locations::under(&setup.dir);
    fs::create_dir_all(&locations.presets_dir).unwrap();
    let loud = r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "pre", "gain_db": 6 } ] }"#;
    fs::write(locations.presets_dir.join("Loud.json"), loud).unwrap();
    let server = setup.start();
    let mut client = setup.client();

    let names: Vec<String> = client
        .presets()
        .unwrap()
        .presets
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["Loud"]);

    assert_eq!(client.preset_apply("Loud").unwrap().name, "Loud");
    assert_eq!(fs::read_to_string(&locations.config).unwrap(), loud);
    assert!(client.presets().unwrap().presets[0].current);

    let saved = client.save(Some("Mine"), false).unwrap();
    assert_eq!(saved.name.as_deref(), Some("Mine"));
    assert!(locations.presets_dir.join("Mine.json").exists());
    let error = client.save(Some("Mine"), false).unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote { code: c, .. } if c == code::PRESET_EXISTS),
        "{error}"
    );
    assert!(client.save(Some("Mine"), true).is_ok());
    assert!(client.save(None, false).is_ok());
    server.stop();
}

const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

#[test]
fn a_client_can_list_the_devices_and_name_one_over_the_pipe() {
    use sfx_tray::devices::{Device, FixedDevices};

    let setup = Setup::new("devices");
    let devices = FixedDevices {
        devices: vec![
            Device {
                id: HYPERX.into(),
                name: "HyperX Cloud 2".into(),
            },
            Device {
                id: MONITOR.into(),
                name: "VG248".into(),
            },
        ],
        default: Some(MONITOR.into()),
    };
    let server =
        ServerHandle::spawn(&setup.pipe, setup.service().with_devices(Arc::new(devices))).unwrap();

    let list = setup.client().devices().unwrap().devices;
    assert_eq!(list.len(), 2);
    assert!(list[1].is_default && !list[0].is_default);

    let status = setup.client().status().unwrap();
    assert_eq!(status.endpoints.len(), 2, "no name: every managed endpoint");

    let mut named = setup.client().with_endpoint(Some(HYPERX));
    assert_eq!(named.status().unwrap().endpoints[0].id, HYPERX);
    assert!(!named.device_reset().unwrap().replaced);

    let mut wrong = setup
        .client()
        .with_endpoint(Some("11111111-2222-3333-4444-555555555555"));
    let error = wrong.status().unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote { code: c, .. } if c == code::UNKNOWN_ENDPOINT),
        "{error}"
    );
    server.stop();
}

#[test]
fn the_interface_can_read_edit_and_write_the_chain_through_the_pipe() {
    let setup = Setup::new("config");
    let server = setup.start();
    let mut client = setup.client();

    let types: Vec<sfx_engine::EffectType> =
        serde_json::from_value(client.effect_types().unwrap().effect_types).unwrap();
    assert_eq!(types.len(), 3);

    let got = client.config_get().unwrap();
    let mut config = got.config.clone();
    config["chain"][0]["gain_db"] = json!(-8.0);
    config["chain"]
        .as_array_mut()
        .unwrap()
        .push(types[2].default_node.clone());

    let done = client.config_set(&got.revision, &config).unwrap();
    assert_ne!(done.revision, got.revision);
    let again = client.config_get().unwrap();
    assert_eq!(again.revision, done.revision);
    assert_eq!(again.config["chain"][0]["gain_db"], -8.0);
    assert_eq!(again.config["chain"][1]["type"], "balance");

    // A second editor that still holds the first revision is told to read again.
    let error = client.config_set(&got.revision, &config).unwrap_err();
    assert!(
        matches!(&error, ClientError::Remote { code: c, .. } if c == code::CONFIG_CHANGED),
        "{error}"
    );
    server.stop();
}
