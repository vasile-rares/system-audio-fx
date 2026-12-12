# Roadmap

How the project gets from an empty repository to a first complete version.
The idea and architecture are described in [system-audio-fx-overview.pdf](system-audio-fx-overview.pdf);
section numbers below (§) refer to that document.

Each milestone has a goal, what it delivers, how we know it is done, and the Rust concepts
it introduces (see [rust-for-cpp-csharp.md](rust-for-cpp-csharp.md)). Reading material for
each milestone is in [references.md](references.md).

The order follows two ideas: learn Rust on safe, testable code first, and test the biggest
platform risk (a custom APO loading on Windows 11, §13) before building anything on top of it.

| # | Milestone | Status |
|---|-----------|--------|
| M0 | Setup | done |
| M1 | DSP core, offline | in progress |
| M2 | APO spike (go / no-go) | |
| M3 | Engine inside the APO | |
| M4 | Tray service and IPC | |
| M5 | Install service | |
| M6 | Interface | |
| M7 | Next effects | |
| M8 | External plugins (CLAP, VST3) | |
| M9 | AI features | |
| R | First public release | |

## Where we are

- **Done:** M0 - toolchain, Cargo workspace with `sfx-dsp` and `sfx-engine` (both empty),
  README, docs, CLAUDE.md files.
- **In progress:** M1. Written: `Effect` trait, `AudioBuffer`, `StreamConfig`, `ParamInfo` in
  `sfx-engine`, with 12 unit tests; build, test, clippy and fmt pass.
  Also written: the biquad filter in `sfx-dsp` (low/high pass, peaking, low/high shelf), 14
  tests including frequency response against known values.
  Parameter smoothing too (`SmoothedValue`, linear ramp), 9 more tests.
  `Biquad::glide_to` (coefficients move in a line over 10 ms) and `ParametricEq` in
  `sfx-engine`, the first effect: any number of bands, live frequency/gain/Q, 28 + 25 tests.
  `sfx-wav-cli in.wav out.wav --preset eq.json` works (16/24/32-bit int and 32-bit float,
  streamed; 16 unit + 6 end-to-end tests). A 1 kHz tone through a +6 dB band measured
  +6.0 dB in the output file.
  The owner listened to the exaggerated preset: more bass, as expected, but it **clipped**
  (5572 and 56642 samples on the two test files). Fixed with `Preamp` and automatic
  headroom (`ParametricEq::headroom_db`); now 0 clipped samples, `--no-headroom` switches it
  off. Tests: 41 in `sfx-engine`, 18 + 9 in `sfx-wav-cli`.
  The owner's sweep file was checked against the theoretical curve: within 0.34 dB.
  `Balance` is done and the tool has `--gain` and `--balance` (53 tests in `sfx-engine`,
  18 + 15 in `sfx-wav-cli`).
- **Next:** the `criterion` benchmark (10-band EQ on stereo), which closes M1. After that
  M2, the APO spike.
- **Open questions:** none blocking M1. The UI framework and the licence are decided later
  (see [DECISIONS.md](DECISIONS.md), "Open").

Updated at the end of every task, together with [ARCHITECTURE.md](ARCHITECTURE.md) and
[DECISIONS.md](DECISIONS.md).

---

## M0 · Setup

- Rust toolchain (stable, MSVC), clippy, rustfmt, rust-analyzer.
- Cargo workspace with two empty crates: `sfx-dsp`, `sfx-engine`.
- README, roadmap, Rust learning notes, CLAUDE.md.

**Done when:** `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings` and
`cargo fmt --check` pass.

## M1 · DSP core, offline

Build the effects and the effect interface without touching Windows, and hear the result by
processing WAV files.

- `sfx-engine`: the `Effect` trait (§9), `AudioBuffer`, `StreamConfig`, `ParamInfo`.
- `sfx-dsp`: biquad filter (peaking, shelves, high/low pass), parameter smoothing.
- Effects: parametric EQ, preamp with automatic headroom (§7), gain/balance.
- New crate `sfx-wav-cli`: `sfx-wav-cli in.wav out.wav --preset eq.json` (uses `hound`, `serde`).
- Unit tests: filter frequency response against known values, no NaN, silence in → silence out.
- A first benchmark (`criterion`) for a 10-band EQ on stereo.

**Done when:** an EQ preset applied to a WAV sounds right and the tests pass.

**Rust:** ownership and borrowing, structs and `impl`, traits and `Box<dyn Trait>`, slices
(`&mut [f32]`), `Result` and `?`, modules, unit tests, Cargo dependencies, `serde`.

## M2 · APO spike (go / no-go)

The riskiest assumption: can our own Rust DLL be loaded by `audiodg.exe` on Windows 11?

- New crate `sfx-apo` (`crate-type = ["cdylib"]`): a minimal APO that only applies a gain.
- Compare `tympan-apo` with writing the COM interfaces directly using the `windows` crate.
- Registration script (registry, admin rights) on one test device; how to undo it.
- Confirm in practice: sound changes, "Audio enhancements" toggle, behaviour after
  restarting the audio service, crash behaviour (a deliberate panic → caught → bypass).

**Done when:** a gain set in code is audible on the system output, and a panic never
takes the audio engine down. If it fails, we revisit the APO choice before going further.

**Rust:** `unsafe`, FFI, COM via the `windows` crate, `cdylib`, `#[unsafe(no_mangle)]`,
`std::panic::catch_unwind`, logging from a system process.

## M3 · Engine inside the APO

Run the M1 effects inside the M2 APO, following the audio-thread rules from §7.

- Configuration in `ProgramData`, versioned format, correct permissions for LocalService.
- Effect graph built on a background thread, swapped in atomically between blocks;
  the old graph is freed off the audio thread.
- Bypass on error, NaN or severe clipping; denormals flushed to zero.
- Graph compiler: drop neutral nodes, merge gain stages; skip processing during silence.
- Report the declared latency to Windows.

**Done when:** editing the config file changes the sound without clicks or dropouts,
and the CPU target (1-2 % of one core, typical chain) is met.

**Rust:** `Arc`, atomics, `Send` / `Sync`, lock-free patterns, avoiding allocation on a
real-time thread, threads and channels.

## M4 · Tray service and IPC

- New crates `sfx-ipc` (shared memory layout, pipe protocol) and `sfx-tray` (tray app).
- Shared memory for live parameters, meters and spectrum samples (§5).
- Named pipe for commands from the interface.
- Presets, rules per device and per application (WASAPI audio sessions), global hotkeys,
  notifications.

**Done when:** a parameter changed from a test client glides smoothly in the engine,
and switching to a game applies its preset.

**Rust:** `#[repr(C)]` and memory layout, `async` (likely `tokio`) for the pipe server,
error types (`thiserror` / `anyhow`).

## M5 · Install service

- New crate `sfx-install-service`: Windows service running as SYSTEM.
- Register the APO on chosen devices; re-register it after a driver update and notify.
- Detect "Audio enhancements" turned off and guide the user.

**Done when:** a simulated driver update (removing the registration) is repaired automatically.

## M6 · Interface

- Prototype the EQ curve in the candidates from §12 (GPUI, Tauri, Slint) and choose one.
- New crate `sfx-ui`: chain editor, EQ curve, spectrum (FFT computed here), meters,
  per-effect CPU and latency, A/B comparison.
- Talks only to the tray service.

**Done when:** a regular user can build and save a preset without touching a file.

## M7 · Next effects

From §8, "Next" group: compressor, expander, gate; loudness levelling; crossfeed;
microphone chain (gate, compressor, de-esser, EQ). Then convolution (impulse responses)
and AutoEq headphone profile lookup.

## M8 · External plugins (CLAP, VST3)

- New crate `sfx-plugin-host`: CLAP (via `clack`) first, then VST3; both behind `Effect`.
- Test-load in a separate process at import; architecture check; risk warning.
- Watchdog on processing time; second instance in the interface for the plugin window.

## M9 · AI features

- RNNoise noise suppression on the microphone (the only AI on the audio path, §10).
- MCP server in the tray service exposing the app's own commands.

## R · First public release

- Choose the licence (GPL-3.0, MIT or other).
- Installer with admin rights, signed binaries.
- User documentation, including known limits (exclusive mode, RAW mode in call apps).
