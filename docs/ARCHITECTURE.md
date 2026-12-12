# Architecture

How the parts of the project are connected. This file describes what **exists now** and what
is **planned**, and marks each part so the two are never confused. The reasons behind the
choices are in [DECISIONS.md](DECISIONS.md); the order of work is in [ROADMAP.md](ROADMAP.md);
the full background is in [.claude/project.md](../.claude/project.md).

Last updated: M1, step 7 (`Balance`, and `--gain` / `--balance` in the tool).

## Big picture

```
 Apps ──► audiodg.exe ─────────────────────────────► driver ──► speakers
          (per-stream SFX ─► mixer ─► per-device EFX)
                                          │
                                    our APO engine
                                     │          ▲
                       reads config  │          │ live params (shared memory)
                                     ▼          │ meters, spectrum ──► back to service
                       config file (ProgramData) ◄── writes ── Tray service ◄─ named pipe ─► Interface
 Install service (SYSTEM) ──► registers the APO, repairs it after driver updates
```

Four processes, each with one job (design principle 4):

| Component | Job | Runs as | Status |
|-----------|-----|---------|--------|
| APO engine | processes audio through the effect graph | DLL in `audiodg.exe`, LocalService | planned (M2-M3) |
| Tray service | presets, rules, hotkeys, plugins, AI, MCP | user process | planned (M4) |
| Install service | registers and repairs the APO | Windows service, SYSTEM | planned (M5) |
| Interface | chain editor, EQ curve, spectrum, meters | separate user process | planned (M6) |

## Crates

Dependencies point downwards: a crate only knows the ones below it.

```
 sfx-apo (cdylib, COM, unsafe)      sfx-wav-cli      sfx-tray    sfx-ui    ...
        │                               │                │          │
        └───────────────┬───────────────┘                └────┬─────┘
                        ▼                                     ▼
                   sfx-engine  ◄─ Effect trait, graph      sfx-ipc  ◄─ shared memory, pipe
                        │
                        ▼
                    sfx-dsp   ◄─ biquads, smoothing, other building blocks
```

| Crate | Purpose | Status |
|-------|---------|--------|
| [sfx-dsp](../crates/sfx-dsp/) | DSP building blocks; no Windows code | `Biquad`, `Coefficients`, `FilterKind`, `SmoothedValue` exist (M1) |
| [sfx-engine](../crates/sfx-engine/) | `Effect` trait, effect graph, configuration | `Effect`, `AudioBuffer`, `StreamConfig`, `ParamInfo`, `ParametricEq`, `Preamp`, `Balance` exist (M1); depends on `sfx-dsp`; graph and config planned |
| [sfx-wav-cli](../crates/sfx-wav-cli/) | process WAV files with a JSON EQ preset, offline | exists (M1); binary + library, uses `sfx-engine`; runs preamp, EQ, balance |
| `sfx-apo` | the APO: COM glue and panic boundary | planned (M2) |
| `sfx-ipc` | shared memory layout, pipe protocol | planned (M4) |
| `sfx-tray` | tray service | planned (M4) |
| `sfx-install-service` | SYSTEM service | planned (M5) |
| `sfx-ui` | interface | planned (M6) |
| `sfx-plugin-host` | CLAP / VST3 adapters behind `Effect` | planned (M8) |

Rules that keep the structure honest:

- `sfx-dsp` and `sfx-engine` never depend on Windows, COM or the file system, so they run in
  unit tests and in the offline WAV tool exactly as they run in `audiodg.exe`.
- `unsafe` and Windows code live only in the platform crates (`sfx-apo`, `sfx-ipc`, the
  services), behind safe functions.
- Every effect, built-in or external, is reached only through the `Effect` trait.

## Data flow

- **Source of truth:** the config file on disk (`ProgramData`, own versioned format). The tray
  service writes it, the engine reads it. If the service dies, audio keeps the last config.
- **Live parameters and meters:** shared memory, lock-free. The UI never talks to the engine
  directly: UI → tray service (named pipe) → shared memory → engine.
- **Changing the chain:** the service writes the config and signals; a background thread in
  the engine builds the new graph and swaps it between blocks; the old one is freed off the
  audio thread.
- **Failure:** any error, panic, NaN or severe clipping makes the engine bypass the chain.
  Panics are caught at the COM boundary in `sfx-apo`.

## Audio thread

`Effect::process` and everything it calls: no allocation, locks, I/O, logging or panicking
paths. Details in [crates/CLAUDE.md](../crates/CLAUDE.md).

## Not decided yet

UI framework, config file format details, how external plugins are isolated, licence. See the
"Open" list in [DECISIONS.md](DECISIONS.md).
