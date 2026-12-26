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
| M1 | DSP core, offline | done |
| M2 | APO spike (go / no-go) | done: **go** (D-32, D-33) |
| M3 | Engine inside the APO | done on the desktop (D-35..D-44) and on the laptop speakers (D-89) |
| M4 | Tray service and IPC | done on the desktop (D-45..D-62) and on the laptop speakers (D-89) |
| M5 | Install service | done: steps 1-6 run on the desktop (D-66..D-73) |
| M6 | Interface | in progress: step 1 (spike) done, step 2 (pipe) done in code (D-76), steps 1-5 done (D-76..D-80), step 6 (real test) running on the desktop (D-81, D-82), step 7 (spectrum before/after, D-83) done, step 8 (A/B, D-84) done, step 9 (CPU and latency, D-85) done, step 10 (undo and redo, D-86) done |
| M7 | Next effects | |
| M8 | External plugins (CLAP, VST3) | |
| M9 | AI features | |
| R | First public release | |

## Where we are

- **Done:** M0 (setup), M1 (DSP core, offline) and M2 (APO spike, **go**).
  - M1 delivered: the `Effect` trait with `AudioBuffer` and `ParamInfo`; `Biquad`,
    `SmoothedValue` and coefficient gliding in `sfx-dsp`; the effects `ParametricEq`,
    `Preamp` (with automatic headroom) and `Balance` in `sfx-engine`; and the tool
    `sfx-wav-cli` (`--preset`, `--no-headroom`, `--gain`, `--balance`).
  - Checked: 28 + 53 unit tests and 18 + 15 tests in the tool; the owner listened to the
    result; a sweep file measured within 0.34 dB of the theoretical curve; no clipping with
    headroom on.
  - Cost (`cargo bench -p sfx-engine`, Ryzen 7 7840HS): a 10-band stereo EQ takes 20 us per
    10 ms block, 0.2 % of one core (target 1-2 %); see "Measured cost" in
    [ARCHITECTURE.md](ARCHITECTURE.md).
- **M2 result:** yes, Windows 11 loads our own unsigned DLL in `audiodg.exe` and runs it (MFX slot,
  full COM aggregation, VERSIONINFO, DLL in `System32`; D-25..D-33). Next: M3, the engine inside
  the APO. The M2 steps, kept for the record:
  Decided with `/grilling` (D-18 to D-21): direct COM with the `windows` crate, EFX slot, test
  device "Headphones", script registration with backup and undo. Steps, each building and
  passing the checks:
  1. `sfx-apo` `processor`: safe, tested logic (format check, `Preamp` -12 dB, panic caught,
     sticky bypass) - **done**, 12 tests.
  2. `com` and `dll`: the COM interfaces and DLL exports - **done**: 15 integration tests
     drive the APO through the real COM interfaces, and the built DLL was loaded once from
     Python (`ctypes`) to check the exports. No registry touched; `CoCreateInstance` itself
     needs the registry, so it moves to step 3.
  3. Registration script and undo in `scripts/`; the APO loads in `audiodg.exe` and the gain
     is audible; restart of `audiosrv`. **Scripts written and dry-run checked**
     (`register-apo.ps1`, `unregister-apo.ps1`, `check-apo.ps1`, D-23). First runs on the
     AirPods endpoint (EFX): registration works, but no volume change. The APO logs its
     steps to a file (D-24); a Process Monitor trace (`trace-apo.ps1`) showed that `audiodg`
     reads our registration but searches for the DLL by bare name and never opens the
     registered full path (D-25). With the DLL in `System32` it is found but mapped
     read-only and dropped; Equalizer APO (unsigned) loads fine on the same endpoint, so
     signing is not the cause (D-26). With a VERSIONINFO resource (`build.rs`) the DLL
     loads in `audiodg`, but nothing is processed in the EFX slot, which nothing else uses
     on this PC (D-27). The first MFX test took the endpoint's audio down: the engine creates
     effect APOs with COM aggregation, which we refused (D-28); undone with
     `unregister-apo.ps1`, then aggregation support was added. The second MFX test got
     further (aggregated create, `IAudioProcessingObject`, `IAudioSystemEffects` found) but the
     engine then asked for `IAudioSystemEffects3`, which was missing (D-29, now implemented).
     The third test made `audiodg.exe` crash in its own `CSystemEffectWrapper::QIInternal`
     right after our `E_NOINTERFACE` for `IAudioProcessingObjectNotifications` (D-30, now
     implemented), but the crash stayed. Disassembly showed that the engine's wrapper relies on
     full COM aggregation (interface pointers delegating AddRef/Release/QI to the outer
     object); `aggregate.rs` was rewritten that way (D-31). The fourth test worked: no crash, the engine locked the APO at 48 kHz stereo
     float32 and ran it for two listening sessions (6096 and 1191 blocks in `apo.log`), the
     owner heard the -12 dB, and `unregister-apo.ps1` made the engine release it cleanly
     (`UnlockForProcess`, object destroyed). Loading and processing in `audiodg` work (D-32).
     A restart of `audiosrv` with the APO registered also works: the new `audiodg` loads the
     DLL on its own and locks it again, no crash (step 3 **done**).
     Second PC (desktop, HyperX Cloud 2, Equalizer APO in SFX + EFX): our APO in the **EFX**
     slot loads, locks and processes (6022 blocks, -12 dB heard, no problem), so the working
     slot differs per device (D-34); the installer will have to choose it per endpoint. It ran
     next to Equalizer APO's SFX for 82480 blocks and survived an `audiosrv` restart.
  4. Panic test with the `fault-injection` feature - **done**: `FAULT_AFTER_BLOCKS` = 1000, the
     effect panicked about 10 s after the lock; the owner heard the volume go up to the
     unprocessed level without a gap, `apo.log` shows `UnlockForProcess after 3337 blocks,
     processor mode Faulted`, and no `audiodg` crash (D-33). The normal DLL was rebuilt
     afterwards.
- **M3 done on the desktop:** decided with `/grilling` (D-35..D-40); the four steps (config,
  `Graph` and compiler with `sfx-wav-cli --config`; the `Runner`; the wiring in `sfx-apo`; the real
  test) are listed under M3 below. In `audiodg` on the desktop (HyperX Cloud 2, EFX) the owner
  edited the config while music played: changes near instant, no audio break, no trip, nothing
  leaked; 0.254 % of one core with a 2-band chain and **0.646 % with a 10-band chain** (D-43,
  D-44), inside the 1-2 % target. Not done: the laptop (MFX) was not retested with the new engine
  (the owner chose to skip it); the silence skip and the NaN bypass are covered by tests only.
  Next: M4, tray service and IPC.
- **M4 done on the desktop:** decided with `/grilling` (D-45..D-52); the seven steps are listed under M4
  below. Step 1a is written and tested without Windows (D-53): crate `sfx-ipc` (layout, mapped
  file, `poke` example as a stand-in tray) and the APO publishes its status and notices live
  values (about 64 times a second in practice); `register-apo.ps1` makes the `run` folder. Run in
  `audiodg` on the desktop and it works (D-53). Step 1b is written and tested too (D-54): live values
  move the sound with a glide, a structural one swaps the graph, levels go to the shared memory;
  run in `audiodg` on the desktop: it works (0.449 % of one core for 3 bands, no trips, nothing leaked). Step 2 is written and tested (D-55..D-57): `sfx-ipc` has the protocol and a blocking client, `sfx-tray` a pipe server (`tokio`, current user only) with `status`, `params`, `set`, `clear`, and `sfx-ctl` is the command-line client; `poke` is gone. Run on the desktop in `audiodg`: `sfx-ctl status`, `params`, `set` and `clear` work through `sfx-tray` (D-57). Step 3a is written, tested and run on the desktop (D-58): presets, `preset apply` and `save` in the tray and in `sfx-ctl`, the bundled presets, `Config::to_json` and `with_values`; the run showed a 300 ms jump back to the old file's value after `save`, fixed in the APO (the file is read when a new generation arrives). Step 3b is done and seen on the desktop (D-59): the icon (`assets/tray.ico`, a placeholder), the menu (presets with the current one checked, open folder, start with Windows, exit), a mutex for one instance, the autostart value in `HKCU\...\Run`, `logs\tray.log`, and `sfx-tray` as a GUI program in release. Step 4 is done and run on the desktop (D-60): the APO learns its endpoint ID at `Initialize` (spike of D-49: `PKEY_AudioEndpoint_GUID`), reads `config\<guid>.json` with `config.json` as the default and switches live when the file appears or goes, `run\<guid>.bin` is its shared file; the tray finds the managed endpoints in the registry, every command works on one (the named one, the Windows default, the only one), `sfx-ctl` has `--device`, `device list` and `device reset`, `tray.json` has rules per device applied at start, and the menu gets a submenu per endpoint from two on. The submenu and two endpoints at once are covered by tests only. Step 5 is done and run on the desktop (D-61; only Active sessions count, after Discord kept an Inactive one open): `sessions` reads the WASAPI sessions of an endpoint, `apprules` decides when a rule begins, switches and ends (about 3 s after the program is gone), the tray looks once a second, and the end puts back what the endpoint had before, unless its file was changed meanwhile. Step 6 is done and run on the desktop (D-62): global shortcuts from `tray.json` (`global-hotkey`) apply a preset or the next/previous one, with a balloon for the result and for errors. Step 7, the real test with HyperX Cloud 2 and the VG248 monitor registered together, passed: both endpoints ran at once, each with its own shared memory and config file; a rule for Discord applied on the monitor, where Discord had its session, and not on the HyperX; a shortcut with a `device` changed only the monitor; `device reset` on an existing file gave `config.json` back in under 2 s; a slider moved with `sfx-ctl set` glided without a click, and the menu showed a submenu per endpoint. M4 is done. Next: M5 (install service). The assumptions of D-46 and D-49 are both confirmed.
- **M5 done:** decided with `/grilling` (D-63..D-65), steps listed under M5 below. Step 1
  (spike on the desktop) is done (D-66): the DLL loads from `Program Files`, a slot value edited
  under a running graph changes nothing until `audiosrv` restarts, "Audio enhancements" off is
  `FxProperties {1da5d803-...},5` = 1. Step 2 is done (D-67): the library `sfx-install-service`
  (`install.json`, `observe`, `plan`, `add_device` / `remove_device`, the repair limiter) with a
  fake machine, 45 tests, no Windows code. Step 3 is done on the desktop (D-68): the real `System`
  on `winreg`, the CLI, and both endpoints registered by it instead of the scripts. Step 4 is done on the desktop (D-69): the
  Windows service `SfxInstallService` repaired a simulated driver update in about 2 s and writes
  `state\install-status.json`. Step 5 is done on the desktop (D-70): the tray turns that file into
  balloons and has the menu item "Open sound settings". Step 6 is done on the desktop (D-71..D-73): the conflict, crash-restart, `device repair`, `update` and `uninstall` plus
  reinstall tests pass; a real driver update on the HyperX gave it a new endpoint GUID, so the service now
  follows a device to its new endpoint, by itself, twice in one real update. The old scripts are deleted.
  Measured: the repaired slot only takes effect after an audio restart, so the service now restarts audio by itself (D-72, run on the desktop: repaired and audible again about 3 s later, the cooldown and the balloon seen). M5 is done; next: M6 (interface).
- **M6 in progress:** decided with `/grilling` (D-74, D-75): GPUI `=0.3.0` with `gpui-component
  =1.0.0`, steps listed under M6 below; step 1 (the spike) is built (`sfx-ui`: GPUI window, five draggable EQ points, light/dark/follow-Windows theme, frames per second shown; debug and `--release` builds clean, clippy and 2 tests pass) and the owner looked at it: it works well ("merge frumos"), so GPUI stays (D-74). **Step 2 is done in code** (D-76): `config_get`, `config_set` and `effect_types` in the tray, a revision that is a hash of the file, `sfx-engine::catalog`, `PipeClient` methods and `sfx-ctl config get|set` / `effect-types`; 644 tests pass; not run against the real tray on the desktop yet. **Step 3 is done** (D-77): the curve comes from `sfx-engine` (`Node::response_db`, `Band::response_db`, `ParametricEq::response_db`), and matches a real sine through the real graph within 0.05 dB; 649 tests pass. **Step 4 is done** (D-78, D-79): the library `sfx-ui` (`Chain`, `Catalog`, `Axes`, `Link`), the new `bypass` field of a node, the window now draws the engine's curve and drags through `Chain`; 676 tests pass. **Step 5 is done** (D-80): the real screens in `sfx-ui` (signal path with drag-to-reorder, bypass and remove, EQ plot with typed values, preamp and balance faders, meters, device and preset menus, notices, light and dark), the tray item "Open interface", and `examples/dev_tray.rs` to run the window without the real tray; checked by eye with screenshots against that stand-in, and the workspace tests, clippy and fmt pass. Step 6 then ran on the desktop (D-81, D-82: the engine format check and automatic node ids; the owner's verdict: it runs smoothly). **Step 7 is done** (D-83; the owner checked it on real audio). **Step 8 is done** (D-84; the owner checked it on real audio): A/B between two variants of the chain, with an estimated loudness difference. **Step 9 is done** (D-85; the owner checked the figures on real audio): CPU and latency per effect and in total, measured only while a window looks, and `MODE_FAULTED`; the spectrum before and after the whole chain is computed in the engine and shown in a panel under the editor (step 7). **Step 10 is done** (D-86; the owner tried it on the desktop and it works): undo and redo of the chain (Ctrl+Z, Ctrl+Y, two header buttons, a step per gesture, a history for each A/B variant); tests, clippy and fmt pass.
- **After M6 step 10 (D-87):** every managed device now has a config file of its own, made when it is registered (a copy of `config.json`); `device reset` gives a fresh copy instead of deleting the file. Tests, clippy and fmt pass; not yet run on the desktop (the two registered devices get their files at the service's next look, after it is updated).
- **Laptop (2026-12-26, D-89):** the current build, installed with `install` and `device add`,
  runs on the Realtek speakers in the EFX slot: the owner tested it and it works. The AirPods (MFX,
  needs `--slot mfx --replace`) were not retested. It is left installed.
- **Open questions:** the licence is decided later (the config format is decided, D-35; the UI
  framework, D-74).
- **Known gap from M1:** closed in M3 step 2 (the `Runner` skips silence) and used by the APO since step 3.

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

Decided with `/grilling` (D-35 to D-40). Steps, each building and passing the checks:

1. **Config, compiler, CLI** (`sfx-engine`, `sfx-wav-cli`): JSON `version` 1 with a `chain`,
   `Graph`, the compiler (neutral nodes, preamp merge, automatic headroom), `--config` in the tool
   - **done**: 81 tests in `sfx-engine` (28 new), 12 + 18 in the tool; `--preset`, `--gain`,
   `--balance` and `--no-headroom` are gone, the two example files use the new format.
2. **Runner** (`sfx-engine`): graph swap through two `rtrb` queues, 20 ms crossfade, bypass on
   NaN or a peak above 4.0, silence skipping, all tested without Windows - **done**: 17 tests
   (no jump larger than the fade's slope, old graph freed on the control thread, NaN and loud
   output to bypass, silent input skipped, a ringing tail never cut); behind the runner a
   10-band chain costs 31 us per block and silence 0.9 us (D-41).
3. **APO wiring** (`sfx-apo`): read and poll the file, background thread, `MXCSR`,
   `QueryPerformanceCounter` summary, log levels and rotation, ACL in the registration script
   - **done**, not yet run in `audiodg`: 35 + 17 + 1 + 1 tests in the crate, including one that
   edits the config of a running APO through the real COM interfaces (no jump, a broken file
   changes nothing, unlock stops the thread) (D-42).
4. **Real test** on the laptop (MFX) and the desktop (EFX): edit the config while music plays;
   CPU summary from `apo.log` - **desktop done** with 2 and 10 bands (D-43, D-44); the laptop
   was skipped.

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

Decided with `/grilling` (D-45 to D-52). New crates: `sfx-ipc`, `sfx-tray`, `sfx-ctl` (a small
command-line client over the pipe, kept as a debugging tool). Steps, each building and passing
the checks:

1. **`sfx-ipc` and the shared memory** (D-46, D-47, D-53). **1a done** (15 tests in `sfx-ipc`, 11 more
   in `sfx-apo`; run in `audiodg` on the desktop: the engine writes the file as LOCAL SERVICE, the
   user reads and writes it, a live value is noticed; polling is really about 64 Hz); **1b done, run in `audiodg` on the desktop** (D-54: optional `id` on nodes, `ParamChange` and
   `Effect::apply_change`, `Plan` and `Controller`, one ordered queue, levels and counters published
   to the shared memory; 132 tests in `sfx-engine`, 54 in `sfx-apo`).
   `#[repr(C)]` layout of
   `run\<endpoint-id>.bin` (version, live-value table, meters, status block, reserved space for
   the spectrum); the APO creates and opens it, a control thread polls the table every 10 ms;
   the `rtrb` queue that carries the graphs also brings precomputed coefficients to the audio thread; optional `id` on
   chain nodes in the config. First a small test that LOCAL SERVICE in `audiodg` can open the file.
2. **Pipe and minimal tray** (D-48, D-55..D-57): **done, run on the desktop (D-57).**
   `tokio` server, JSON lines, current user only; `sfx-ctl` (`status` with meters, `params`,
   `set`, `clear`); no icon yet; `sfx-tray` is a console program for now. Still open from step 1:
   `MODE_FAULTED` is never written and `cpu_permille` stays 0. (Later, D-85: `MODE_FAULTED` is
   written and the cost figures have their own words; `cpu_permille` stays unused.)
3. **Presets and icon** (D-50, D-52, D-58, D-59; 3a presets and `save` done, 3b icon and menu done): `presets\*.json`, atomic write into the config, `tray.json`,
   `tray-icon` menu, single instance, autostart option (off by default).
4. **Rules per device** (D-49, D-60) - **done, run on the desktop**: the APO finds its endpoint ID and reads
   `config\<endpoint-id>.json` (fallback `config.json`); the tray manages the endpoints that have our
   CLSID, a target for every command, `devices`, `device_reset`, rules at start, a submenu per endpoint.
5. **Rules per application** (D-51, D-61) - **done, run on the desktop**: WASAPI
   sessions on each managed endpoint, match on the exe name, first rule in the list wins, about 3 s
   delay on return, the old file put back unless it changed meanwhile.
6. **Hotkeys and notifications** (D-52, D-62) - **done, run on the desktop**:
   `global-hotkey`, balloons through `Shell_NotifyIconW`; shortcuts in `tray.json`.
7. **Real test** on the desktop with two registered endpoints - **done**: a slider moved from
   `sfx-ctl` glides without a click, and a program (Discord as stand-in) applies its preset on the
   endpoint where it plays and not on the other; submenu, shortcut with a `device` and `device
   reset` checked too.

**Rust:** `#[repr(C)]` and memory layout, atomics in shared memory, `async` with `tokio` for the
pipe server, error types (`thiserror` / `anyhow`), `Win32` message loop next to an async runtime.

## M5 · Install service

- New crate `sfx-install-service`: Windows service running as SYSTEM.
- Register the APO on chosen devices; re-register it after a driver update and notify.
- Detect "Audio enhancements" turned off and guide the user.

**Done when:** a simulated driver update (removing the registration) is repaired automatically.

Decided with `/grilling` (D-63..D-65). One crate: a library plus one `.exe` with subcommands that
replaces the `.ps1` scripts. Steps, each building and passing the checks:

1. **Spike on the desktop** - **done** (D-66): the DLL loads from `Program Files` (no System32);
   a slot value edited while a graph runs changes nothing until `audiosrv` restarts (whether a
   value written with no graph open is taken without a restart is measured in steps 3 and 6);
   "Audio enhancements" off = `FxProperties {1da5d803-...},5` = 1.
2. **Library** - **done** (D-67): `install.json` (`InstallConfig`, backup of the original slot
   per device), `observe` and the pure `plan` over the `System` trait with `FakeSystem`,
   `add_device` / `remove_device`, `Plan::limit` with `RepairLimiter` (3 repairs in 10 minutes,
   then `conflict`); 45 tests, no Windows code yet.
3. **Real registry and CLI** - **done on the desktop** (D-68): `WindowsSystem` (`winreg`),
   `install`, `update`, `uninstall`, `status`, `device list|add|remove|repair`; HyperX and VG248
   migrated from the scripts and registered by the CLI (59 tests). `update`, `uninstall`,
   `device remove` and a real `repair` are still to be run (step 6).
4. **Service** - **done on the desktop** (D-69): `windows-service`, `RegNotifyChangeKeyValue` plus
   a look every 5 minutes, the status file, `run --console`, `simulate-driver-update`; the simulated
   driver update was repaired about 2 s later, twice. No automatic restart of audio yet (step 6).
5. **Tray** - **done on the desktop** (D-70): `installwatch` reads the
   status file once a second and gives balloons for repaired / problem / enhancements off / files /
   service stopped; the menu item "Open sound settings"; the status types moved to
   `sfx_ipc::install_status`.
6. **Real test** - **done on the desktop**: conflict (4 simulations in 10 minutes → `conflict`, manual
   `device repair` and a service restart clear it) and a killed service (back in 5.6 s, repairs
   again) pass on the desktop. A real driver update changed the endpoint's GUID (D-71): the service
   now follows a device to its new endpoint and `device adopt` does it by hand (run on the
   desktop, works; the automatic path is covered by tests only). `device repair` by hand, `update` and
   `uninstall` followed by `install` and `device add` also pass on the desktop; the old scripts are
   deleted. A second real driver update was followed automatically (two GUID changes in 30 s); the new
   endpoint processed audio only after `Restart-Service audiosrv`. The service now restarts audio by itself after a repair
   (D-72: at once, 20 s apart at least, 3 in 10 minutes at most; run on the desktop, the limit of 3 by tests).
   The service now deletes the `run\<guid>.bin` of vanished endpoints (D-73, run on the desktop). `device remove` and `device add` again on the VG248: the list went to 1 device and back to 2, the service did not repair it while it was removed.

**Rust:** Windows services, `unsafe` registry and service FFI behind a safe trait, a pure planner
tested with a fake, `clap` subcommands, atomic file writes.

## M6 · Interface

- Prototype the EQ curve in the candidates from §12 (GPUI, Tauri, Slint) and choose one.
- New crate `sfx-ui`: chain editor, EQ curve, spectrum (FFT in the engine, D-83), meters,
  per-effect CPU and latency, A/B comparison.
- Talks only to the tray service.

**Done when:** a regular user can build and save a preset without touching a file.

Decided with `/grilling` (D-74, D-75). Steps, each building and passing the checks:

1. **Spike GPUI** - **done**, the owner approved it: on the desktop: a window with the EQ curve dragged with the mouse on fixed data.
   Passes if: clean build on Windows 11, 60 fps while dragging, text and DPI right, light and dark
   theme. If it fails, Slint (D-74).
2. **Pipe** - **done in code** (D-76): `config_get`, `config_set`, `effect_types`, a revision instead of a counter; tested over a real pipe, not yet against the tray on the desktop.
3. **Frequency response** - **done** (D-77): `Coefficients::magnitude_db` already existed in `sfx-dsp`; the new `response_db` on `ParametricEq`, `Band` and `Node` in `sfx-engine` gives the curve of the filters that run, tested against the real engine.
4. **`sfx-ui`, model and client** - **done** (D-78, D-79): chain state with its edits, the plot's geometry, the pipe thread (tested against a real tray server), and the `bypass` field in the config.
5. **`sfx-ui`, screens** - **done** (D-80): chain list with reorder, EQ curve, preamp, balance, presets, device
   selector, meters; "Open interface" in the tray menu. Left for later: tooltips, Escape closes menus,
   window size remembered.
6. **Real test** on the desktop: build a preset from scratch without touching a file. **Started:** the new tray and window run on the desktop and connect (HyperX Cloud 2, "Processing", meters follow the real audio); idle cost while meters move: window about 8 % of one core, tray about 5 %. The owner's test (build a preset, judge the drag feel) is pending. First finding: `bypass` did nothing because the installed DLL was older than the config format; the engine now publishes `CONFIG_FORMAT` and the window warns (D-81); the DLL must be updated with `sfx-install-service update`. Done on the desktop: after the update `bypass` works.

7. **Spectrum before and after the whole chain** - **done** (D-83): `sfx-dsp::spectrum` (4096-point FFT
   into 121 bands of 1/12 octave), a lock-free tap on the audio thread (`sfx-engine::spectrum`), the APO's
   control thread computing every 50 ms only while the tray asks (`sfx-apo::spectrum`), the pipe method
   `spectrum` and the panel under the editor (smoothing, tilt, fixed scale; hide/show). Checked with tests,
   screenshots against the stand-in tray, and on the desktop with real audio (the owner: it works).

8. **A/B between two variants of the chain** - **done** (D-84; the owner listened: it works, then asked for Cancel, added): `Config::estimated_gain_db` in
   `sfx-engine`, `sfx-ui::compare` (the two variants and the loudness difference), the "A/B" button, the
   strip with A | B, the estimate, "Done" and "Cancel", Ctrl+1 / Ctrl+2. Kept in the window only. Checked with tests,
   screenshots, and on the desktop with real audio.

9. **CPU and latency per effect, `MODE_FAULTED`** - **done** (D-85): `sfx-engine::cost` (timing tap),
   node numbers on the compiled stages, `CostSide` in the APO, the pipe method `cost`, a line under the
   header's status and a figure on each effect row; `Effect::on_fault` writes `MODE_FAULTED`. Checked with
   tests, screenshots, and on the desktop with real audio (the owner: the figures work). `MODE_FAULTED`
   itself was tested but not provoked on the desktop (needs the `fault-injection` build).

10. **Undo and redo of the chain** - **done** (D-86): `sfx-ui::history` (whole copies of the
    chain, 100 steps, merging of quick wheel turns), a step per gesture, the preset as one step, a
    history for each A/B variant, Ctrl+Z / Ctrl+Y / Ctrl+Shift+Z outside text fields, two buttons with
    tooltips in the header. Checked with tests, screenshots, and on the desktop with the release build
    (the owner: it all works).

**Left over from M6 (optional, the owner may do them later; each grilled when reached).** M6 can be
closed without them; none blocks M7.

- **Tooltips on the other icon buttons** (bypass, remove, close notice, the row handles). Undo and redo
  already have them (`Tooltip::new(..).build(window, cx)` from `gpui_component::tooltip`, in
  `history_buttons` in `view/panels.rs`); `widgets::icon_button` has none yet, so the natural change is a
  tooltip text argument there.
- **Escape closes menus** (device, preset, add effect, band type, save as). Menus are closed today by
  clicking outside (`view::close_menu`); needs a key binding and an action in the window's key context
  (see `UndoEdit` for the pattern), and it must not fire while a text field has the keyboard.
- **Remember the window size** (and maybe its position): written to a small file in the tray's
  folder or the window's own, read before `open_window` in `main.rs` (today fixed at 1120x780, minimum
  960x660). Open: where the file lives and what to do when the saved place is off-screen.

**Rust:** a second kind of GUI framework (retained state with `Entity` and `Context`), pinning a
pre-1.0 dependency, a background thread feeding the UI, a pure model behind a thin view.

## Input devices (microphones): to be decided

Noted, not decided and not scheduled; to be grilled when the owner picks it up (planned for
2026-12-22). Today everything is for outputs only: the install service and the tray read
`MMDevices\Audio\Render`, the window lists output devices, and the APO was only ever run on
render endpoints. The microphone effects (gate, compressor, de-esser, EQ in M7; RNNoise in M9)
need this first. What it needs:

- **Spike first, like M2:** does `audiodg` load our APO on a capture endpoint, which slot works
  (the capture side has its own slots), and is the sound changed? Test on the owner's microphone.
- **Install service:** list and register capture endpoints (`MMDevices\Audio\Capture`), repair
  after driver updates, follow a device to a new endpoint (D-71), the same own config file (D-87).
- **Tray:** manage capture endpoints next to render ones; rules per application probably make less
  sense for a microphone (open).
- **Interface:** a switch or a second list for inputs; the effects offered differ (no spectrum
  before/after of music, a mic chain preset).
- **Open:** one milestone of its own or the first part of M7; exclusive mode and "Communications"
  streams; the loopback case (Stereo Mix); what the first version must cover.

## M7 · Next effects

From §8, "Next" group: compressor, expander, gate; loudness levelling; crossfeed;
microphone chain (gate, compressor, de-esser, EQ). Then convolution (impulse responses)
and AutoEq headphone profile lookup.

- **Sample-rate conversion for impulse responses:** a file at another rate than the device is
  converted with good quality when it is loaded, off the audio thread. The EQ needs none: the
  APO gets and returns the same rate.
- **SIMD (AVX2, AVX-512 where available):** only where a benchmark shows it pays, with a check of
  the CPU at run time. Convolution is the first candidate; a stereo biquad gains little (two
  channels side by side, and each sample needs the one before).

## M8 · External plugins (CLAP, VST3)

- New crate `sfx-plugin-host`: CLAP (via `clack`) first, then VST3; both behind `Effect`.
- Test-load in a separate process at import; architecture check; risk warning.
- Watchdog on processing time; second instance in the interface for the plugin window.

## M9 · AI features

- RNNoise noise suppression on the microphone (the only AI on the audio path, §10). It works at
  48 kHz only: a microphone at another rate needs real-time sample-rate conversion around it (no
  allocation; its latency is declared), or stays without suppression (open).
- MCP server in the tray service exposing the app's own commands.

## R · First public release

- Choose the licence (GPL-3.0, MIT or other).
- Installer with admin rights, signed binaries.
- Check whether our unsigned DLL loads on a PC without `DisableProtectedAudioDG=1`. The laptop has
  it set (probably by Equalizer APO) and nothing of ours sets it.
- User documentation, including known limits (exclusive mode, RAW mode in call apps).
