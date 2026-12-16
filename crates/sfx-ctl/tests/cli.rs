//! The real `sfx-ctl` program against a real tray server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::time::Duration;

use sfx_ipc::SharedFile;
use sfx_ipc::layout::{MODE_ACTIVE, key_hash};
use sfx_ipc::protocol::StatusResult;
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};

const CONFIG: &str =
    r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "pre", "gain_db": -3 } ] }"#;

struct Setup {
    dir: PathBuf,
    pipe: String,
}

impl Setup {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir()
            .join("sfx-ctl-tests")
            .join(format!("{}-{name}", std::process::id()));
        fs::create_dir_all(dir.join("run")).unwrap();
        let locations = Locations::under(&dir);
        fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
        fs::write(&locations.config, CONFIG).unwrap();
        Self {
            dir,
            pipe: format!(r"\\.\pipe\sfx-ctl-test-{}-{name}", std::process::id()),
        }
    }

    fn start(&self) -> ServerHandle {
        let service =
            Service::new(Locations::under(&self.dir)).with_probe(Duration::from_millis(15));
        ServerHandle::spawn(&self.pipe, service).unwrap()
    }

    fn ctl(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_sfx-ctl"))
            .args(["--pipe", &self.pipe])
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn params_lists_the_live_paths() {
    let setup = Setup::new("params");
    let server = setup.start();
    let output = setup.ctl(&["params"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "pre.gain_db");
    server.stop();
}

#[test]
fn status_prints_text_and_status_json_prints_the_protocol_type() {
    let setup = Setup::new("status");
    let server = setup.start();

    let text = setup.ctl(&["status"]);
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(
        stdout(&text).contains("default: not running"),
        "{}",
        stdout(&text)
    );

    let json = setup.ctl(&["status", "--json"]);
    assert!(json.status.success(), "{}", stderr(&json));
    let status: StatusResult = serde_json::from_str(&stdout(&json)).unwrap();
    assert_eq!(status.endpoints[0].id, "default");
    server.stop();
}

#[test]
fn set_without_an_engine_fails_with_the_error_code() {
    let setup = Setup::new("set-fail");
    let server = setup.start();
    let output = setup.ctl(&["set", "pre.gain_db", "-6"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("engine_not_running"),
        "{}",
        stderr(&output)
    );
    server.stop();
}

#[test]
fn set_with_a_running_engine_changes_the_shared_value() {
    let setup = Setup::new("set-ok");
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

    let output = setup.ctl(&["set", "pre.gain_db", "-6.5"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("pre.gain_db = -6.5"),
        "{}",
        stdout(&output)
    );
    assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), Some(-6.5));

    let output = setup.ctl(&["clear"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(shared.block().live.get(key_hash("pre.gain_db")), None);

    stop.store(true, Relaxed);
    beating.join().unwrap();
    server.stop();
}

#[test]
fn without_a_tray_the_program_says_so_and_fails() {
    let setup = Setup::new("no-tray");
    let output = setup.ctl(&["status"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("tray is not running"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn presets_are_listed_applied_and_saved_from_the_command_line() {
    let setup = Setup::new("presets");
    let locations = Locations::under(&setup.dir);
    fs::create_dir_all(&locations.presets_dir).unwrap();
    let loud = r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "pre", "gain_db": 6 } ] }"#;
    fs::write(locations.presets_dir.join("Loud.json"), loud).unwrap();
    fs::write(locations.presets_dir.join("Broken.json"), "{ nope").unwrap();
    let server = setup.start();

    let list = setup.ctl(&["preset", "list"]);
    assert!(list.status.success(), "{}", stderr(&list));
    let text = stdout(&list);
    assert!(text.contains("  Loud"), "{text}");
    assert!(text.contains("! Broken"), "{text}");

    let apply = setup.ctl(&["preset", "apply", "Loud"]);
    assert!(apply.status.success(), "{}", stderr(&apply));
    assert_eq!(fs::read_to_string(&locations.config).unwrap(), loud);
    assert!(stdout(&setup.ctl(&["preset", "list"])).contains("* Loud"));

    let save = setup.ctl(&["save", "Mine"]);
    assert!(save.status.success(), "{}", stderr(&save));
    assert!(locations.presets_dir.join("Mine.json").exists());
    let again = setup.ctl(&["save", "Mine"]);
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("preset_exists"),
        "{}",
        stderr(&again)
    );
    assert!(setup.ctl(&["save", "Mine", "--force"]).status.success());
    assert!(setup.ctl(&["save"]).status.success());

    let missing = setup.ctl(&["preset", "apply", "Nothing"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("preset_not_found"),
        "{}",
        stderr(&missing)
    );
    server.stop();
}

#[test]
fn config_get_then_set_round_trips_and_a_stale_revision_fails() {
    let setup = Setup::new("config");
    let server = setup.start();

    let got = setup.ctl(&["config", "get"]);
    assert!(got.status.success(), "{}", stderr(&got));
    let text = stdout(&got);
    let revision = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("revision "))
        .unwrap()
        .to_string();
    assert!(text.contains("\"gain_db\": -3"), "{text}");

    let file = setup.dir.join("new.json");
    fs::write(
        &file,
        r#"{ "version": 1, "chain": [ { "type": "balance", "id": "bal", "balance": 0.5 } ] }"#,
    )
    .unwrap();
    let file = file.to_str().unwrap();
    let set = setup.ctl(&["config", "set", file, "--revision", &revision]);
    assert!(set.status.success(), "{}", stderr(&set));

    let stale = setup.ctl(&["config", "set", file, "--revision", &revision]);
    assert!(!stale.status.success());
    assert!(
        stderr(&stale).contains("config_changed"),
        "{}",
        stderr(&stale)
    );
    server.stop();
}

#[test]
fn effect_types_lists_the_three_effects() {
    let setup = Setup::new("types");
    let server = setup.start();
    let output = setup.ctl(&["effect-types"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    for kind in ["preamp", "eq", "balance", "band peaking", "gain_db -60..24"] {
        assert!(text.contains(kind), "{kind} missing in {text}");
    }
    server.stop();
}
