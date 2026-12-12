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
```

## Licence

To be decided before the first public release.
