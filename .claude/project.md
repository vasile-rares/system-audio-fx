# Project context

A text version of [system-audio-fx-overview.pdf](../docs/system-audio-fx-overview.pdf)
(§ numbers refer to it), kept for Claude so the PDF doesn't need to be read every time. It
describes current thinking, not a fixed specification: when the owner changes an idea, update
this file (and the PDF's ideas are then superseded). The step-by-step plan lives in
[docs/ROADMAP.md](../docs/ROADMAP.md).

## What it is (§1-2)

A Windows app that applies an EQ and a chain of other effects to everything the PC plays or
records, in real time. Runs from the tray, near-zero CPU, window only opened to change
something. Plugs into the Windows audio engine as an APO, like Equalizer APO, but adds: an
interface for regular users, automatic repair after driver updates, modern built-in effects,
VST3/CLAP plugin loading with safeguards, optional AI features. Free, open source, no
commercial goal. Audience: headphone/speaker correction, gamers, streamers, mic cleanup,
and developers writing effects.

## Goals and scope (§3)

In the first complete version: live effects on outputs and microphone; about 5 ms or less
added latency and 1-2 % of one core for a typical chain; tray-based, UI is a separate process
that only exists while open; solid built-in effects (EQ → dynamics → spatial); VST3/CLAP
loading with risk warnings; a few optional AI features; readable, contributor-friendly code.

Out of scope for v1: editing audio files, store/payments, Equalizer APO `config.txt`
compatibility, different effects per application, macOS/Linux, a kernel-mode driver.

## Design principles (§3, in priority order)

1. Audio never stops because of this app: the engine works without the rest of the app,
   and on any error falls back to bypass.
2. Negligible cost beats zero cost: a simple solution with a couple of ms beats a complex one.
3. Every effect, built-in or external, goes through the same `Effect` interface.
4. Each process does one job: engine processes, service manages, interface displays.
5. DSP code doesn't know it runs inside Windows (testable anywhere, portable to another host).
6. Anything heavy or risky is opt-in: AI, external plugins, expensive effects.

## Audio path (§4)

Apps → `audiodg.exe` (SFX per stream → mixer → EFX per device) → driver. The APO registers in
the SFX/EFX slots and processes blocks in place, so the mechanism adds no latency of its own.
Chosen over a virtual audio device (no extra buffer, no signed kernel driver); the cost is
no reliable per-app effects and a crash affects all system audio. The engine stays
independent of the APO host so a virtual-device mode can be added later.

## Architecture (§5)

| Component | Job | Runs as | If it stops |
|-----------|-----|---------|-------------|
| APO engine | processes audio through the effect graph; reads its own config | DLL in `audiodg.exe`, LocalService | Windows restarts the audio engine |
| Tray service | presets, per-device/per-app rules, hotkeys, plugin management, AI, MCP | user process, starts with session | audio continues with last saved config |
| Install service | registers the APO, repairs it after driver updates | Windows service, SYSTEM | only automatic repair stops |
| Interface | chain editor, EQ curve, plugin windows, spectrum (FFT in the engine, D-83), meters, A/B | separate process from the tray | nothing |

Communication: the config file on disk (in `ProgramData`, own versioned format) is the source
of truth; the service writes it, the engine reads it. Live parameters go to the engine and
meters/spectrum samples come back through shared memory, so the audio thread never waits.
The interface talks only to the service, over a named pipe. Files and shared memory need
explicit permissions for LocalService.

M4 choices (D-45..D-52, details in [docs/DECISIONS.md](../docs/DECISIONS.md)): one
memory-mapped file per endpoint under `ProgramData\system-audio-fx\run`; live values are an
overlay that the tray saves to the config after a short delay; a pipe with JSON lines
(`tokio`), open only to the current user; one config file per endpoint; presets in the
engine's own format; application rules match on the exe name and the first rule in the list
wins (effects still apply to all audio, only the preset changes).

## Runtime flows (§6)

- Startup: audio engine loads the APO → APO reads config, builds the graph. Tray connects to
  shared memory. UI doesn't start unless opened.
- Moving a slider: UI → service → shared memory → engine picks it up at the next block and
  glides to it. Spectrum: the engine computes it (FFT on a control thread, bands into shared memory) only while the window asks for it.
- Changing the chain/preset: service writes config and signals; a background thread in the
  engine builds the new graph, swaps it atomically between blocks, frees the old one off
  the audio thread.
- Driver update: install service notices, re-registers, restarts the audio engine, tray notifies.
- Starting a game: tray sees the WASAPI session, applies the matching preset; previous one
  returns afterwards. Effects still apply to all audio.
- Importing a plugin: format/architecture check, test load in a separate process, risk
  warning; engine loads the processing instance, UI loads a second one for the window.

## Audio engine (§7)

Rules for the audio thread: no allocation, locks, system calls or file reads; denormals
flushed; coefficients recomputed off the audio thread; parameters interpolated; panics
caught at the COM boundary; NaN or severe clipping → bypass.

Cheap optimisations: graph compiler drops neutral nodes and merges gain stages; automatic
headroom (preamp lowered by the largest EQ boost); skip processing during silence after
tails die out; SIMD across channels, native float32; declared latency reported to Windows;
UI shows CPU and latency per effect.

## Built-in effects (§8)

Each effect declares its latency.
- Core: parametric and graphic EQ; preamp with automatic headroom + protection limiter;
  balance, channel mixer, delay; convolution (impulse responses).
- Next: compressor/expander/gate; loudness levelling; crossfeed; mic chain (gate,
  compressor, de-esser, EQ).
- Later: virtual surround (HRTF); bass enhancement/exciter; stereo widener, room reverb;
  dynamic EQ; neural noise suppression (mic only).

Chain UX: drag to reorder, one-click bypass, A/B presets, spectrum before/after, gain
reduction display, automatic preset switching per device or per application, AutoEq
headphone profile lookup, global hotkeys, safe mode on severe clipping or invalid values.

## Plugins (§9)

One `Effect` trait for everything (sketch: descriptor, params, latency_samples, prepare,
set_param, process, save_state, load_state). CLAP and VST3 (both MIT-licensed SDKs) via
adapters. Problems inside `audiodg.exe`: LocalService can't see the user's `%APPDATA%`
(licences/settings), no plugin windows there (UI hosts a second synced instance), a plugin
can crash or hog CPU (watchdog bypasses it), architecture must match. Plugins in the
standard CLAP/VST3 folders are detected automatically.

## AI (§10)

Only where classic DSP can't do the job; lives in the tray service and loads only when
enabled. Worth it: mic noise suppression (RNNoise first: small, C, no deps; DeepFilterNet
later), control through AI assistants via an MCP server exposing the app's own commands.
Later: dialogue enhancement for films, speech/music content recognition. Not worth it:
generic "AI enhancement", AI-generated headphone presets, AI room correction/loudness.
A large runtime (e.g. ONNX Runtime) inside `audiodg.exe` is too risky.

## Technology (§11)

Rust with Windows COM audio APIs; own SIMD DSP; CLAP/VST3 hosting; shared memory + command
channel for IPC; UI in GPUI (D-74); small local AI models; Windows installer with
admin rights and signed binaries. Code split into small modules: DSP, engine, effects,
Windows integration, services, plugin hosting, interface.

## Settled vs open (§12)

Settled: UI in GPUI (D-74, spike first, Slint as plan B); APO rather than virtual driver; engine and services in Rust; live system-wide
effects only; small rather than zero latency; free and open source; Windows 11 first.

Open, decided when reached: licence (GPL-3.0, MIT…,
before first public release); external plugins in-engine with watchdog vs separate process;
own WASM plugin SDK; config format and Equalizer APO import; RNNoise vs DeepFilterNet;
zero-latency effect variants; ARM64 and Windows 10 support.

## Known challenges (§13)

- Microsoft could restrict third-party APOs (Windows 11 requires CAPX APIs for APOs shipped
  with new drivers) → verify loading a custom APO on Windows 11 first ([roadmap](../docs/ROADMAP.md) M2).
- Driver updates remove the registration → install service repairs it.
- "Audio enhancements" disabled → APO does nothing; detect and guide the user.
- Exclusive mode bypasses APOs; call apps may use RAW mode → document it.
- A crash in `audiodg.exe` stops all audio → catch errors, bypass, plugins opt-in.
- Antivirus may flag a DLL in a system process → signed binaries.

## Ideas for later (§14)

Equalizer APO `config.txt` import; sandboxed WASM plugin SDK; curated plugin list as a
GitHub repo of manifests; dialogue enhancement; room correction with a measurement mic;
virtual-device mode for per-app effects.
