//! A stand-in for the tray, for looking at the window without touching the machine: a real
//! pipe server over a temporary folder, two fake devices and a fake engine that moves the meters and the spectrum.
//!
//! `cargo run -p sfx-ui --example dev_tray`, then `cargo run -p sfx-ui -- --pipe \\.\pipe\sfx-ui-dev`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use sfx_ipc::SharedFile;
use sfx_ipc::layout::{
    COST_BLOCK_US_WORD, COST_LATENCY_WORD, COST_SEQUENCE_WORD, COST_STAGE_COUNT_WORD,
    COST_STAGES_WORD, COST_TOTAL_PPM_WORD, COST_VERSION, COST_VERSION_WORD, COST_WORST_US_WORD,
    MODE_ACTIVE, SPECTRUM_BANDS, SPECTRUM_INPUT_WORD, SPECTRUM_LOW_HZ, SPECTRUM_OUTPUT_WORD,
    SPECTRUM_SEQUENCE_WORD, SPECTRUM_VERSION, SPECTRUM_VERSION_WORD,
};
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

    let words = &block.spectrum;
    words[SPECTRUM_VERSION_WORD].store(SPECTRUM_VERSION, SeqCst);
    words[COST_VERSION_WORD].store(COST_VERSION, SeqCst);
    let mut last_cost = Instant::now();
    let start = Instant::now();
    let mut last_spectrum = Instant::now();
    loop {
        if last_cost.elapsed() >= Duration::from_millis(500) {
            last_cost = Instant::now();
            // The headroom, then the three nodes of the config: preamp, eq, balance.
            let stages: [(u32, u32, u32); 4] = [
                (0, 800, 0),
                (1, 600, 0),
                (
                    2,
                    4_200 + (start.elapsed().as_secs_f32().sin() * 800.0) as u32,
                    0,
                ),
                (3, 300, 0),
            ];
            words[COST_STAGE_COUNT_WORD].store(stages.len() as u32, SeqCst);
            for (i, (node, ppm, latency)) in stages.iter().enumerate() {
                words[COST_STAGES_WORD + i * 3].store(*node, SeqCst);
                words[COST_STAGES_WORD + i * 3 + 1].store(*ppm, SeqCst);
                words[COST_STAGES_WORD + i * 3 + 2].store(*latency, SeqCst);
            }
            let total: u32 = stages.iter().map(|stage| stage.1).sum();
            words[COST_TOTAL_PPM_WORD].store(total + 500, SeqCst);
            words[COST_WORST_US_WORD].store(95, SeqCst);
            words[COST_BLOCK_US_WORD].store(10_000, SeqCst);
            words[COST_LATENCY_WORD].store(0, SeqCst);
            words[COST_SEQUENCE_WORD].fetch_add(1, SeqCst);
        }
        if last_spectrum.elapsed() >= Duration::from_millis(50) {
            last_spectrum = Instant::now();
            let t = start.elapsed().as_secs_f32();
            for band in 0..SPECTRUM_BANDS {
                let octaves = band as f32 / 12.0;
                let hz = SPECTRUM_LOW_HZ * 2.0_f32.powf(octaves);
                // Music: loud in the bass, losing 4 dB an octave, with some life in it.
                let wobble =
                    5.0 * (t * 3.0 + band as f32 * 0.6).sin() * (t * 0.7 + band as f32).cos();
                let input =
                    -22.0 - 4.0 * (hz / 60.0).log2().max(0.0) - 1.0 * (60.0 / hz).log2().max(0.0)
                        + wobble;
                let shaped = 4.0 * (-((hz / 60.0).ln()).powi(2)).exp()
                    - 5.0 * (-((hz / 4000.0).ln() * 3.0).powi(2)).exp();
                words[SPECTRUM_INPUT_WORD + band].store(input.to_bits(), SeqCst);
                words[SPECTRUM_OUTPUT_WORD + band].store((input + shaped - 7.0).to_bits(), SeqCst);
            }
            words[SPECTRUM_SEQUENCE_WORD].fetch_add(1, SeqCst);
        }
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
