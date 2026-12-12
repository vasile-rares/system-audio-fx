# system-audio-fx

A modern alternative to Equalizer APO: system-wide, real-time audio effects for Windows.

It applies an equalizer and a chain of other effects to everything the computer plays or
records. It lives in the system tray, uses close to no CPU, and plugs into the Windows audio
engine through an Audio Processing Object (APO), the same mechanism Equalizer APO uses.
On top of that it adds an interface for regular users, automatic repair after driver updates,
a modern set of built-in effects, VST3/CLAP plugin loading with safeguards, and a few
optional AI features.

> **Status:** concept / early development. Nothing usable yet.

- Project overview: [docs/system-audio-fx-overview.pdf](docs/system-audio-fx-overview.pdf)
- Roadmap: [docs/ROADMAP.md](docs/ROADMAP.md)
- Architecture: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Decisions: [docs/DECISIONS.md](docs/DECISIONS.md)
- Rust notes for C++ / C# developers: [docs/rust-for-cpp-csharp.md](docs/rust-for-cpp-csharp.md)
- Reading list (DSP, filters, real-time audio, APO): [docs/references.md](docs/references.md)

## Repository layout

```
crates/
  sfx-dsp/      DSP building blocks (filters, smoothing); no Windows code
  sfx-engine/   Effect interface, effect graph, configuration
  sfx-wav-cli/  offline tool: applies an EQ preset to a WAV file
docs/           overview, architecture, decisions, roadmap, notes
```

More crates (APO, IPC, tray service, install service, plugin host, interface) are added as
their milestone starts.

## Building

Requirements: Windows 10/11 x64, [Rust](https://rustup.rs) (stable, MSVC toolchain) and the
Visual Studio C++ build tools.

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo bench -p sfx-engine   # CPU cost of the effects (takes about a minute)
```

## Trying an EQ on a WAV file

```sh
cargo run -p sfx-wav-cli -- input.wav output.wav --preset crates/sfx-wav-cli/presets/example.json
```

Put your own audio in `test-audio/` (ignored by git, so big files are never committed) and
keep presets in `crates/sfx-wav-cli/presets/`.

The preset is a JSON list of bands (`peaking`, `low_shelf`, `high_shelf`, `low_pass`,
`high_pass`); see [example.json](crates/sfx-wav-cli/presets/example.json). The output keeps
the input's format (16, 24, 32-bit integer or 32-bit float).

Boosting bands can push the sound above full scale and make it clip, so the tool lowers
the volume first by the EQ's largest boost ("automatic headroom"). Add `--no-headroom` to
switch that off and compare. `--gain 6` adds 6 dB to that preamp (to win back the volume
headroom took) and `--balance -0.5` turns the right channel down by 6 dB (-1 is all left,
1 is all right). The chain is: preamp, EQ, balance.

## Licence

To be decided before the first public release.
