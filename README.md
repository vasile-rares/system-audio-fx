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
  sfx-wav-cli/  offline tool: applies an effect chain (the engine's JSON config) to a WAV file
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

## Trying an effect chain on a WAV file

```sh
cargo run -p sfx-wav-cli -- input.wav output.wav --config crates/sfx-wav-cli/presets/example.json
```

Put your own audio in `test-audio/` (ignored by git, so big files are never committed) and
keep configs in `crates/sfx-wav-cli/presets/`.

The config is the file format of the engine itself (the same one the system-wide APO will
read): a `"version": 1` and a `chain` of nodes processed in order, `preamp` (`gain_db`), `eq`
(a list of bands: `peaking`, `low_shelf`, `high_shelf`, `low_pass`, `high_pass`) and `balance`
(-1 is all left, 1 is all right); see [example.json](crates/sfx-wav-cli/presets/example.json).
The output keeps the input's format (16, 24, 32-bit integer or 32-bit float).

Boosting bands can push the sound above full scale and make it clip, so by default the engine
lowers the volume first by the EQs' largest combined boost (`"headroom": "auto"`). Write
`"headroom": "off"` to switch that off and compare; a `preamp` node in front of the chain adds
its gain to the headroom, so `"gain_db": 6` wins back some of the lost volume.

## Licence

To be decided before the first public release.
