//! A stand-in for the tray, for looking at the window without touching the machine: a real
//! pipe server over a temporary folder, two fake devices and a fake engine that moves the meters.
//!
//! `cargo run -p sfx-ui --example dev_tray`, then `cargo run -p sfx-ui -- --pipe \\.\pipe\sfx-ui-dev`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use sfx_ipc::SharedFile;
use sfx_ipc::layout::MODE_ACTIVE;
use sfx_tray::devices::{Device, FixedDevices};
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};

const PIPE: &str = r"\\.\pipe\sfx-ui-dev";
const CONFIG: &str = r#"{ "version": 1, "chain": [
    { "type": "preamp", "id": "pre", "gain_db": -2 },
    { "type": "eq", "id": "eq", "bands": [
        { "type": "low_shelf", "freq": 60, "gain_db": 4 },
        { "type": "peaking", "freq": 250, "gain_db": -3, "q": 1.2 },
        { "type": "peaking", "freq": 1000, "gain_db": 2.5, "q": 1.0 },
        { "type": "peaking", "freq": 4000, "gain_db": -5, "q": 2.0 },
        { "type": "high_shelf", "freq": 12000, "gain_db": 6 } ] },
    { "type": "balance", "id": "bal", "balance": 0 } ] }"#;
const DEVICE: &str = "aaaaaaaa-0000-0000-0000-000000000001";

fn main() {
    let dir = std::env::temp_dir().join("sfx-ui-dev");
    let _ = fs::remove_dir_all(&dir);
    let locations = Locations::under(&dir);
    fs::create_dir_all(&locations.run_dir).unwrap();
    fs::create_dir_all(&locations.config_dir).unwrap();
    fs::create_dir_all(&locations.presets_dir).unwrap();
    fs::write(&locations.config, CONFIG).unwrap();
    for name in ["Flat", "Bass boost", "Vocal"] {
        let text = fs::read_to_string(format!(
            "{}/../sfx-tray/presets/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        fs::write(locations.presets_dir.join(format!("{name}.json")), text).unwrap();
    }

    let devices = FixedDevices {
        devices: vec![
            Device {
                id: DEVICE.into(),
                name: "Speakers (Realtek Audio)".into(),
            },
            Device {
                id: "aaaaaaaa-0000-0000-0000-000000000002".into(),
                name: "Headphones (USB DAC)".into(),
            },
        ],
        default: Some(DEVICE.into()),
    };
    let service = Service::new(Locations::under(&dir)).with_devices(Arc::new(devices));
    let _server = ServerHandle::spawn(PIPE, service).unwrap();

    let shared =
        SharedFile::open_or_create(&locations.run_dir.join(format!("{DEVICE}.bin"))).unwrap();
    let block = shared.block();
    block.status.mode.store(MODE_ACTIVE, SeqCst);
    block.status.sample_rate.store(48_000, SeqCst);
    block.status.channels.store(2, SeqCst);
    println!("fake tray on {PIPE}, files in {}", dir.display());

    let start = Instant::now();
    loop {
        block.status.heartbeat.fetch_add(1, SeqCst);
        let t = start.elapsed().as_secs_f32();
        for channel in 0..2 {
            let phase = t * 2.3 + channel as f32 * 0.7;
            let level = (0.25 + 0.2 * phase.sin() + 0.15 * (phase * 3.1).sin()).clamp(0.001, 1.0);
            block.meters.in_peak[channel].store(level.to_bits(), SeqCst);
            block.meters.out_peak[channel].store((level * 0.8).to_bits(), SeqCst);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
