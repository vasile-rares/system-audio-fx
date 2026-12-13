# Architecture

How the parts of the project are connected. This file describes what **exists now** and what
is **planned**, and marks each part so the two are never confused. The reasons behind the
choices are in [DECISIONS.md](DECISIONS.md); the order of work is in [ROADMAP.md](ROADMAP.md);
the full background is in [.claude/project.md](../.claude/project.md).

Last updated: M3 step 3 (the APO reads the config file and runs the `Runner`). Everything below marked "exists" is in `crates/`.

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

Until the install service exists (M5), PowerShell scripts in [scripts/](../scripts/) do its job
by hand for one endpoint: register, undo and check the APO (D-23). `register-apo.ps1` also
creates the config folder (LOCAL SERVICE reads, Users write, D-35) but never `config.json`.

Four processes, each with one job (design principle 4):

| Component | Job | Runs as | Status |
|-----------|-----|---------|--------|
| APO engine | processes audio through the effect graph | DLL in `audiodg.exe`, LocalService | loads, runs and reloads `config.json` (M3 step 3); not yet tested in `audiodg` with the new engine (M3 step 4) |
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
| [sfx-engine](../crates/sfx-engine/) | `Effect` trait, effect graph, configuration | `Effect`, `AudioBuffer`, `StreamConfig`, `ParamInfo`, `ParametricEq`, `Preamp`, `Balance` exist (M1); M3 step 1 added `Config` (JSON `version` 1: `headroom` + `chain` of `preamp`/`eq`/`balance`, parsed with `serde`, errors with `thiserror`), `Graph` (prepared chain) and `Config::compile` (limits values, drops neutral nodes, adds automatic headroom, merges preamps; D-35..D-37); M3 step 2 added `Runner` + `GraphSender` (the audio-thread side: takes new graphs through an `rtrb` queue, crossfades 20 ms, hands old graphs back to be freed on the control thread, falls back to the input on NaN or a peak above 4.0, skips silence; D-38, D-39, D-41); depends on `sfx-dsp`, `serde`, `serde_json`, `thiserror`, `rtrb`; still no file or Windows code; wiring into the APO is M3 step 3 |
| [sfx-wav-cli](../crates/sfx-wav-cli/) | process WAV files with the engine's JSON config, offline | exists (M1, config since M3); binary + library, uses `sfx-engine` (`Config::parse` + `compile`), `--config` only |
| [sfx-apo](../crates/sfx-apo/) | the APO: COM glue, panic boundary, config file and watcher | M3 step 3 added `engine` (`EngineEffect`: reads `%ProgramData%\system-audio-fx\config\config.json` when the stream is locked, a watcher thread polls it every 500 ms and hands new graphs to the `Runner`; a broken or removed file keeps the last graph; the thread is joined at unlock), `fpu` (`MXCSR` flush-to-zero around each block, inline asm, x64), `timing` (`QueryPerformanceCounter` summary logged at unlock), `paths`, and leveled logging with rotation (D-42); the fixed -12 dB spike gain is gone. M2 part: `processor` (safe: format check, `Preamp` -12 dB, panic caught, sticky bypass), `com` (the four APO interfaces, unsafe), `aggregate` (a full aggregable COM object: inner `IUnknown` plus delegating interface slots, which `audiodg` requires, D-28/D-31) and `dll` (`DllGetClassObject`, `DllCanUnloadNow`) exist; depends on `sfx-engine` and `windows` (feature `Win32_System_Performance` added); `build.rs` + `sfx_apo.rc` embed a VERSIONINFO resource into the DLL; registered by `scripts/` on one endpoint for the spike (slot EFX, SFX or MFX, `-Slot`); `audiodg` loads it and processes audio in the MFX slot, survives an `audiosrv` restart and a panic in the effect (bypass) (D-27, D-31..D-33); the EFX slot is not run on the laptop but works on the desktop (HyperX Cloud 2, D-34) |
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

- **Source of truth:** the config file on disk (`%ProgramData%\system-audio-fx\config\config.json`,
  JSON `version` 1, D-35). The tray service writes it, the engine reads it. If the service dies,
  audio keeps the last config. An invalid file is rejected whole and the last good graph stays.
- **Live parameters and meters:** shared memory, lock-free. The UI never talks to the engine
  directly: UI → tray service (named pipe) → shared memory → engine.
- **Changing the chain:** the service writes the config and signals; a background thread in
  the engine builds the new graph and swaps it between blocks; the old one is freed off the
  audio thread.
- **Failure:** any error, panic, NaN or severe clipping makes the engine bypass the chain.
  Panics are caught at the COM boundary in `sfx-apo`.

## Audio thread

`Runner::process` and everything it calls: no allocation, locks, I/O, logging or panicking
paths; graphs reach it and leave it only through two lock-free queues. Details in
[crates/CLAUDE.md](../crates/CLAUDE.md).

## Measured cost

`cargo bench -p sfx-engine` (criterion), one 10 ms block (480 frames, stereo, 48 kHz, noise
input), AMD Ryzen 7 7840HS. "CPU" is the time divided by the 10 ms the block lasts. Other
machines will differ; measure again inside the APO in M3.

| What | Time per block | CPU of one core |
|------|---------------:|----------------:|
| empty EQ (loop overhead only) | 0.59 us | 0.006 % |
| EQ, 1 band | 2.7 us | 0.03 % |
| EQ, 10 bands | 20.1 us | 0.20 % |
| EQ, 10 bands, silence in | 21.3 us | 0.21 % |
| EQ, 10 bands, every band gliding | 27.7 us | 0.28 % |
| preamp + EQ 10 bands + balance | 20.2 us | 0.20 % |
| `Runner`: preamp + EQ 10 bands + balance (graph + input copy + safety scans) | 31.4 us | 0.31 % |
| inside `audiodg.exe` (desktop, EFX, release DLL): preamp + EQ 2 bands, average of 17084 blocks (longest 347 us) | 25.4 us | 0.254 % |
| inside `audiodg.exe`, same machine: preamp + EQ 10 bands, average of 10936 blocks (longest 604 us) | 64.6 us | 0.646 % |
| `Runner`, same chain, silence in (skipped after two blocks) | 0.9 us | 0.01 % |
| `set_param` on one band (control side) | 47 ns | - |
| `headroom_db`, 10 bands (control side) | 252 us | - |

A 10-band EQ runs about 500 times faster than real time, well inside the 1-2 % target. Behind
the `Runner` (M3 step 2) silence costs almost nothing, so the "close to zero CPU during silence"
target is met in the engine; the same session measured the bare chain at 28.6 us (the machine
was busier than in the first run), so the runner's input copy and scans add about 3 us (10 %).
Inside `audiodg.exe` the APO's own summary (M3 step 3) gave 25.4 us per block for a 2-band chain,
well inside the target, and 64.6 us (0.65 % of one core) for a 10-band chain, about twice the
benchmark's time because of the fixed costs of the APO and a cold cache inside `audiodg`.

## Not decided yet

UI framework, how external plugins are isolated, licence. The APO implementation is decided
(D-18) and the config format is decided (D-35). See the
"Open" list in [DECISIONS.md](DECISIONS.md).
