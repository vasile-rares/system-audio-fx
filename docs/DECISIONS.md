# Decisions

Why X was chosen over Y, in a few lines per decision. Newest decisions go at the end of their
section. When a decision changes, don't delete it: mark it **Superseded by D-nn** and add the
new one, so the reasoning stays traceable. Context: [ARCHITECTURE.md](ARCHITECTURE.md),
[ROADMAP.md](ROADMAP.md).

Format: **Decision** - *chosen* over *alternative*. Why. Cost / when to revisit.

## Settled

### D-01 · APO instead of a virtual audio device
Chose an Audio Processing Object over a virtual audio driver. An APO adds no extra buffer
and needs no signed kernel driver. The cost: no reliable per-app effects, and a crash
affects all system audio. The engine stays independent of the APO host, so a virtual-device
mode can be added later. Risk to check first: M2 (does Windows 11 load a custom APO?).

### D-02 · Rust instead of C++
Engine, services and interface are written in Rust. Memory safety matters in a DLL loaded
into a system process, and the owner wants to learn Rust. Cost: the COM/APO ecosystem is
thinner than in C++, so some `unsafe` FFI is expected, kept in the platform crates.

### D-03 · Audio never stops because of this app
On any error the engine falls back to bypass; the engine works without the rest of the app.
This ranks above features and above performance. It is why panics are caught at the COM
boundary and why plugins are opt-in with a watchdog.

### D-04 · Small latency over zero latency
About 5 ms or less of added latency is accepted for simpler, more robust code. Zero-latency
variants of effects are left as an open option for later. Each effect declares its latency
and the engine reports the total to Windows.

### D-05 · Config file is the source of truth; shared memory for live data
The versioned file in `ProgramData` holds the state (survives restarts, readable if the
service is dead). Shared memory carries only live parameters and meters, so the audio thread
never waits on anything. Alternative rejected: everything over a pipe, which could block.

### D-06 · One `Effect` trait for everything
Built-in effects and CLAP/VST3 plugins share one interface, so the graph, bypass and
latency logic exist once. Cost: plugin adapters must hide format differences.

### D-07 · Two crates first: `sfx-dsp` and `sfx-engine`, platform-free
DSP and the effect interface have no Windows code, so they are testable anywhere and usable
in an offline WAV tool. Chose a workspace of small crates over one big crate: enforces the
boundary at the dependency level instead of by discipline.

### D-08 · Windows 11 x64 first
Windows 10, ARM64, macOS and Linux are out of scope for v1. Supporting more targets would
slow the APO spike, which is the biggest risk.

### D-09 · Free and open source, no commercial goal
Built by one person for the community. The licence itself is still open (see below).

### D-10 · Audio block = borrowed interleaved `f32` slice
`AudioBuffer<'a>` wraps the host's `&mut [f32]` (`L R L R ...`) plus a channel count; it owns
and copies nothing. Chose this over planar buffers (one slice per channel) because the APO
and WAV files both deliver interleaved data, so there is no conversion on the audio thread.
Cost: CLAP/VST3 want planar, so their adapters (M8) convert. Revisit if most effects end up
needing per-channel processing.

### D-11 · Biquads: RBJ cookbook, Direct Form II Transposed, `f64` inside
Coefficients and filter state are `f64`; samples stay `f32` at the edges. Chose this over
`f32` state because low-frequency filters (tens of Hz at 48 kHz) lose precision in `f32`,
and `f64` costs little at EQ sizes. Chose the cookbook formulas over the `biquad` crate to
learn them and to keep full control of NaN handling and denormals. Invalid parameters give
an identity filter, never a panic. Revisit if the benchmark (M1) shows the cost matters.

### D-12 · Parameter smoothing: fixed-length linear ramp
`SmoothedValue` glides to a new target along a straight line over a set time (about 10 ms)
and ends exactly on it. Chose this over a one-pole exponential smoother: that one never
reaches the target and its tail decays toward denormals, while a ramp has a known length
and nothing left to clean up. Cost: a retarget restarts the full ramp length from the
current value. Used for plain values such as gain; the EQ does it differently (D-13).

### D-13 · EQ: glide the biquad coefficients, not the parameters
When a band parameter changes, the new coefficients are computed once and the `Biquad`
moves its five coefficients in a straight line to them over 10 ms (additions only per
sample). Chose this over smoothing frequency, gain and Q and recomputing coefficients every
few samples, which puts `sin`, `cos` and `powf` on the audio thread. Linear interpolation is
safe: the stability region of a biquad is a triangle (convex), so every point between two
stable filters is stable; a test checks this on extreme pairs. Cost: the filter in between
is not exactly "peaking at an in-between gain", which is inaudible in 10 ms. Open: `set_param`
still does the trigonometry; until M3 routes changes through a non-audio thread it must not
be called from the audio thread. Also: `ParametricEq` bands have a fixed type (peaking,
shelf, pass) and live frequency, gain and Q; gain is ignored on low/high-pass bands.

### D-14 · `sfx-wav-cli`: a library plus a thin binary, temporary JSON preset
The tool's logic (preset parsing, streaming WAV processing) lives in `lib.rs` and
`main.rs` only parses arguments and prints, so everything is unit-testable and a few tests
also run the real binary. It streams the file in 512-frame blocks and writes the same sample
format as it read. Libraries: `hound` (WAV), `serde` + `serde_json` (preset), `clap`
(arguments), `anyhow` (errors with context in an application crate). The JSON preset format
is **provisional**: it only has to drive the EQ for now, and the real config format is
decided in M3 (open decision below). Unknown fields and band types are errors, not ignored,
and values outside the EQ's ranges are limited with a warning. Alternative rejected:
reading the whole file into memory (simpler, but long files would not fit).

### D-15 · Automatic headroom: a separate preamp, sized from the EQ's combined peak
`Preamp` is its own effect (a smoothed gain in dB). `ParametricEq::headroom_db` finds the
highest point of the bands' **combined** response curve (DC, Nyquist, each band centre and a
2048-point log grid) and the tool sets the preamp to minus that. Chose this over "minus the
largest single band gain": bands in series add up (two +6 dB bands at one frequency give
+12), and a high-pass with Q = 5 rings by about +14 dB with no gain setting at all. Over a
limiter: a limiter changes the sound and is a separate, later feature (the "protection
limiter"). Cost: it is the worst case for a full-scale sine at the peak frequency, so
music is often a few dB quieter than strictly needed. In the CLI the chain is a plain list
(`Vec<Box<dyn Effect>>`, preamp then EQ); the real effect graph comes in M3. The preamp
range is -60 to +24 dB, so an EQ boosting more than 60 dB in total is not fully covered.

### D-16 · Gain is the preamp; `Balance` only turns the opposite side down
The roadmap's "gain/balance" became one new effect, `Balance` (-1 left to +1 right); the
gain stage already exists as `Preamp`, so the tool adds `--gain` to the preamp instead of a
second gain effect. This also lets the user win back the volume that headroom took. Balance
attenuates the opposite channel linearly in amplitude and never boosts (+0.5 gives -6 dB on
the left, +1 silences it). Rejected: an equal-power pan law (made for panning a mono source,
it would lower the centre by 3 dB) and a dB-law fader. Only channels 0 and 1 are affected;
mono and the other surround channels pass through, and the tool warns on a mono file.
Revisit if surround balance (front/back) is wanted.

### D-17 · Benchmarks: criterion, one 10 ms block, setup not timed
`crates/sfx-engine/benches/effects.rs` times one block of 480 stereo frames (the usual APO
period) on reproducible noise, with a fresh copy of the input per run (the copy is outside
the timing, so repeated runs cannot grow the signal). Criterion without its default features
(no plotters, no HTML reports): text output only, faster to build. Alternative rejected:
timing a loop of many blocks by hand, which gives no statistics or outlier detection. The
measured cost is in [ARCHITECTURE.md](ARCHITECTURE.md). One result changes how D-13 reads:
`set_param` costs 47 ns and one gliding block only 7.6 us more than a steady one, so
recomputing coefficients on the audio thread would have been affordable too; D-13 stands
because it keeps the audio thread's work predictable, not because it saves CPU.

### D-18 · APO written directly with the `windows` crate, not `tympan-apo`
The APO's COM interfaces (`IAudioProcessingObject`, `...RT`, `...Configuration`,
`IAudioSystemEffects`) are implemented by hand with `windows` + `#[implement]`. Rejected
`tympan-apo`: one release (0.1.0, May 2026), 72 downloads, one author, and it would sit inside
`audiodg.exe` where a bug stops all audio (D-03). Writing it directly also teaches what each
method does. Cost: about 300-400 lines of `unsafe` glue that a framework would hide.
Revisit only if the direct approach blocks M2; `tympan-apo` stays as reading material.

### D-19 · M2 test setup: EFX slot, "Headphones" endpoint, script registration
The spike registers as the **EFX** (post-mix) APO, one instance per device, which matches
"system-wide"; SFX is the fallback if EFX does not load. Test device: the "Headphones" endpoint
(only Microsoft's own effect); "Speakers" is avoided (Dolby, Elevoc and probably Equalizer APO
share it) and Equalizer APO stays installed. Registration is a PowerShell script in `scripts/`
that backs up every value it changes to disk first, plus an undo script; it is rewritten in
Rust inside the install service in M5. The DLL is copied by the script to
`C:\Program Files\system-audio-fx\` (LocalService must read it, and `audiodg` locks it while
loaded, so the script stops `audiosrv` first). Signing: try the unsigned DLL first (HVCI and
Secure Boot are off on the dev machine); test-signing only if `audiodg` refuses it.
Rejected: a Rust registration tool now (more code than a go/no-go spike needs).

### D-20 · M2 "go / no-go": the bar and the fallback
Go: a gain set in code is audible on the test device, a deliberate panic never takes the audio
engine down, and the APO survives a restart of `audiosrv` - on the dev machine, test-signing
allowed. A real code-signing certificate is a risk noted for the release milestone, not a
reason for no-go. On no-go we stop and run `/grilling` again; no plan B is chosen in advance
(D-01 already rejected the virtual device once). Rejected: "go only without test-signing",
which would block the project on something a certificate solves.

### D-21 · `sfx-apo`: safe `processor`, thin unsafe `com`, `dll` exports; panics stop at the boundary
The crate has three modules: `processor` (safe, holds the effect, the format check and the
panic-to-bypass state, tested with `cargo test` without Windows), `com` (the unsafe
interface glue) and `dll` (`DllGetClassObject` and friends). `Processor` wraps `process` and
`prepare` in `catch_unwind`; the first panic sets a sticky atomic flag and every later block
passes through unchanged until the APO instance is recreated. Accepted formats: float32
interleaved, any sample rate, 1-8 channels; anything else means bypass, never an error that
stops audio. The spike's effect is `Preamp` at a fixed -12 dB (proves `sfx-engine` runs inside
the DLL; -12 dB is clearly audible and cannot clip). A deliberate panic is triggered only by
the Cargo feature `fault-injection`, off by default, so test code never ships. Logging from
`audiodg.exe` is `OutputDebugStringW` from lifecycle methods only, never from `APOProcess`;
file logging waits for the ProgramData permissions in M3. Known gap: the block in which a panic
happens is left half processed; NaN and clipping detection are M3.

## Open

Decided when the roadmap reaches them; ask the owner first.

- **UI framework:** GPUI, Tauri or Slint. Prototype the EQ curve in each (M6).
- **Licence:** GPL-3.0, MIT or other. Before the first public release; until then GPL code
  is read-only reference.
- **External plugins:** in the engine with a watchdog, or in a separate process (M8).
- **Config format:** own format vs Equalizer APO import (M3).
- **Noise suppression:** RNNoise vs DeepFilterNet (M9).
- **Own WASM plugin SDK, ARM64, Windows 10:** later, no date.
