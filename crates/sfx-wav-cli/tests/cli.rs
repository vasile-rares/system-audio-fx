//! Runs the real `sfx-wav-cli` binary on files in a temporary folder.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use hound::{SampleFormat, WavReader, WavSpec, WavWriter};

/// A folder that is deleted when it goes out of scope (like a C++ destructor / C# `using`).
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir()
            .join("sfx-wav-cli-tests")
            .join(format!("{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SPEC: WavSpec = WavSpec {
    channels: 2,
    sample_rate: 44_100,
    bits_per_sample: 16,
    sample_format: SampleFormat::Int,
};

fn write_tone(path: &Path) {
    let mut writer = WavWriter::create(path, SPEC).unwrap();
    for n in 0..4_410 {
        let t = f64::from(n) / 44_100.0;
        let s = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 8_000.0) as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
}

fn write_config(path: &Path, json: &str) {
    fs::write(path, json).unwrap();
}

/// A 1 kHz tone at 90 % of full scale, so a +12 dB boost at 1 kHz would clip badly.
fn write_loud_tone(path: &Path) {
    let mut writer = WavWriter::create(path, SPEC).unwrap();
    for n in 0..4_410 {
        let t = f64::from(n) / 44_100.0;
        let s = ((2.0 * std::f64::consts::PI * 1_000.0 * t).sin() * 29_500.0) as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
}

fn write_mono_tone(path: &Path) {
    let spec = WavSpec {
        channels: 1,
        ..SPEC
    };
    let mut writer = WavWriter::create(path, spec).unwrap();
    for n in 0..4_410 {
        let t = f64::from(n) / 44_100.0;
        let s = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 8_000.0) as i16;
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();
}

fn read_i16(path: &Path) -> Vec<i16> {
    WavReader::open(path)
        .unwrap()
        .samples::<i16>()
        .map(Result::unwrap)
        .collect()
}

const GOOD_CONFIG: &str = r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
    { "type": "low_shelf", "freq": 100, "gain_db": 3 },
    { "type": "peaking", "freq": 3000, "gain_db": -2, "q": 1.5 }
] } ] }"#;

const BOOST_12: &str = r#"{ "type": "eq", "bands": [
    { "type": "peaking", "freq": 1000, "gain_db": 12, "q": 1 } ] }"#;

fn config_with(chain: &[&str], headroom: &str) -> String {
    format!(
        r#"{{ "version": 1, "headroom": "{headroom}", "chain": [ {} ] }}"#,
        chain.join(", ")
    )
}

fn run(input: &Path, output: &Path, config: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sfx-wav-cli"))
        .arg(input)
        .arg(output)
        .arg("--config")
        .arg(config)
        .output()
        .unwrap()
}

/// Writes `config`, runs the tool on a stereo tone (`loud` or normal) and returns the output
/// of the process with the paths used.
fn run_config(name: &str, config: &str, loud: bool) -> (TempDir, PathBuf, Output) {
    let dir = TempDir::new(name);
    let (input, output, path) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("c.json"));
    if loud {
        write_loud_tone(&input);
    } else {
        write_tone(&input);
    }
    write_config(&path, config);
    let result = run(&input, &output, &path);
    (dir, output, result)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn processes_a_file_and_keeps_its_format() {
    let (_dir, output, result) = run_config("ok", GOOD_CONFIG, false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(stdout(&result).contains("written"));

    let reader = WavReader::open(&output).unwrap();
    assert_eq!(reader.spec(), SPEC);
    assert_eq!(reader.len(), 4_410 * 2);
}

#[test]
fn refuses_to_overwrite_the_input() {
    let dir = TempDir::new("same");
    let (input, config) = (dir.path("in.wav"), dir.path("c.json"));
    write_tone(&input);
    write_config(&config, GOOD_CONFIG);
    let before = fs::read(&input).unwrap();

    let result = run(&input, &input, &config);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("different file"),
        "{}",
        stderr(&result)
    );
    assert_eq!(fs::read(&input).unwrap(), before);
}

#[test]
fn a_bad_config_fails_before_touching_the_output() {
    for bad in [
        r#"{ "version": 1, "chain": [ { "type": "reverb" } ] }"#,
        r#"{ "version": 1, "chain": [], "extra": true }"#,
        "not json",
    ] {
        let (_dir, output, result) = run_config("badconfig", bad, false);
        assert!(!result.status.success(), "accepted: {bad}");
        assert!(
            stderr(&result).contains("invalid config"),
            "{}",
            stderr(&result)
        );
        assert!(!output.exists());
    }
}

#[test]
fn a_newer_config_version_is_reported_as_such() {
    let (_dir, output, result) = run_config("version", r#"{ "version": 2, "chain": [] }"#, false);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("version 2"), "{}", stderr(&result));
    assert!(!output.exists());
}

#[test]
fn a_missing_config_is_reported() {
    let dir = TempDir::new("noconfig");
    let (input, output) = (dir.path("in.wav"), dir.path("out.wav"));
    write_tone(&input);

    let result = run(&input, &output, &dir.path("missing.json"));
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("cannot read the config"),
        "{}",
        stderr(&result)
    );
}

#[test]
fn an_input_that_is_not_a_wav_leaves_no_output_behind() {
    let dir = TempDir::new("notwav");
    let (input, output, config) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("c.json"));
    fs::write(&input, b"this is not audio").unwrap();
    write_config(&config, GOOD_CONFIG);

    let result = run(&input, &output, &config);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("not a valid WAV"),
        "{}",
        stderr(&result)
    );
    assert!(!output.exists());
}

#[test]
fn the_shipped_example_configs_work() {
    let dir = TempDir::new("examples");
    let input = dir.path("in.wav");
    write_tone(&input);
    for name in ["example.json", "exaggerated.json", "ten-bands.json"] {
        let config = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("presets")
            .join(name);
        let output = dir.path(&format!("out-{name}.wav"));
        let result = run(&input, &output, &config);
        assert!(result.status.success(), "{name}: {}", stderr(&result));
        assert!(output.exists());
    }
}

#[test]
fn values_outside_the_ranges_produce_a_warning_but_still_work() {
    let config = config_with(
        &[r#"{ "type": "eq", "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 60 } ] }"#],
        "auto",
    );
    let (_dir, output, result) = run_config("warn", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stderr(&result).contains("chain[0] Band 1 gain"),
        "{}",
        stderr(&result)
    );
    assert!(output.exists());
}

#[test]
fn headroom_is_on_by_default_and_prevents_clipping() {
    let config = format!(r#"{{ "version": 1, "chain": [ {BOOST_12} ] }}"#);
    let (_dir, _output, result) = run_config("headroom", &config, true);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("chain: preamp -12.0 dB > eq 1 band"),
        "{}",
        stdout(&result)
    );
    assert!(
        stdout(&result).contains("headroom: -12.0 dB"),
        "{}",
        stdout(&result)
    );
    assert!(!stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn headroom_off_leaves_the_boost_to_clip() {
    let (_dir, _output, result) = run_config("noheadroom", &config_with(&[BOOST_12], "off"), true);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("chain: eq 1 band"),
        "{}",
        stdout(&result)
    );
    assert!(
        !stdout(&result).contains("headroom:"),
        "{}",
        stdout(&result)
    );
    assert!(stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn an_eq_that_only_cuts_needs_no_preamp() {
    let config = config_with(
        &[r#"{ "type": "eq", "bands": [ { "type": "peaking", "freq": 1000, "gain_db": -6 } ] }"#],
        "auto",
    );
    let (_dir, _output, result) = run_config("cutonly", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("chain: eq 1 band"),
        "{}",
        stdout(&result)
    );
    assert!(
        !stdout(&result).contains("headroom:"),
        "{}",
        stdout(&result)
    );
}

#[test]
fn an_empty_chain_copies_the_audio_unchanged() {
    let (dir, output, result) = run_config("empty", &config_with(&[], "auto"), false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("empty chain (bypass)"),
        "{}",
        stdout(&result)
    );
    assert_eq!(read_i16(&dir.path("in.wav")), read_i16(&output));
}

#[test]
fn balance_turns_the_opposite_channel_down() {
    let config = config_with(&[r#"{ "type": "balance", "balance": 0.5 }"#], "auto");
    let (dir, output, result) = run_config("balance", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("balance +0.50"),
        "{}",
        stdout(&result)
    );

    let (before, after) = (read_i16(&dir.path("in.wav")), read_i16(&output));
    for (b, a) in before
        .as_chunks::<2>()
        .0
        .iter()
        .zip(after.as_chunks::<2>().0)
    {
        assert!(
            (i32::from(b[0]) / 2 - i32::from(a[0])).abs() <= 1,
            "left {b:?} {a:?}"
        );
        assert_eq!(b[1], a[1], "right changed");
    }
}

#[test]
fn a_negative_balance_silences_the_right_channel() {
    let config = config_with(&[r#"{ "type": "balance", "balance": -1 }"#], "auto");
    let (_dir, output, result) = run_config("balanceneg", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    let after = read_i16(&output);
    let frames = after.as_chunks::<2>().0;
    assert!(frames.iter().all(|f| f[1] == 0));
    assert!(frames.iter().any(|f| f[0] != 0));
}

#[test]
fn a_preamp_changes_the_volume() {
    let config = config_with(&[r#"{ "type": "preamp", "gain_db": 6 }"#], "auto");
    let (dir, output, result) = run_config("gain", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("chain: preamp 6.0 dB"),
        "{}",
        stdout(&result)
    );
    // +6 dB is a factor of 1.995.
    let (before, after) = (read_i16(&dir.path("in.wav")), read_i16(&output));
    for (b, a) in before.iter().zip(&after) {
        let expected = f64::from(*b) * 1.995_262;
        assert!((f64::from(*a) - expected).abs() <= 2.0, "{b} -> {a}");
    }
}

#[test]
fn a_preamp_can_win_back_the_headroom() {
    // Headroom is -12 dB; a +12 dB preamp cancels it, the preamp disappears and the boost clips.
    let config = config_with(
        &[r#"{ "type": "preamp", "gain_db": 12 }"#, BOOST_12],
        "auto",
    );
    let (_dir, _output, result) = run_config("gainback", &config, true);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("chain: eq 1 band"),
        "{}",
        stdout(&result)
    );
    assert!(stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn values_out_of_range_are_limited_with_a_warning() {
    let config = config_with(
        &[
            r#"{ "type": "balance", "balance": 3 }"#,
            r#"{ "type": "preamp", "gain_db": 100 }"#,
        ],
        "auto",
    );
    let (_dir, _output, result) = run_config("limits", &config, false);
    assert!(result.status.success(), "{}", stderr(&result));
    let err = stderr(&result);
    assert!(
        err.contains("balance: 3 is outside -1..1, using 1"),
        "{err}"
    );
    assert!(
        err.contains("preamp: 100 dB is outside the allowed range, using 24 dB"),
        "{err}"
    );
}

#[test]
fn balance_on_a_mono_file_warns_that_it_does_nothing() {
    let dir = TempDir::new("mono");
    let (input, output, config) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("c.json"));
    write_mono_tone(&input);
    write_config(
        &config,
        &config_with(&[r#"{ "type": "balance", "balance": 0.5 }"#], "auto"),
    );

    let result = run(&input, &output, &config);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(stderr(&result).contains("mono"), "{}", stderr(&result));
    assert_eq!(read_i16(&input), read_i16(&output));
}
