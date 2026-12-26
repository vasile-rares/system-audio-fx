# Architecture

How the parts of the project are connected. This file describes what **exists now** and what
is **planned**, and marks each part so the two are never confused. The reasons behind the
choices are in [DECISIONS.md](DECISIONS.md); the order of work is in [ROADMAP.md](ROADMAP.md);
the full background is in [.claude/project.md](../.claude/project.md).

Last updated: every managed device owns a config file, made at registration (D-87); before that M6 step 10 (undo and redo of the chain, D-86); before that M6 step 9 (CPU and latency per effect, `MODE_FAULTED`, D-85); before that M6 step 8 (A/B between two variants of the chain, D-84); before that M6 step 7 (the spectrum before and after the chain, computed in the engine and shown under the editor, D-83); before that M6 step 5 (the screens of `sfx-ui`, D-80) and the engine format check (D-81: the APO publishes `CONFIG_FORMAT` in the shared memory, the window warns when it is older); before that M5 closed (step 6: the install service follows a device to a new endpoint, D-71, restarts audio after a repair, D-72, and cleans the shared files of vanished endpoints, D-73); before that step 5 (the tray shows the install service's news, D-70); before that step 4 (the install service, D-69); before that M4 done (step 7): the tray runs with two registered endpoints at once, each with its own config and shared memory; rules per device and per application and global shortcuts work on both (D-60..D-62). Everything checked in `audiodg` on the desktop. Everything below marked "exists" is in `crates/`.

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

The admin CLI `sfx-install-service.exe` registers the APO on chosen endpoints (D-68) and the
Windows service of the same program repairs it (D-69); it tells the tray through
`state\install-status.json`, which the tray reads once a second (`installwatch`, D-70) and
turns into balloons. When the service follows a device to a new endpoint it lists the move in
that file (`moved`); the tray moves its own per-device settings in `tray.json` (D-71). After a repair or
a follow the service restarts the Windows Audio service by itself (`restart`: at least 20 s apart, at most
3 in 10 minutes, D-72) and writes the time in the status file (`audio_restarted`), which the tray
turns into a balloon; it also deletes the `run\<guid>.bin` of endpoints that are gone (D-73). The old PowerShell scripts that did this (D-23) are deleted; only the
diagnostic `scripts/trace-apo.ps1` (Process Monitor trace of an audio restart) stays.

Four processes, each with one job (design principle 4):

| Component | Job | Runs as | Status |
|-----------|-----|---------|--------|
| APO engine | processes audio through the effect graph | DLL in `audiodg.exe`, LocalService | loads, runs and reloads its config file in `audiodg` (M3, M4 steps 1-4): `config\<endpoint-id>.json`, else `config.json` (D-60) |
| Tray service | presets, rules, hotkeys, plugins, AI, MCP | user process | M4 steps 2-7: icon and menu (presets, a submenu per endpoint when there are two or more, open folder, autostart, exit), the pipe server (`status`, `params`, `set`, `clear`, `presets`, `preset_apply`, `save`, `devices`, `device_reset`, each on one endpoint; `config_get`, `config_set`, `effect_types` for the interface, D-76), rules per device applied at start, rules per application (WASAPI sessions, once a second), global shortcuts with balloons, one instance |
| Install service | registers and repairs the APO | Windows service, SYSTEM | M5 done: the library, the admin CLI and the Windows service `SfxInstallService` (LocalSystem, automatic start) run on the desktop and repair a simulated driver update in about 2 s (D-69); the tray reads its status file and shows balloons (D-70, step 5, run on the desktop); it follows a device to its new endpoint after a driver update and restarts audio by itself after a repair (D-71..D-73, step 6, run on the desktop) |
| Interface | chain editor, EQ curve, spectrum, meters | separate user process | decided (D-74, D-75): GPUI `=0.3.0` + `gpui-component =1.0.0`, started by the tray from "Open"; talks only to the pipe (`config_get`, `config_set`, `effect_types` are planned); spike first (M6 step 1) |

## Crates

Dependencies point downwards: a crate only knows the ones below it.

```
 sfx-apo (cdylib, COM, unsafe)      sfx-wav-cli      sfx-tray  sfx-ctl  sfx-ui  ...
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
| [sfx-dsp](../crates/sfx-dsp/) | DSP building blocks; no Windows code | `Biquad`, `Coefficients`, `FilterKind`, `SmoothedValue` exist (M1) M6 step 7 added `spectrum` (`BandAnalyzer`: Hann window, in-place radix-2 FFT of 4096 samples, 121 bands of 1/12 octave from 20 Hz as dBFS; D-83). |
| [sfx-engine](../crates/sfx-engine/) | `Effect` trait, effect graph, configuration | `Effect`, `AudioBuffer`, `StreamConfig`, `ParamInfo`, `ParametricEq`, `Preamp`, `Balance` exist (M1); M3 step 1 added `Config` (JSON `version` 1: `headroom` + `chain` of `preamp`/`eq`/`balance`, parsed with `serde`, errors with `thiserror`), `Graph` (prepared chain) and `Config::compile` (limits values, drops neutral nodes, adds automatic headroom, merges preamps; D-35..D-37); M4 step 1b added the optional node `id` (D-54), `ParamChange` / `Change` and `Effect::apply_change` (prepared changes for the audio thread), `Plan` (internal: what a config boils down to, and `diff` of two plans), `Controller` + `Update` (control side: file config, live overlay, what to send), levels in the `Runner` and `Message` in its queue; M4 step 3a made `Config` serialisable (`to_json`) and added `Config::with_values` (values laid on parameter paths, for saving what is heard); M3 step 2 added `Runner` + `GraphSender` (the audio-thread side: takes new graphs through an `rtrb` queue, crossfades 20 ms, hands old graphs back to be freed on the control thread, falls back to the input on NaN or a peak above 4.0, skips silence; D-38, D-39, D-41); M6 step 3 added `response_db` on `ParametricEq`, `Band` and `Node` (the curve of the filters that run, for the interface; D-77); M6 step 2 added `catalog` (`effect_types()`: `EffectType`, `BandType`, `ParamSpec`, with ranges read from the effects' own `params()`, D-76); M6 step 4 added `bypass` on nodes (`Node::bypassed`, `set_bypassed`; D-78); depends on `sfx-dsp`, `serde`, `serde_json`, `thiserror`, `rtrb`; still no file or Windows code; wiring into the APO is M3 step 3 M6 step 7 added `spectrum` (`spectrum_tap()` gives a `TapWriter` for the audio thread, two `rtrb` rings of the mono sum before and after the chain, written only while a shared `wanted` flag is set, and a `TapReader` for the control thread; `Runner::set_spectrum_tap`; D-83). M6 step 8 added `Config::estimated_gain_db` (preamps + EQ curves + automatic headroom, averaged with equal weight per octave from 50 Hz to 10 kHz; for A/B, D-84). M6 step 9 added `cost` (`cost_tap()`: a `CostWriter` the `Runner` times blocks and effects through only while a flag is set, a `CostReader` for the control thread; `Runner::set_cost_tap`), `Graph::process_timed`, `Graph::node_of` / `effect_latency` (the compiler records the config node of each stage) and `Effect::on_fault` (D-85). |
| [sfx-wav-cli](../crates/sfx-wav-cli/) | process WAV files with the engine's JSON config, offline | exists (M1, config since M3); binary + library, uses `sfx-engine` (`Config::parse` + `compile`), `--config` only |
| [sfx-apo](../crates/sfx-apo/) | the APO: COM glue, panic boundary, config file and watcher | M3 step 3 added `engine` (`EngineEffect`: reads `%ProgramData%\system-audio-fx\config\config.json` when the stream is locked, a watcher thread polls it every 500 ms and hands new graphs to the `Runner`; a broken or removed file keeps the last graph; the thread is joined at unlock), `fpu` (`MXCSR` flush-to-zero around each block, inline asm, x64), `timing` (`QueryPerformanceCounter` summary logged at unlock), `paths`, and leveled logging with rotation (D-42); the fixed -12 dB spike gain is gone. M2 part: `processor` (safe: format check, `Preamp` -12 dB, panic caught, sticky bypass), `com` (the four APO interfaces, unsafe), `aggregate` (a full aggregable COM object: inner `IUnknown` plus delegating interface slots, which `audiodg` requires, D-28/D-31) and `dll` (`DllGetClassObject`, `DllCanUnloadNow`) exist; depends on `sfx-engine` and `windows` (feature `Win32_System_Performance` added); M4 step 1a added `live` (`LiveLink`: opens `run\default.bin`, publishes stream format and mode, heartbeat, counts the live values the tray writes; the watcher thread looks every 10 ms, D-53) and depends on `sfx-ipc`; step 1b made the watcher a `ControlLoop` (file every 500 ms, shared memory every 10 ms: live values to the `Controller`, whole graphs or prepared changes to the `Runner`; a new `generation` drops the live values) and `Publisher` writes the levels, `blocks`, `swaps` and mode from the audio thread; `build.rs` + `sfx_apo.rc` embed a VERSIONINFO resource into the DLL; registered by `scripts/` on one endpoint for the spike (slot EFX, SFX or MFX, `-Slot`); `audiodg` loads it and processes audio in the MFX slot, survives an `audiosrv` restart and a panic in the effect (bypass) (D-27, D-31..D-33); the EFX slot is not run on the laptop but works on the desktop (HyperX Cloud 2, D-34); M4 step 4 added `endpoint` (reads `PKEY_AudioEndpoint_GUID` from the data given to `Initialize`), `paths::EndpointFiles` (`config\<endpoint-id>.json` then `config.json`, and `run\<endpoint-id>.bin`, filled in by `Initialize` through a `OnceLock`) and made `ConfigReloader` follow the first of several candidate files (D-60) M6 step 7 added `spectrum` (`SpectrumSide`, ticked by `LiveLink`: a moved request counter in the shared memory keeps the tap on for one second; while on, the control thread runs the analyzer every 50 ms and writes the bands and a sequence number into the spectrum words; the version word says the engine has it; D-83); depends on `sfx-dsp`. M6 step 9 added `cost` (`CostSide`, ticked by `LiveLink` like the spectrum's: a moved request counter keeps timing on for two seconds, every 500 ms the shares of a core are written as parts per million) and `Publisher::mark_faulted`, called through `Effect::on_fault` when the processor catches a panic, which writes `MODE_FAULTED` (D-85). |
| `sfx-ipc` | shared memory layout (`run\<endpoint-id>.bin`: live-value table, meters, status; D-46, D-47), pipe protocol (JSON lines; D-48) | M4 step 1a: `layout` (all-atomic `#[repr(C)]` block, `LiveTable`, `LiveCursor`, `key_hash`), `mapping` (`SharedFile` over `memmap2`), `SharedFile::open_existing` (never creates); step 2 added `protocol` (JSON lines: `Hello`, `Request`, `Response`, `StatusResult`, error codes; D-55), `paths` (`ProgramData` folders, `PIPE_NAME`) and `client` (blocking `PipeClient` over `std::fs`); step 3a added the preset types of the protocol and `paths::presets_dir` / `tray_path`; depends on `memmap2`, `serde`, `serde_json`, `thiserror`; step 4 added the optional `endpoint` of a `Request`, the methods `devices` and `device_reset`, `EndpointStatus::name`, `paths::normalize_endpoint_id` (the one GUID form used in file names), `endpoint_config_path`, `APO_CLSID` and `PipeClient::with_endpoint` (D-60); M6 step 2 added the methods `config_get`, `config_set`, `effect_types`, their types, the codes `bad_config` and `config_changed` and the `PipeClient` calls (D-76); M5 added `files` (`write_atomic`), `log` (the file logger, `Level`, `Logger`), `install_status` (the types of `state\install-status.json`, shared by the install service that writes it and the tray that reads it; D-69, D-70) and the paths `install_dir`, `install_path`, `backup_dir`, `state_dir`, `install_status_path` M6 step 7 added the `spectrum` method, `SpectrumResult`, `PipeClient::spectrum` and the layout of the spectrum words (request, version, sequence, 121 input bands, 121 output bands; `LAYOUT_VERSION` unchanged; D-83). M6 step 9 added the `cost` method, `CostResult` and `PipeClient::cost`, and the cost words of the layout after the spectrum's (request, version, sequence, total, worst block, block length, latency, then three words per stage; D-85). |
| `sfx-tray` | tray service: pipe server (`tokio`), presets, rules per device and per application, hotkeys, notifications; `tray-icon`, `global-hotkey`, `windows` (D-48..D-52) | M5 step 5 added `installwatch` (pure: `InstallWatch::look(status, now)` compares the install service's `StatusFile` with the last one and gives `Notice`s: repaired, problem, enhancements off, files, service stopped), `Locations::install_status`, `App::install_notices` (called by the loop of `gui` once a second, balloon + `tray.log`), the menu items "Open interface" (`Action::OpenInterface` → `Outcome::Launch(sfx-ui.exe next to the tray)`, one window at a time, D-80) and "Open sound settings" (`Action::OpenSoundSettings` → `Outcome::OpenUri("ms-settings:sound")`, opened with `explorer`) (D-70); M4 step 5 added `sessions` (`SessionSource`: the exe names with a live WASAPI session on an endpoint; `SystemSessions`, `FixedSessions` and `NoSessions`), `apprules` (pure: which rule wants an endpoint, and a `Machine` with a passed-in clock that says begin, switch or end), `begin_rule` / `end_rule` in `service` (the old file kept in `tray.json` as `rule_base`) and `App::tick`, called by the loop of `gui` once a second (D-61); M4 step 4 added `devices` (`DeviceSource`: the managed endpoints from a read-only scan of `MMDevices\...\Render`, and the Windows default device through `IMMDeviceEnumerator`; `SystemDevices`, and `FixedDevices` / `NoDevices` for tests), a target for every command in `service` (the named endpoint, the default device, the only one, or the shared `default` files), `devices` and `device_reset`, `apply_rules` at start, `tray.json` with `devices` and `rules`, and a menu with a submenu per endpoint (D-60); M4 step 3b added `menu` (the model of the menu and the item ids), `app` (what a click does), `instance` (the mutex), `autostart` (`HKCU\...\Run`), `log` (`tray.log`) and `gui` (`tray-icon`, the message loop on the main thread); `main` is now a GUI program in release and shows the icon from `tray.rc` / `assets/tray.ico`; depends also on `tray-icon` and `embed-resource` (build); M4 step 3a added `presets` (`PresetStore`: the folder `presets\`, name check, the bundled presets written on the first start), `state` (`TrayState`: `tray.json`, the last preset applied), `files` (`write_atomic`: temp file + rename) and the commands `presets`, `preset_apply`, `save` in `service` (with `Locations`: where the tray's files are); M4 step 2: `service` (the commands, blocking, checks `set` against `Config::live_paths`), `server` (`tokio` on a thread of its own, one task per connection), `security` (DACL for the current user, the `unsafe` Win32 calls), a console binary that runs until Ctrl+C; depends on `sfx-engine`, `sfx-ipc`, `tokio`, `windows`; M4 step 6 added `hotkeys` (pure: which shortcuts `tray.json` asks for, what each means, `next` / `previous` going round), `notify` (balloons through `Shell_NotifyIconW`, finding the icon's id), `App::press`, and in `gui` a `GlobalHotKeyManager` that lives on the message-loop thread (D-62) M6 step 7 added the pipe method `spectrum` (bumps the request counter, returns version, sequence and the bands; `version: 0` for an engine without it; D-83). M6 step 9 added the pipe method `cost` (like `spectrum`: bumps the counter, reads the words; D-85). |
| `sfx-ctl` | command-line client over the pipe, for testing and debugging (D-45) | exists (M4 step 2; M6 step 2 added `config get`, `config set <file> --revision`, `effect-types`, and depends on `sfx-engine` to print the catalogue): `status [--json]`, `params`, `set <path> <value>`, `clear`, `--pipe`; step 3a added `preset list|apply <name>` and `save [name] [--force]`; step 4 added `--device <guid>` (before or after the command), `device list` and `device reset`, and `status` shows each endpoint's name; `clap` + `anyhow`; replaces the `poke` example |
| [sfx-install-service](../crates/sfx-install-service/) | registers the APO on chosen devices and repairs it (D-63..D-65); one library and later one `.exe` with subcommands | M5 step 6 added `adopt` (`learn_identities`, `find_successors`, `adopt`, `follow`, `move_settings`: a managed device whose endpoint was replaced by a driver update is registered on its new endpoint and its `config\<guid>.json` moved), `Identity` and `moved` in `install.json`, `System::render_endpoints` / `identity`, `device::adopt_device`, the command `device adopt <old> <new>`, and `Checker` saves `install.json` when it learns or follows (D-71); M5 steps 2-3: `slot` (`Slot`, `SlotValues`), `config` (`install.json`), `system` (the `System` trait and `observe`), `plan` (`plan`, `Plan::limit`, `apply`), `device` (`add_device`, `remove_device`), `limiter` (`RepairLimiter`), `fake` (`FakeSystem`); step 3 added `layout` (`Program Files\system-audio-fx\sfx_apo.dll` and the source copy in `bin\`), `winsys` (`WindowsSystem`: the real `System` on `winreg`, no `unsafe` of ours; the registry root is a parameter for tests), `audio` (stop and start `audiosrv` with `net` / `sc`), `setup` (folders with their permissions through `icacls`, `reg export`), `report` (the text of `status`) and the binary `sfx-install-service.exe` (`install`, `update`, `uninstall`, `status`, `device list/add/remove/repair`); depends on `sfx-ipc`, `winreg`, `clap`, `anyhow`; step 4 added `status` (`StatusFile`, `state\install-status.json`), `checker` (one look: read, observe, repair, write the status; generic over `System`), `watcher` (the only new `unsafe`: an event and `RegNotifyChangeKeyValue` with `WaitForMultipleObjects`), `daemon` (the loop: a look at the start, after each registry change with a 2 s debounce, and every 5 minutes), `winservice` (`windows-service`: the entry, create, start, stop, delete) and the subcommands `run [--console]` and `simulate-driver-update`; the logger now lives in `sfx-ipc::log` (D-69) |
| `sfx-ui` | interface (M6 steps 1 and 4 done): a library with `catalog` (the tray's effect types with ranges), `chain` (the config being edited, its edits and whether each is `Live` or `Structure`), `plot` (`Axes`: Hz/dB to pixels, handle picking) and `link` (one thread with the blocking pipe client: connect and reconnect, load, meters about 20 times a second, a look for changes by others twice a second, coalesced live values; D-79), and a GPUI binary: `view` (state, events from the link, edits, drags, typed values), `view/panels` (header, signal path, editors), `view/paint` (the plot on a canvas), `theme` (the two colour sets), `widgets`; `examples/dev_tray.rs` is a stand-in tray for looking at the window; also: a pure model (chain state, EQ curve, Hz/dB to pixels) and a thin GPUI view; blocking `sfx-ipc` client on a background thread; will use `sfx-dsp` for the curve (D-75) | M6 steps 1-5 done: the window shows the signal path, the EQ editor, preamp and balance, meters, device and preset menus (D-80); the tray starts it from "Open interface"; not yet run against the real tray M6 step 7 added `spectrum` (per-band smoothing, tilt, the fixed scale, `waiting`), `Command::Spectrum` / `Event::Spectrum` in `link` (asked about every 50 ms only while the panel is on), and the panel under the editor of every effect (`view/panels.rs`, `view/paint.rs`; D-83). M6 step 8 added `compare` (`Compare`: the heard variant is the chain being edited, the other waits and is swapped in; the loudness difference B minus A), `Chain::swap_config`, the "A/B" button, the strip under the header and the actions `UseA` / `UseB` (Ctrl+1 / Ctrl+2, which needed a focus handle on the root view; D-84). M6 step 9 added `cost` (figures as percent and ms, staleness, levels, a share per config node), `Command::Cost` / `Event::Cost` in `link` (asked about twice a second), the line under the header's status and the figure on each effect row (D-85). M6 step 10 added `history` (`History`: whole copies of the chain with the selection, 100 steps, redo, merging of quick steps of one kind; the A/B variant that is not heard keeps its own in `Compare`), the actions `UndoEdit` / `RedoEdit` (Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z, in the key context `SfxWindow && !Input`), two buttons with tooltips in the header and a mark taken before each gesture in `view` (D-86). |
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
  directly: UI → tray service (named pipe) → shared memory → engine. *(exists, M4, D-46..D-48)*
  One memory-mapped file per endpoint; the tray writes overlay values, a control thread in the
  APO polls them every 10 ms and sends precomputed coefficients to the audio thread through a
  the same lock-free queue as the graphs, in order (D-54); a structural change makes a full graph swap instead. The tray saves the
  overlay to the config about 1 s after the last change and raises a `generation`; the APO then
  drops the overlay.
- **Per endpoint (M4 step 4, D-49, D-60; per-application rules are step 5, D-51):** the APO
  reads `config\<endpoint-id>.json` and falls back to `config.json`, and notices when the file
  appears or goes. Since D-87 every managed device has its own file (made by `device add`, `device
  adopt` and the install service's look, in `sfx_ipc::own_config`), so the fallback is only a safety net. The tray applies a preset to an endpoint by an atomic write of that file; a rule
  of `tray.json` does it at start for an endpoint that has no file yet. Every command works on one
  endpoint: the named one, else the Windows default device, else the only managed one.
- **Per application (M4 step 5, D-51, D-61):** once a second the tray's loop asks Windows for the
  audio sessions of the endpoints a rule can apply to. A rule `{app, preset}` that matches writes
  its preset into the endpoint's own file (the old text goes to `tray.json`), and about 3 s after
  the program is gone the old text is put back, unless the file changed meanwhile.
- **Shortcuts (M4 step 6, D-62):** the tray registers the `hotkeys` of `tray.json` with Windows when
  it starts; a press applies a preset (named, next or previous) to a device, and a balloon on the
  tray icon says what happened or why it did not.
- **Changing the chain:** the service writes the config and signals; a background thread in
  the engine builds the new graph and swaps it between blocks; the old one is freed off the
  audio thread.
- **Failure:** any error, panic, NaN or severe clipping makes the engine bypass the chain.
  Panics are caught at the COM boundary in `sfx-apo`.

## Audio thread

`Runner::process` and everything it calls: no allocation, locks, I/O, logging or panicking
paths; graphs reach it and leave it only through two lock-free queues. Details in
[crates/CLAUDE.md](../crates/CLAUDE.md). The "no allocation" part is checked: the tests
[alloc.rs](../crates/sfx-apo/tests/alloc.rs) and [com.rs](../crates/sfx-apo/tests/com.rs) count
allocator calls on the processing thread and fail on the first one (D-88).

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
