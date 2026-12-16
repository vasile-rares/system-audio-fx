//! The link thread against a real tray server on a real named pipe.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    COST_REQUEST_WORD, COST_VERSION_WORD, MODE_ACTIVE, SPECTRUM_REQUEST_WORD,
    SPECTRUM_VERSION_WORD, key_hash,
};
use sfx_ipc::protocol::{REVISION_NONE, code};
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};
use sfx_ui::catalog::Catalog;
use sfx_ui::chain::Chain;
use sfx_ui::link::{Command, Event, Link, Snapshot};

const CONFIG: &str = r#"{ "version": 1, "chain": [
    { "type": "preamp", "id": "pre", "gain_db": -3 } ] }"#;
const WAIT: Duration = Duration::from_secs(5);

struct Setup {
    dir: PathBuf,
    pipe: String,
}

impl Setup {
    fn new(name: &str, config: Option<&str>) -> Self {
        let dir = std::env::temp_dir()
            .join("sfx-ui-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("run")).unwrap();
        let locations = Locations::under(&dir);
        fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
        if let Some(text) = config {
            fs::write(&locations.config, text).unwrap();
        }
        Self {
            dir,
            pipe: format!(r"\\.\pipe\sfx-ui-test-{}-{name}", std::process::id()),
        }
    }

    fn start(&self) -> ServerHandle {
        let service =
            Service::new(Locations::under(&self.dir)).with_probe(Duration::from_millis(15));
        ServerHandle::spawn(&self.pipe, service).unwrap()
    }

    fn config_path(&self) -> PathBuf {
        Locations::under(&self.dir).config
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Waits for an event that `pick` likes, dropping the others (meters arrive all the time).
fn wait_for<T>(link: &Link, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    let end = Instant::now() + WAIT;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Some(found) = link.next_event(left).and_then(&mut pick) {
            return found;
        }
    }
    panic!("the event did not come in {WAIT:?}");
}

fn loaded(link: &Link) -> Snapshot {
    wait_for(link, |event| match event {
        Event::Loaded(snapshot) => Some(*snapshot),
        _ => None,
    })
}

#[test]
fn it_connects_loads_everything_and_keeps_the_meters_coming() {
    let setup = Setup::new("load", Some(CONFIG));
    let server = setup.start();
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    let link = Link::spawn(&setup.pipe, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let snapshot = loaded(&link);
    let got = snapshot.config.expect("a config");
    assert_eq!(got.config["chain"][0]["id"], "pre");
    let catalog = Catalog::from_value(snapshot.effect_types).unwrap();
    assert_eq!(catalog.types().len(), 3);
    assert!(Chain::from_result(&got).is_ok());

    wait_for(&link, |event| {
        matches!(event, Event::Status(_)).then_some(())
    });
    assert!(woken.load(SeqCst) >= 2, "every event wakes the window");
    drop(link);
    server.stop();
}

#[test]
fn a_chain_is_pushed_and_a_stale_push_is_refused() {
    let setup = Setup::new("push", Some(CONFIG));
    let server = setup.start();
    let link = Link::spawn(&setup.pipe, || {});
    let snapshot = loaded(&link);
    let got = snapshot.config.unwrap();

    let catalog = Catalog::builtin();
    let mut chain = Chain::from_result(&got).unwrap();
    chain
        .add_effect(catalog.effect("balance").unwrap(), 9)
        .unwrap();
    let push = || Command::Push {
        revision: got.revision.clone(),
        config: chain.to_value(),
    };

    link.send(push());
    let done = wait_for(&link, |event| match event {
        Event::Pushed(done) => Some(done),
        _ => None,
    });
    assert_ne!(done.revision, got.revision);
    let on_disk = fs::read_to_string(setup.config_path()).unwrap();
    assert!(on_disk.contains("balance"), "{on_disk}");

    // The same revision again: someone (this very window) already moved the file on.
    link.send(push());
    let refused = wait_for(&link, |event| match event {
        Event::Refused { code, what, .. } => Some((code, what)),
        _ => None,
    });
    assert_eq!(refused, (code::CONFIG_CHANGED.to_string(), "config_set"));
    drop(link);
    server.stop();
}

#[test]
fn a_change_made_by_someone_else_is_noticed_but_not_our_own_push() {
    let setup = Setup::new("changed", Some(CONFIG));
    let server = setup.start();
    let link = Link::spawn(&setup.pipe, || {});
    let got = loaded(&link).config.unwrap();

    link.send(Command::Push {
        revision: got.revision.clone(),
        config: serde_json::from_str::<Value>(CONFIG).unwrap(),
    });
    wait_for(&link, |event| {
        matches!(event, Event::Pushed(_)).then_some(())
    });

    fs::write(
        setup.config_path(),
        r#"{ "version": 1, "chain": [ { "type": "balance", "id": "b", "balance": 0.5 } ] }"#,
    )
    .unwrap();
    let changed = wait_for(&link, |event| match event {
        Event::Changed(got) => Some(got),
        _ => None,
    });
    assert_eq!(changed.config["chain"][0]["type"], "balance");
    drop(link);
    server.stop();
}

#[test]
fn live_values_are_refused_once_without_an_engine() {
    let setup = Setup::new("nolive", Some(CONFIG));
    let server = setup.start();
    let link = Link::spawn(&setup.pipe, || {});
    loaded(&link);

    for value in [-1.0, -2.0, -3.0] {
        link.send(Command::Live {
            path: "pre.gain_db".into(),
            value,
        });
    }
    let refused = wait_for(&link, |event| match event {
        Event::Refused { code, .. } => Some(code),
        _ => None,
    });
    assert_eq!(refused, code::ENGINE_NOT_RUNNING);
    drop(link);
    server.stop();
}

#[test]
fn live_values_reach_the_engine_and_only_the_latest_of_a_burst_counts() {
    let setup = Setup::new("live", Some(CONFIG));
    let server = setup.start();
    let path = setup.dir.join("run").join("default.bin");
    let shared = SharedFile::open_or_create(&path).unwrap();
    shared.block().status.mode.store(MODE_ACTIVE, SeqCst);
    let stop = Arc::new(AtomicBool::new(false));
    let beating = {
        let (stop, path) = (Arc::clone(&stop), path.clone());
        std::thread::spawn(move || {
            let shared = SharedFile::open_existing(&path).unwrap();
            while !stop.load(Relaxed) {
                shared.block().status.heartbeat.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let link = Link::spawn(&setup.pipe, || {});
    loaded(&link);
    for step in 0..40 {
        link.send(Command::Live {
            path: "pre.gain_db".into(),
            value: -20.0 + step as f32,
        });
    }
    let end = Instant::now() + WAIT;
    let key = key_hash("pre.gain_db");
    while shared.block().live.get(key) != Some(19.0) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(shared.block().live.get(key), Some(19.0));

    stop.store(true, Relaxed);
    beating.join().unwrap();
    drop(link);
    server.stop();
}

#[test]
fn the_spectrum_is_asked_for_only_between_on_and_off() {
    let setup = Setup::new("spectrum", Some(CONFIG));
    let server = setup.start();
    let path = setup.dir.join("run").join("default.bin");
    let shared = SharedFile::open_or_create(&path).unwrap();
    shared.block().spectrum[SPECTRUM_VERSION_WORD].store(1, SeqCst);
    let requests = || shared.block().spectrum[SPECTRUM_REQUEST_WORD].load(SeqCst);

    let link = Link::spawn(&setup.pipe, || {});
    loaded(&link);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(requests(), 0, "nothing asks while the panel is off");

    link.send(Command::Spectrum(true));
    let result = wait_for(&link, |event| match event {
        Event::Spectrum(result) => Some(result),
        _ => None,
    });
    assert_eq!(result.version, 1);
    assert!(requests() >= 1);

    link.send(Command::Spectrum(false));
    std::thread::sleep(Duration::from_millis(300));
    let settled = requests();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(requests(), settled, "asking stopped");
    drop(link);
    server.stop();
}

#[test]
fn the_cost_is_asked_for_only_between_on_and_off() {
    let setup = Setup::new("cost", Some(CONFIG));
    let server = setup.start();
    let path = setup.dir.join("run").join("default.bin");
    let shared = SharedFile::open_or_create(&path).unwrap();
    shared.block().spectrum[COST_VERSION_WORD].store(1, SeqCst);
    let requests = || shared.block().spectrum[COST_REQUEST_WORD].load(SeqCst);

    let link = Link::spawn(&setup.pipe, || {});
    loaded(&link);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(requests(), 0, "nothing asks before it is switched on");

    link.send(Command::Cost(true));
    let result = wait_for(&link, |event| match event {
        Event::Cost(result) => Some(result),
        _ => None,
    });
    assert_eq!(result.version, 1);
    assert!(requests() >= 1);

    link.send(Command::Cost(false));
    std::thread::sleep(Duration::from_millis(300));
    let settled = requests();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(requests(), settled, "asking stopped");
    drop(link);
    server.stop();
}

#[test]
fn live_values_that_stop_moving_are_saved_into_the_config_file() {
    let setup = Setup::new("autosave", Some(CONFIG));
    let server = setup.start();
    let path = setup.dir.join("run").join("default.bin");
    let shared = SharedFile::open_or_create(&path).unwrap();
    shared.block().status.mode.store(MODE_ACTIVE, SeqCst);
    let stop = Arc::new(AtomicBool::new(false));
    let beating = {
        let (stop, path) = (Arc::clone(&stop), path.clone());
        std::thread::spawn(move || {
            let shared = SharedFile::open_existing(&path).unwrap();
            while !stop.load(Relaxed) {
                shared.block().status.heartbeat.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let link = Link::spawn(&setup.pipe, || {});
    let before = loaded(&link).config.unwrap().revision;
    link.send(Command::Live {
        path: "pre.gain_db".into(),
        value: -9.5,
    });
    let saved = wait_for(&link, |event| match event {
        Event::Saved(revision) => Some(revision),
        _ => None,
    });
    assert_ne!(saved, before);
    let on_disk = fs::read_to_string(setup.config_path()).unwrap();
    assert!(on_disk.contains("-9.5"), "{on_disk}");
    // Our own save is not "someone else changed it".
    let end = Instant::now() + Duration::from_millis(1_200);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Some(Event::Changed(_)) = link.next_event(left) {
            panic!("the window's own save was reported as a change by someone else");
        }
    }

    stop.store(true, Relaxed);
    beating.join().unwrap();
    drop(link);
    server.stop();
}

#[test]
fn without_a_config_the_window_is_told_so_and_can_start_one() {
    let setup = Setup::new("fresh", None);
    let server = setup.start();
    let link = Link::spawn(&setup.pipe, || {});
    let snapshot = loaded(&link);
    assert!(snapshot.config.is_none());

    let catalog = Catalog::builtin();
    let first = &catalog.effect("preamp").unwrap().default_node;
    link.send(Command::Push {
        revision: REVISION_NONE.into(),
        config: json!({"version": 1, "chain": [first]}),
    });
    wait_for(&link, |event| {
        matches!(event, Event::Pushed(_)).then_some(())
    });
    assert!(setup.config_path().is_file());
    drop(link);
    server.stop();
}

#[test]
fn it_waits_for_a_tray_that_starts_late_and_finds_it_again_after_a_loss() {
    let setup = Setup::new("late", Some(CONFIG));
    let link = Link::spawn(&setup.pipe, || {});
    assert!(link.next_event(Duration::from_millis(300)).is_none());

    let server = setup.start();
    wait_for(&link, |event| {
        matches!(event, Event::Connected).then_some(())
    });
    loaded(&link);

    server.stop();
    wait_for(&link, |event| {
        matches!(event, Event::Disconnected(_)).then_some(())
    });

    let server = setup.start();
    wait_for(&link, |event| {
        matches!(event, Event::Connected).then_some(())
    });
    loaded(&link);
    drop(link);
    server.stop();
}
