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

fn run(args: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sfx-wav-cli"));
    command
        .arg(args[0])
        .arg(args[1])
        .arg("--preset")
        .arg(args[2]);
    command.output().unwrap()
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
