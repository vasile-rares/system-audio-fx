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

fn write_preset(path: &Path, json: &str) {
    fs::write(path, json).unwrap();
}

const GOOD_PRESET: &str = r#"{ "bands": [
    { "type": "low_shelf", "freq": 100, "gain_db": 3 },
    { "type": "peaking", "freq": 3000, "gain_db": -2, "q": 1.5 }
] }"#;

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

const BOOST_PRESET: &str =
    r#"{ "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 12, "q": 1 } ] }"#;

fn run(args: &[&Path]) -> Output {
    run_with(args, &[])
}

fn run_with(args: &[&Path], extra_flags: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sfx-wav-cli"));
    command
        .arg(args[0])
        .arg(args[1])
        .arg("--preset")
        .arg(args[2])
        .args(extra_flags);
    command.output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn processes_a_file_and_keeps_its_format() {
    let dir = TempDir::new("ok");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, GOOD_PRESET);

    let result = run(&[&input, &output, &preset]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(String::from_utf8_lossy(&result.stdout).contains("written"));

    let reader = WavReader::open(&output).unwrap();
    assert_eq!(reader.spec(), SPEC);
    assert_eq!(reader.len(), 4_410 * 2);
}

#[test]
fn refuses_to_overwrite_the_input() {
    let dir = TempDir::new("same");
    let (input, preset) = (dir.path("in.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, GOOD_PRESET);
    let before = fs::read(&input).unwrap();

    let result = run(&[&input, &input, &preset]);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("different file"),
        "{}",
        stderr(&result)
    );
    assert_eq!(fs::read(&input).unwrap(), before);
}

#[test]
fn a_bad_preset_fails_before_touching_the_output() {
    let dir = TempDir::new("badpreset");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, r#"{ "bands": [ { "type": "bell", "freq": 1 } ] }"#);

    let result = run(&[&input, &output, &preset]);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("invalid preset"),
        "{}",
        stderr(&result)
    );
    assert!(!output.exists());
}

#[test]
fn a_missing_preset_is_reported() {
    let dir = TempDir::new("nopreset");
    let (input, output) = (dir.path("in.wav"), dir.path("out.wav"));
    write_tone(&input);

    let result = run(&[&input, &output, &dir.path("missing.json")]);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("cannot read the preset"),
        "{}",
        stderr(&result)
    );
}

#[test]
fn an_input_that_is_not_a_wav_leaves_no_output_behind() {
    let dir = TempDir::new("notwav");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    fs::write(&input, b"this is not audio").unwrap();
    write_preset(&preset, GOOD_PRESET);

    let result = run(&[&input, &output, &preset]);
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("not a valid WAV"),
        "{}",
        stderr(&result)
    );
    assert!(!output.exists());
}

#[test]
fn values_outside_the_ranges_produce_a_warning_but_still_work() {
    let dir = TempDir::new("warn");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(
        &preset,
        r#"{ "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 60 } ] }"#,
    );

    let result = run(&[&input, &output, &preset]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stderr(&result).contains("Band 1 gain"),
        "{}",
        stderr(&result)
    );
    assert!(output.exists());
}

#[test]
fn headroom_is_on_by_default_and_prevents_clipping() {
    let dir = TempDir::new("headroom");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_loud_tone(&input);
    write_preset(&preset, BOOST_PRESET);

    let result = run(&[&input, &output, &preset]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("preamp: -12.0 dB"),
        "{}",
        stdout(&result)
    );
    assert!(!stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn no_headroom_leaves_the_boost_to_clip() {
    let dir = TempDir::new("noheadroom");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_loud_tone(&input);
    write_preset(&preset, BOOST_PRESET);

    let result = run_with(&[&input, &output, &preset], &["--no-headroom"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("preamp: off"),
        "{}",
        stdout(&result)
    );
    assert!(stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn an_eq_that_only_cuts_needs_no_preamp() {
    let dir = TempDir::new("cutonly");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(
        &preset,
        r#"{ "bands": [ { "type": "peaking", "freq": 1000, "gain_db": -6 } ] }"#,
    );

    let result = run(&[&input, &output, &preset]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("preamp: 0.0 dB"),
        "{}",
        stdout(&result)
    );
}

const EMPTY_PRESET: &str = r#"{ "bands": [] }"#;

fn read_i16(path: &Path) -> Vec<i16> {
    WavReader::open(path)
        .unwrap()
        .samples::<i16>()
        .map(Result::unwrap)
        .collect()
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

#[test]
fn balance_turns_the_opposite_channel_down() {
    let dir = TempDir::new("balance");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, EMPTY_PRESET);

    let result = run_with(&[&input, &output, &preset], &["--balance", "0.5"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("balance: +0.50"),
        "{}",
        stdout(&result)
    );

    let (before, after) = (read_i16(&input), read_i16(&output));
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
fn a_negative_balance_works_as_a_separate_argument() {
    let dir = TempDir::new("balanceneg");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, EMPTY_PRESET);

    let result = run_with(&[&input, &output, &preset], &["--balance", "-1"]);
    assert!(result.status.success(), "{}", stderr(&result));
    let after = read_i16(&output);
    let frames = after.as_chunks::<2>().0;
    assert!(frames.iter().all(|f| f[1] == 0));
    assert!(frames.iter().any(|f| f[0] != 0));
}

#[test]
fn gain_is_added_to_the_preamp() {
    let dir = TempDir::new("gain");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, EMPTY_PRESET);

    let result = run_with(&[&input, &output, &preset], &["--gain", "6"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("preamp: 6.0 dB (headroom 0.0 dB, gain +6.0 dB)"),
        "{}",
        stdout(&result)
    );
    // +6 dB is a factor of 1.995.
    let (before, after) = (read_i16(&input), read_i16(&output));
    for (b, a) in before.iter().zip(&after) {
        let expected = f64::from(*b) * 1.995_262;
        assert!((f64::from(*a) - expected).abs() <= 2.0, "{b} -> {a}");
    }
}

#[test]
fn gain_can_win_back_the_headroom() {
    let dir = TempDir::new("gainback");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_loud_tone(&input);
    write_preset(&preset, BOOST_PRESET);

    // Headroom is -12 dB; +12 dB of gain puts the preamp back at 0 and the boost clips.
    let result = run_with(&[&input, &output, &preset], &["--gain", "12"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).contains("preamp: 0.0 dB (headroom -12.0 dB, gain +12.0 dB)"),
        "{}",
        stdout(&result)
    );
    assert!(stderr(&result).contains("clipped"), "{}", stderr(&result));
}

#[test]
fn values_out_of_range_are_limited_with_a_warning() {
    let dir = TempDir::new("limits");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_tone(&input);
    write_preset(&preset, EMPTY_PRESET);

    let result = run_with(
        &[&input, &output, &preset],
        &["--balance", "3", "--gain", "100"],
    );
    assert!(result.status.success(), "{}", stderr(&result));
    let err = stderr(&result);
    assert!(
        err.contains("balance: 3 is outside -1..1, using 1"),
        "{err}"
    );
    assert!(
        err.contains("preamp: 100.0 dB is outside the allowed range, using 24.0 dB"),
        "{err}"
    );
}

#[test]
fn balance_on_a_mono_file_warns_that_it_does_nothing() {
    let dir = TempDir::new("mono");
    let (input, output, preset) = (dir.path("in.wav"), dir.path("out.wav"), dir.path("p.json"));
    write_mono_tone(&input);
    write_preset(&preset, EMPTY_PRESET);

    let result = run_with(&[&input, &output, &preset], &["--balance", "0.5"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(stderr(&result).contains("mono"), "{}", stderr(&result));
    assert_eq!(read_i16(&input), read_i16(&output));
}
