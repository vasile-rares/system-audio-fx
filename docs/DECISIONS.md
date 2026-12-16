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
decided in M3 (**superseded by D-35 and D-36**: the tool now reads the engine's config). Unknown fields and band types are errors, not ignored,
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

### D-22 · APO COM details found while building M2 step 2
Three choices that the plan did not cover. (1) A format we cannot process is refused in
`IsInputFormatSupported` / `IsOutputFormatSupported` (`APOERR_FORMAT_NOT_SUPPORTED`), so
Windows itself leaves our APO out of the chain; the pass-through in `Processor` is the second
line of defence for a format that slips through `LockForProcess`. We never suggest another
format. (2) The APO's mutable state sits in an `UnsafeCell` wrapped in a `SharedCell` that is
`unsafe impl Sync`: COM objects must be `Send + Sync`, and a `Mutex` is forbidden on the
audio thread; the safety argument is the APO contract that Windows never runs `APOProcess`
together with `LockForProcess`. Rejected: `Mutex` (a lock in `APOProcess`) and an atomic
swap of the whole state (more machinery than a spike needs). (3) Silent blocks
(`BUFFER_SILENT`) are passed on flagged silent without touching the buffer, which also gives
the "skip silence" saving for free; the block is clamped to the `u32MaxFrameCount` promised
at lock time, so a lying host cannot make us write out of bounds. Tested in-process through
the real COM interfaces (`crates/sfx-apo/tests`) and once against the built DLL with Python
`ctypes`; `CoCreateInstance` itself needs the registry, so it waits for step 3.

### D-23 · Registration scripts: what the registry needs, and how they stay safe
Read from this machine and from Equalizer APO's own registration (facts only, no code
copied). An EFX APO needs: the COM class (`HKLM\SOFTWARE\Classes\CLSID\{clsid}\InprocServer32`,
`ThreadingModel=Both`), its description (`...\AudioEngine\AudioProcessingObjects\{clsid}`,
`Flags=13` = in place + same sample rate + same sample size, one interface
`IAudioProcessingObject`), and on the endpoint's `FxProperties` two values:
`{d04e05a6-...},7` = the CLSID (`PKEY_FX_EndpointEffectClsid`) and `{d3993a3f-...},7` = the
default processing mode (`REG_MULTI_SZ`). `Administrators` already has `SetValue` on
`FxProperties`, so the scripts change **no ownership and no ACL**. `GetRegistrationProperties`
returns the same flags and interface list as the registry (`REGISTRATION_FLAGS` in `com.rs`).
Safety: `register-apo.ps1` refuses an endpoint that already has another EFX (never replaces or
chains, that is M5), writes a backup (`reg export` plus a JSON of the original values) to
`%ProgramData%\system-audio-fx\backup` before changing anything, rolls back on any error, and
always starts the audio service again; `-DryRun` runs every check without admin rights;
`unregister-apo.ps1` restores from the newest backup. The target is the A2DP endpoint of the
owner's AirPods (the call profile "Headset" is a different endpoint and is left alone).
Rejected: taking ownership of the key (not needed, riskier).

### D-24 · The APO also logs to a file in the spike (extends D-21)
The first run on the AirPods endpoint registered fine but the sound did not change and
`check-apo.ps1` found no `sfx_apo.dll` in `audiodg.exe`; nothing outside told us whether
Windows had loaded the DLL, refused a format or never asked. D-21 had chosen
`OutputDebugStringW` only. Now every lifecycle step (`DllGetClassObject`, `CreateInstance`,
`Initialize`, each format check with the format and the verdict, `LockForProcess`,
`UnlockForProcess`, `Drop`, plus a block counter) goes to the debugger **and** to
`%ProgramData%\system-audio-fx\logs\apo.log` (cut at 512 KB). Needs no extra tool, unlike
DebugView. Permissions: `register-apo.ps1` creates that one folder and grants LOCAL SERVICE
(`S-1-5-19`) Modify on it; the APO never creates folders and ignores write errors. Still no
logging in `APOProcess`. Rejected: a DebugView-only workflow (a download for the owner, and
the capture must run elevated with "Capture Global Win32"); a log under the user profile
(LocalService cannot see it). The general log design (levels, rotation) stays an M3 job.

### D-25 · First finding of M2: `audiodg` finds our APO but looks for the DLL by bare name
A Process Monitor capture around a restart of the audio service (`scripts/trace-apo.ps1`)
shows, for `AUDIODG.EXE` on build 26300: it reads our EFX value on the endpoint, opens
`HKCR\CLSID\{ours}` and `InprocServer32`, reads the full path `C:\Program Files\system-audio-fx\
sfx_apo.dll` - and then never opens that path. It only probes the bare name `sfx_apo.dll` in
`C:\Windows\System32`, `C:\Windows\System`, `C:\Windows` and every `PATH` folder, finds
nothing and gives up (no log file, no `DllGetClassObject`). So the registration is correct and
Windows does ask for the APO; the load step is what differs from what we assumed. Equalizer
APO is also unsigned and registers a full path, so this may be new behaviour of this Windows
build (its values also disappeared from the Speakers endpoint without our touching them);
not proven. Next experiment (diagnostic, reversible): `register-apo.ps1 -InstallInSystem32`
puts the DLL where a by-name search finds it. If it then loads, the rule is "found by name in
the system search path", and we decide how a real installer should meet it; if not, we read
the next trace. Not decided: whether System32 is acceptable beyond this experiment.

### D-26 · Second finding: unsigned APOs do load; ours is mapped read-only and dropped
Trace 2 (DLL in `System32`): `audiodg` finds the DLL at the first probe, opens it with
Generic Read/Execute, creates a section with `PAGE_READONLY`, reads the headers, the Load
Config/Debug area and `.reloc`, closes it, and never logs a `Load Image`. Differential trace
with Equalizer APO on the same endpoint (`trace-apo.ps1 -Pattern ... -Name eapo`): its DLL
(also `NotSigned`) is mapped with `PAGE_EXECUTE` and gets `Load Image` plus its dependencies.
So Windows does not refuse unsigned third-party APOs on this build (the signing experiment
is not needed for now); the problem is specific to our DLL. The only structural difference
in the PE headers is that ours has no `.rsrc`/VERSIONINFO. Next experiment: `build.rs` +
`sfx_apo.rc` embed a version resource (`embed-resource`, only into the cdylib). If it still
does not load, read the call stack of the `CreateFileMapping` event in Procmon.
Rejected for now: self-signed certificate (adds machine trust, no evidence it is needed).

### D-27 · The VERSIONINFO fixed the load; EFX is not used on this PC, so we try MFX
With the version resource `audiodg` loads `sfx_apo.dll` (check-apo: LOADED) but only creates one
probe instance at start-up (as it does for every registered APO) and never calls an interface
method: no `LockForProcess`, no blocks, no volume change. The registry description matches
Equalizer APO's and Microsoft's exactly. Evidence on this PC: Equalizer APO (which works here)
is installed in the SFX (`,5`) and MFX (`,6`) slots, not EFX (`,7`); the Microsoft APOs on all
endpoints are also SFX/MFX; the only EFX is Windows' own on the Headset (call) endpoint. So
D-18's "EFX" is replaced by a choice per run: `register-apo.ps1 -Slot Efx|Sfx|Mfx` (default
Efx), plus `-ReplaceExisting` when the slot holds another APO (the original value goes into the
backup and `unregister-apo.ps1` restores it). First try: **MFX**, the post-mix slot of the
DEFAULT mode, which is where Equalizer APO puts its post-mix part. Rejected: SFX first (it
processes each stream before the mix, not the final sound).

### D-28 · The engine creates effect APOs with COM aggregation; refusing it kills the endpoint
First MFX test: no audio at all on the device (YouTube "audio renderer error", Media Player
0x80040110 = `CLASS_E_NOAGGREGATION`); `unregister-apo.ps1` restored everything. The log showed
`audiodg` calling `CreateInstance(outer, IID_IUnknown)` about 80 times a second: our factory
refused any `pUnkOuter`, and the engine treats a failed effect as fatal and retries in a loop.
Our own test `factory_rejects_aggregation` had codified the wrong assumption. Fix:
`aggregate.rs` is a hand-written COM object that is the "inner" non-delegating
`IUnknown`. Aggregation with any other IID is still refused, as COM requires. First version: the
interface pointers were the `Apo`'s own (a shortcut) - this was wrong, see D-31. Lesson: a creation failure
takes the whole endpoint down, so every real test keeps `unregister-apo.ps1` at hand.

### D-29 · The engine also requires `IAudioSystemEffects3` on an effect APO
Second MFX test (with aggregation): audio failed again ("audio renderer error", 0xC00D...), undone
with `unregister-apo.ps1`. The log showed, per instance: aggregated create, `QueryInterface`
for `IAudioProcessingObject` (ok), `IAudioSystemEffects` (ok), then `IAudioSystemEffects3`
(`C58B31CD-...`, `E_NOINTERFACE`), then the object is released and the stream fails. The APO
now implements `IAudioSystemEffects2` and `3` instead of the bare `IAudioSystemEffects`; both
effect lists are empty (we expose nothing the user can switch), `SetAudioSystemEffectState`
returns `E_NOTIMPL`. Rejected: guessing further interfaces up front; the log prints every
`QueryInterface` the engine makes, so the next missing one is visible in one test.

### D-30 · `audiodg.exe` crashes after the notifications interface is refused
Third MFX test: `audiodg.exe` itself crashed (access violation `0xc0000005`, fault offset
`0x2bf80`, Application log event 1000) about once per second. The log of each process ended
with `QueryInterface 56B0C76F-...` (`IAudioProcessingObjectNotifications`, `E_NOINTERFACE`),
`aggregate released`, `Initialize`. Resolving the offset with the public `AudioDG.pdb` (from
the Microsoft symbol server) gave `CSystemEffectWrapper::QIInternal`, and its disassembly reads
`m_pUnkInner->QueryInterface(...)` from a null `m_pUnkInner`: the engine's own aggregating wrapper
drops its inner object when that QI fails, then keeps using it. The APO now implements
`IAudioProcessingObjectNotifications` with an empty registration list (needs the `windows`
feature `Win32_UI_Shell_PropertiesSystem`). Not proven that this is the last missing piece.
Tooling note: the offset-to-name step is a throwaway program outside the repo (`pdb` crate);
a debugger or crash dump would be the proper tool if this keeps happening.

### D-31 · Aggregation must be complete: interface pointers delegate to the outer object
Fourth MFX test: the Notifications QI now succeeded but `audiodg.exe` still crashed at the same
offset (`0x2bf80`, `CSystemEffectWrapper::QIInternal`). Disassembling `Init`, `NDRelease` and
the destructor (public `AudioDG.pdb`) showed the real cause: the wrapper `CoCreateInstance`s us
with itself as outer, stores interface pointers it gets from our inner `IUnknown`, and releases
its own (outer) reference after each QI, relying on those pointers' `AddRef` to count on the
outer object, as COM aggregation requires. Ours counted on the `Apo`, so the wrapper's count hit
zero early, it destroyed itself, set `m_pUnkInner` to null and the engine kept using it.
So D-30's refusal of Notifications was a symptom, not the cause. Fix: `aggregate.rs` is now a
full hand-written aggregable object: one slot (pointer to a static vtable + back pointer) per
interface; `QueryInterface`/`AddRef`/`Release` of every slot call the outer object, the inner
`IUnknown` is the only non-delegating one and owns the object (`refs`); other methods forward to
the `Apo`. Outer null = not aggregated (inner then is also the outer). Rejected: `#[implement]`
(no aggregation hook in `windows` 0.101) and keeping the shortcut (proven to crash). Tests use
the class factory as a stand-in outer: it can only be checked that interface pointers do not
answer for the inner object; the real proof is `audiodg`.

### D-32 · The spike works in the MFX slot: go for loading and processing
Fourth MFX test (after D-31): no `audiodg` crash, `LockForProcess` at 48 kHz / 2 ch / float32,
6096 and 1191 `APOProcess` blocks in two sessions, the owner heard the -12 dB, and unregistering
made the engine release the APO cleanly. What it took: DLL in `System32` with a VERSIONINFO
resource (D-25..D-27), the MFX slot (EFX is never run on this PC), full COM aggregation
(D-28, D-31), `IAudioSystemEffects3` and `IAudioProcessingObjectNotifications` (D-29, D-30).
Open: `audiosrv` restart, the panic test, and whether the product uses MFX or SFX (Equalizer
APO uses both; decide in M3 with the owner). Rejected: continuing in the EFX slot.

### D-33 · Panic test: one injected panic about 10 s after the lock
`fault-injection` (off by default) makes `Processor::process` panic once, on block 1000
(`FAULT_AFTER_BLOCKS`, about 10 s of audio), inside the same `catch_unwind` as the real effect;
the processor then stays in `Faulted` (bypass) until the instance is recreated. `UnlockForProcess`
now logs the processor mode so the log proves it. Rejected: a trigger file or registry flag
(more code in the APO for a one-off test) and a panic on the first block (hides whether the
sound was running before). Result: the owner heard the volume rise to the unprocessed level
after 10 s, `apo.log` logged mode `Faulted` after 3337 blocks, no `audiodg` crash. The DLL for the test is built with
`cargo build -p sfx-apo --features fault-injection` and must never stay installed.

### D-34 · EFX works on the desktop PC: the slot depends on the device, not on our APO
Second machine: desktop, "HyperX Cloud 2" endpoint. There Equalizer APO is installed in
**SFX + EFX** (its Configurator option "Install as SFX/EFX"; its own registry copy shows EFX was
empty before and MFX still holds Microsoft's `WM audio GFX APO`), while on the laptop it uses
SFX + MFX. Our APO registered in the **EFX** slot (`-Slot Efx -ReplaceExisting
-InstallInSystem32`, replacing Equalizer APO's EFX only) was locked at 48 kHz / 2 ch / float32,
processed 6022 blocks in mode `Active`, the owner heard the -12 dB and no audio problem; no
`audiodg` crash. So the D-27 conclusion "EFX is never run" held for the laptop endpoint only:
Windows runs an effect in a slot when something sensible sits there on that device, and it
differs per device and per Equalizer APO install mode. Consequence for M3/M5: the installer
cannot assume one slot; it must read the endpoint's `FxProperties`, see what is where, and pick
(SFX/MFX/EFX) per device. Also checked, same machine: with Equalizer APO's HyperX config enabled the owner heard its
EQ while our APO stayed locked for 824 s (`UnlockForProcess after 82480 blocks`, 10 ms each,
mode `Active`), so the two coexist (SFX theirs, EFX ours). Where their config runs: it has no `Stage:` line,
so I expected its filters to be post-mix (the EFX we replaced) and its SFX to only pass audio
through. Test: with our APO in EFX and their config on, the `Copy: L=R R=L` channel swap was
heard (our APO cannot swap channels), so in this install mode their **SFX instance applies the
default-stage config as well**. The assumption was wrong. Seen with the channel swap; the EQ
filters were not measured separately. The reverse test (our APO removed, Equalizer APO taken
out of SFX with a one-off script, its own EFX kept) also gave the swap: **each of its two
instances applies the config on its own**. How they behave when both are in place (they do
not seem to apply it twice; the swap would cancel) is not known; read their source if it ever
matters. State afterwards: everything back as at the start, ours unregistered. A restart of `audiosrv` released the APO
cleanly and the new `audiodg` locked it again with no crash. Note for tests: the log prints the
block count only at `UnlockForProcess`, and the HyperX graph stays open in silence, so a count
needs a service restart or `unregister-apo.ps1`. Rejected: fixing
MFX as the only slot (it would fail on devices where Windows leaves MFX unused).

### D-35 · M3 config: JSON `version` 1, one `chain`, one file for every endpoint
Decided with `/grilling` for M3. The file is JSON (`serde_json`, already in the project):
`{ "version": 1, "headroom": "auto" | "off", "chain": [ {"type": "preamp", "gain_db": 0},
{"type": "eq", "bands": [...]}, {"type": "balance", "balance": 0.2} ] }`. The order of the list is
the order of processing; new effects (M7) are new `type`s. The chain is serial only, no branches
or parallel mixes (nothing in M3 or M7 needs them). One file and one chain serve every APO
instance (extended by D-49: a file per endpoint overrides it; rules are M4, D-49..D-51). Location:
`%ProgramData%\system-audio-fx\config\config.json`; LOCAL SERVICE gets Read and Users get Modify
on the folder (set by the registration script, by the install service in M5), so the tray
service can write it as a normal user. An invalid file (syntax, unknown field or `type`, newer
`version`) is rejected whole: the last good graph keeps running, the error goes to `apo.log`, and
with no good graph yet the APO stays in bypass (D-03). Values outside the ranges are limited with
a warning, as in D-14. Rejected: TOML (comments are not worth another dependency, the UI writes
the file), Equalizer APO `config.txt` import (out of v1), fixed `preamp`/`eq`/`balance` sections
(fixed order, does not grow to M7), ignoring unknown fields (a typo would silently change the
sound), a default chain when the file is missing (breaks "no config, no processing"). Settles the
"Config format" open question and replaces the provisional preset of D-14.

### D-36 · Config parsing and the graph compiler live in `sfx-engine`; I/O stays in `sfx-apo`
`sfx-engine` gets the `serde` structs, validation and the compiler (`&str` + `StreamConfig` ->
prepared `Graph` plus warnings), so it still touches no file and no Windows code and the same code
runs in the APO and in `sfx-wav-cli`. Reading and watching the file, the background thread and
everything platform-specific stay in `sfx-apo`. `sfx-wav-cli` moves to the same format: `--config`
replaces `--preset`, and `--gain`, `--balance`, `--no-headroom` are removed because the config
expresses them (one code path, not two). Rejected: everything in `sfx-apo` (nothing testable
without COM, no use for the CLI), a new `sfx-config` crate (one more crate for what fits in
`sfx-engine`), keeping `--preset` next to `--config` (two formats to maintain with no users yet).

### D-37 · Graph compiler: drop neutral nodes, merge preamps, automatic headroom up front
The compiler runs off the audio thread. Neutral nodes are dropped: preamp at 0 dB, balance at 0,
an EQ with no bands or only peaking/shelf bands at 0 dB gain (low/high-pass are never neutral; an
EQ is dropped whole, not band by band, so the band indexes stay stable for live parameters in M4).
`headroom: auto` measures the peak of the combined curve of all EQ bands in the chain (D-15), puts
a negative preamp at the front, and adjacent preamps are merged by adding their dB, so the user's
own first preamp absorbs it; a result of 0 dB is dropped. The user's gain is not compensated, the
same as `--gain` was. Rejected: an `auto_headroom` flag on the preamp node (no preamp node, no
protection), manual headroom only (loses D-15), no optimisation in M3 (the roadmap asks for it).

### D-38 · Reload without clicks: polling thread, two `rtrb` queues, 20 ms crossfade
A background thread started in `LockForProcess` and joined in `UnlockForProcess` checks the config
file's modified time and size every 500 ms (about 0.5 s delay), reads, compiles and prepares the
new graph with the stream format of the lock. The audio thread receives it through a lock-free
`rtrb` queue and sends the old graph back through a second one, so the old graph is freed on the
background thread. The runner (in `sfx-engine`, testable without Windows) crossfades linearly from
the old graph to the new one over about 20 ms, running both on a scratch buffer allocated at lock
time. Latency: the sum is reported at `LockForProcess`; a reload that changes it is applied, logs
a warning, and the new value is reported at the next lock (no M3 effect has latency). Rejected:
`ReadDirectoryChangesW` (more `unsafe` and edge cases for 0.5 s gained), an event from the service
(not there before M4), `arc-swap` (the last `Arc` could be dropped on the audio thread),
`std::sync::mpsc` (its receiver can free memory), a direct swap (new filters start from zero
state: a click), copying filter state (breaks when the chain's structure changes).

### D-39 · Audio-thread safety nets: input copy, `MXCSR`, silence rule
(1) The runner keeps a copy of the input block in a buffer allocated at lock. If the output holds
NaN, infinity or a sample above 4.0 (+12 dBFS), that block is replaced by the copy, the effects
are reset, and the chain stays in bypass until the next successful reload; a panic still stays
sticky until the instance is recreated (D-21). (2) Denormals: `MXCSR` flush-to-zero and
denormals-are-zero are set at the start of every `APOProcess` and the old value is restored at
the end, in one small `unsafe` function in `sfx-apo` (x64 only; the thread belongs to `audiodg`,
so it must not stay changed). (3) Silence: when the input is exact zeros and the output peak is
below 1e-6 (-120 dB) for two blocks in a row, `process` is skipped and the effects are reset; the
first non-zero block resumes. A rule on measured level, not on a fixed time, so a long tail (Q
10 at 20 Hz) is never cut. Rejected: no clipping threshold (the driver clips anyway, but a broken
chain would go unnoticed), a threshold of 2.0 (loud mastered music plus a boost would trip it), an
anti-denormal offset in each filter (repeated in every new effect, adds noise), a fixed one
second of zeros (cuts tails or wastes CPU).

### D-40 · M3 measuring, logging, slot and order of work
`APOProcess` is timed with `QueryPerformanceCounter` into atomics (sum, maximum, blocks); the
average, the maximum and the percentage of one core go to `apo.log` at `UnlockForProcess`, never
from `APOProcess`. `apo.log` lines get a level (`ERROR`, `WARN`, `INFO`), config reloads and
config errors are logged, and the file rotates to `apo.log.1` at 512 KB. The slot stays chosen
per endpoint with `-Slot` in the scripts (D-34); automatic choice is M5. Order: (1) config,
compiler and CLI, (2) runner, (3) APO wiring, (4) real test on the laptop and the desktop. "Done"
needs: tests that find no sample jump larger than the signal's own slope at a reload, NaN to
bypass, silence skipping; the owner editing the config while music plays on both PCs; and the CPU
summary from `apo.log` within 1-2 % of one core. Rejected: a logging crate (a large dependency in
a DLL inside `audiodg`), fixing one slot (D-34), measuring only with `criterion`.

### D-41 · `Runner` details that D-38 and D-39 left open
Found while building M3 step 2. (1) A swap only starts when the queue back to the control thread
has two free slots (a swap can send back two graphs: a stale one at once, the old one when the
fade ends), so a graph is never freed on the audio thread; if a push still failed, the graph is
leaked and counted (`RunnerStats::leaked`, should stay 0) rather than dropped. Rejected: a spare
slot for stuck graphs (more state for a case that cannot happen). (2) A block whose input is
NaN, infinite or beyond +12 dBFS is passed through untouched and does not trip the bypass:
feeding NaN to an IIR filter would poison its state for good, and the input is not our fault.
(3) After a trip the old graph is stale: when the next graph arrives it is sent back and the
fade starts from the unprocessed input; the first graph of a stream fades in from the input
the same way, but a graph passed to `Runner::new` starts at once. (4) Silence: the skipped
state ends at the first non-zero input sample, the effects are reset when it starts, and a new
graph or a trip clears it. (5) A host block longer than the promised `max_frames` is processed
in pieces, and a buffer whose channel count differs from the stream passes through. (6) New
graphs are taken one at a time and only when no fade is running; a burst of reloads becomes a
row of 20 ms fades. Rejected: skipping to the newest graph (a lost intermediate version nobody
asked for, and no real gain at one reload per 500 ms). Measured: the runner's input copy and
scans add about 3 us to a 10-band chain; silence costs 0.9 us per block.

### D-42 · M3 step 3: how the APO runs the engine
Details found while wiring the `Runner` into `sfx-apo`. (1) `EngineEffect` is an `Effect` that
owns the `Runner` and the watcher, so `Processor` (panic boundary, modes) is unchanged and runs it
like any other effect; to stop the watcher at `UnlockForProcess` the `Effect` trait got a
default `release()`, called through `Processor::release` inside `catch_unwind`. Rejected: a
`Processor` that knows about `Runner` (every panic test would change), a thread stopped only
when the APO is destroyed (a stream that stops and restarts would leave it polling). (2) The
runner always uses pieces of at most 4096 frames, not the `u32MaxFrameCount` from the lock:
`Effect::prepare` does not receive it, and any value is correct because longer blocks are
processed in pieces. (3) The watcher sleeps with `mpsc::recv_timeout`, so dropping the sender
stops it at once instead of after up to 500 ms; the file is compared by modified time and size,
read once per change (a bad file is not read again until it changes), a removed file keeps the
last graph, and a graph the full queue refused is retried at the next look. A new file that
appears later is picked up the same way. (4) Tests reach the APO through COM with
`paths::use_config_file` (a `OnceLock`), not an environment variable that production could be
fooled by. (5) Logging has four levels, `ERROR`, `WARN`, `INFO` and `DEBUG` (D-40 named three;
`DEBUG` keeps the lifecycle chatter out of the way when looking for an error); `apo.log` is
renamed to `apo.log.1` at 512 KB instead of being cut. (6) Timing is the sum of
`QueryPerformanceCounter` ticks around `Processor::process` (blocks with `BUFFER_SILENT` are not
timed), reported at unlock as average, longest block and busy time divided by the audio time of the
timed blocks. (7) `MXCSR` is read and written with inline `asm!` (`stmxcsr`/`ldmxcsr`) because the
`std::arch` intrinsics are deprecated; other architectures get a no-op. (8) The registration
script creates `%ProgramData%\system-audio-fx\config` with LOCAL SERVICE read and Users modify
and leaves `config.json` to the owner. Rejected for the ACL: Administrators only (the tray service
in M4 must write as a normal user).

### D-43 · M3 step 4 on the desktop: the engine works inside `audiodg.exe`
Desktop, HyperX Cloud 2, EFX slot (`-ReplaceExisting -InstallInSystem32`, release DLL), config
copied from `exaggerated.json` and edited by the owner while music played. Result: changes were
heard almost at once, no audio break, no clic. `apo.log` (about 170 s, 17084 blocks): 16 swaps,
0 trips, 0 bad input, 0 rejected, **0 leaked**; 9 config loads logged and 2 syntax errors
that kept the last graph; `timing: average 25.4 us, longest 347 us, 0.254 % of one core` for
`preamp -12 dB > eq 2 bands`. The ACL works: the owner wrote `config.json` as a normal user and
LOCAL SERVICE read it. The average is above the benchmark's per-band cost because it includes
the input copy, the scans, the `MXCSR` guard and two counter reads, and a cold cache inside
`audiodg`; it is still a tenth of the 1-2 % target. Not yet seen: the silence skip in the real
engine (`skipped_silent` stayed 0: music played all the time, and Windows' own `BUFFER_SILENT`
blocks never reach the runner), the NaN bypass, and the laptop (MFX). Fix found on the way:
`unregister-apo.ps1` chose the newest backup folder by name and picked the one-off
`eapo-sfx-...` folder, which has no `backup.json`; both scripts now only look at folders with a
`backup.json`. Rejected: renaming the old folder (the scripts should not depend on names).

### D-44 · M3 closed on the desktop: 10 bands cost 0.65 % of a core, the laptop is skipped
Second desktop run with `ten-bands.json` (headroom auto gave `preamp -4.0 dB > eq 10 bands`),
edited live by the owner, including a value of 30 dB that was limited to 24 with a warning in the
log and the preamp following to -24 dB. `apo.log`: 10936 blocks, 8 swaps, 0 trips, 0 leaked,
`average 64.6 us, longest 604.1 us, 0.646 % of one core`. That meets the "1-2 % of one core,
typical chain" target of M3 with a factor of 1.5-3 to spare; the longest block is 6 % of the
10 ms period. The cost is about 2.3 times the benchmark's 28 us, which is the APO's fixed work
and a cold cache inside `audiodg`, not the filters. The owner chose to close M3 without a laptop
(MFX) run: the same engine ran in MFX during M2 and nothing in M3 depends on the slot, but it is
unverified with the new engine. Rejected: keeping M3 open for it (the first thing M5 does is
choose a slot per endpoint, which will test it again).

### D-45 · M4 scope, order of work and test client
Decided with `/grilling` (22 questions, the owner picked every answer). Steps, each building and
passing the checks: (1) `sfx-ipc` and the shared memory, read by the APO; (2) pipe protocol and a
minimal tray without icon; (3) presets, writing the config, the icon; (4) rules per device; (5)
rules per application; (6) hotkeys and notifications; (7) real test on the desktop with two
registered endpoints (HyperX Cloud 2 plus one more), a real game or a player as stand-in, and the
laptop skipped as in D-44. The test client is a permanent crate `sfx-ctl` (`set`, `preset apply`,
`status` with the meters); the tray's integration tests use it too. Rejected: moving hotkeys and
notifications to M6 (they are last, so they can still slip), a throwaway PowerShell client (does
not test the real protocol).

### D-46 · Shared memory: one memory-mapped file per endpoint, in `ProgramData`
`%ProgramData%\system-audio-fx\run\<endpoint-id>.bin`, a fixed `#[repr(C)]` layout with a `version`
and reserved space, created by the APO at lock when missing and opened by the tray. It carries
live parameters (tray to engine), meters (peak/RMS per channel, in and out, written by the audio
thread into atomics) and a status block (mode, swaps, measured CPU). The spectrum waits for M6.
The folder has the same ACL as `config` (LOCAL SERVICE and Users modify). Rejected: a `Global\`
object (a normal user cannot create one without `SeCreateGlobalPrivilege`, and if the APO creates
it the tray has nothing to open until audio plays; the install service only exists in M5), one
file with a slot table (needs allocation between APO instances). **Verified in step 1a (D-53):** LOCAL
SERVICE inside `audiodg` creates and writes the file and a normal user reads and writes it.

### D-47 · Live parameters: overlay, polled table, fast path, stable node ids
(Refined by D-54: one ordered queue instead of a third one, and how the control side works.)
A live value is an **overlay** on the config, never the source of truth (D-05). The tray writes
entries {key, value, seq} into the table; a control thread in the APO reads it every 10 ms
(atomics, no lock) and sends only what changed. Named events need `Global\` too, hence the
polling. Fast path: the control thread computes the coefficients and sends them on a third `rtrb`
queue; the audio thread only applies them with the 10 ms glide of D-13 (the `Effect` trait gets a
"prepare change" method for the control side and an "apply" for the audio side). When a change
alters the graph's structure (a neutral node becomes active, D-37) the control thread compiles
and swaps the whole graph (D-38). Persistence: the tray writes the file about 1 s after the last
change and raises a `generation` in the memory, and the APO drops the overlay on a new generation.
Addressing: every node in `chain` gets an optional `id` (additive, the format stays `version` 1;
a parameter is `eq-main.band3.gain_db`), so it survives reordering and the compiler's dropping and
merging. Rejected: swap only (a dragged slider gives a row of 20 ms fades, D-41), an event ring
(the live state is lost when the APO restarts), unsaved overlay (a moved slider would seem saved),
writing the file on every tick, addressing by chain index.

### D-48 · The pipe: JSON lines, `tokio`, current user only
`\\.\pipe\system-audio-fx`: one JSON message per line; a request has an `id`, the answer repeats
it, the server also sends events (preset or device changed), and a `protocol_version` is
exchanged at connect. The server is `tokio` with minimal features (`rt`, `net`, `io-util`,
`sync`, `macros`), one task per connection, on a thread of its own; the Win32 message loop (icon,
hotkeys) stays on the main thread. The DACL allows only the SID of the user running the tray, and
remote clients are rejected. Rejected: a binary format (cannot be read by eye, message volume is
small), `std` threads (no async to learn, and the roadmap asks for it), a pipe open to every local
user.

### D-49 · Rules per device: one config file per endpoint (extends D-35)
The APO learns its endpoint at `Initialize` and reads `config\<endpoint-id>.json`; if that file is
missing it reads `config.json` as the default, so M3 keeps working. The tray writes each
endpoint's file from the rules, so two devices playing at once get their own chain. The tray only
manages endpoints that have our CLSID in `FxProperties` (read-only registry check; the install
service takes over in M5). With no live APO for an endpoint the tray still works: it writes files
and presets, live commands answer `engine_not_running` and `status` shows the endpoint as
inactive (D-03: audio never depends on the tray). **Verified by the step 4 spike (desktop,
HyperX, EFX, 2026-12-14):** Windows passes `APOInitSystemEffects3` (80 bytes) and its
`pAPOEndpointProperties` holds `{1DA5D803-D492-4EDD-8C23-E0C0FFEE7F0E},4` (`PKEY_AudioEndpoint_GUID`)
= `{C9E83F64-...}`, exactly the key under `MMDevices\...\Render`. Not the ID: property
`{24DBB0FC-...},0` also looks like `{0.0.0.00000000}.{guid}` but is another GUID. Collection item 1
also has the right ID, but `nSoftwareIoDeviceInCollection` is 0 there, so the property is the
source to use. The fallback below is not needed. Rejected: that fallback as the first choice (all
active devices would share one chain), managing every active render endpoint (a rule would seem to
work where the APO is not installed), queuing live commands for later (more code for a rare case).

### D-50 · Presets: the engine's own format, in `ProgramData`
A preset is a JSON `version` 1 file in `%ProgramData%\system-audio-fx\presets\<name>.json`, the
same format as `config.json`, so one parser in `sfx-engine` checks both and `sfx-wav-cli --config`
can try any preset. Applying one means writing its content atomically (temp file plus rename, so
the APO's watcher never sees half a file) into the endpoint's config. Rules and tray settings go
into `tray.json` next to them. Machine-wide like `config.json` (D-35); revisit at the installer
(R). Rejected: `%APPDATA%` per user (two places to look, no second user to serve).

### D-51 · Rules per application: exe name, list order, while the session exists
Rules live in `tray.json` as `{device?, app?, preset}`. An application rule matches on the exe
file name, case-insensitive (`valorant.exe`). When several matching applications have a session on
the same endpoint, the **first rule in the list** wins (the UI reorders it); the order of kinds is
application rule, then device rule, then the default. A rule applies as long as the process has a
WASAPI session on the endpoint, Active or Inactive but not Expired (only Active since D-61), and the previous preset
returns about 3 s after it ends, so pauses in a game's sound do not flip the preset. Effects still
apply to all audio, the rule only chooses the preset (project.md keeps "different effects per
application" out of scope). Rejected: matching on the full path (breaks when a game updates into a
versioned folder), "most recently started wins" (a browser's notification sound mid-game would
change the preset), numeric priorities (too much for one user), Active-only with a grace period
(more preset changes).

### D-52 · Tray shell: `tray-icon`, `global-hotkey`, `windows`; single instance
The icon and menu come from `tray-icon` and the hotkeys from `global-hotkey` (both from the Tauri
team, MIT), and the WASAPI sessions (`IAudioSessionManager2`) from the `windows` crate. The tray
is not inside `audiodg`, so a crate with a problem is far cheaper than in the APO (D-18).
Notifications are chosen at step 6: balloon tips from `tray-icon` or WinRT toasts (which need an
AUMID for an unpackaged app). One instance through a named mutex; "Start with Windows" in the menu
writes `HKCU\...\Run`, off by default until the installer. Rejected: everything by hand with
`Shell_NotifyIconW` and `RegisterHotKey` (about 300 lines more, no gain for the user), a mutex
without autostart (the owner would start the tray by hand after every restart while testing).

### D-53 · M4 step 1a: an all-atomic block, `memmap2`, 10 ms look in the watcher
Step 1 is split: **1a** (done, not yet run in `audiodg`) is the layout, the mapping, the status
the engine publishes and noticing live values; **1b** applies them (node `id`s, the `Effect`
extension, the third queue, meters). The block in `sfx-ipc` holds only atomics, so both sides use
it through `&`; all-zero bytes are a valid empty block, and opening prepares it by writing the
version and then the magic. A live entry packs a 32-bit FNV-1a key and the `f32` into one `u64`
(no torn reads, no seqlock; the writer must check that its names do not collide, 64 entries).
The file is mapped with `memmap2` (`MmapRaw`), which makes the same `CreateFileMapping` call as
D-46 asks for and leaves one small `unsafe` cast in our code. The watcher thread now wakes every
10 ms when the file opened (the config is still read every 500 ms), raises a heartbeat and counts
new values in `live_seen`. The file is `run\default.bin` until the APO knows its endpoint (step 4);
`register-apo.ps1` creates `run` with LOCAL SERVICE and Users modify, and the APO never creates the
folder: without it, or when the file is refused, the engine runs as before (D-03). Rejected:
calling `CreateFileMapping` by hand (more `unsafe`, no gain), a seqlock per entry (a packed `u64`
is enough), logging each live value above `DEBUG` (a dragged slider would fill the log).
**Result on the desktop** (HyperX Cloud 2, EFX, release DLL, 135 s, 13521 blocks): `audiodg` created
`run\default.bin` and the file got the folder's ACL (Users and LOCAL SERVICE modify); the user's
`poke show` read `active`, 48000 Hz, 2 ch and a growing heartbeat; a value written by `poke set`
was noticed (`live seen: 1`, `live value 0xb561a42e = -3` in `apo.log`); after `unregister-apo.ps1`
the mode read `stopped`; 0 trips, 0 leaked, 0.755 % of one core for a 10-band chain with the
watcher at 10 ms. Finding: the heartbeat ran at about 64 per second, not 100 (8673 beats in about
135 s), because `recv_timeout(10 ms)` rounds up to the 15.6 ms Windows timer tick. A live value
is therefore picked up within about 16 ms, which suits the 10 ms glide of D-13 (the gain moves
in small steps at 64 Hz); do not count on 10 ms in step 1b, and do not raise the timer resolution
inside `audiodg` without a reason.

### D-54 · M4 step 1b: live values reach the audio thread (refines D-47)
Written, tested and run in `audiodg` on the desktop (result at the end). (1) **One queue, not a third:** graphs
and prepared changes travel in one `rtrb` queue (`Message::Graph` / `Message::Change`, 256 slots),
so a change always lands on the graph it was prepared for: the runner `peek`s, applies a change to
the newest graph at once, and leaves a graph in the queue while a fade runs. Rejected: a third queue
(a change could reach the old graph while the new one waits, and would need a graph number to guard
it). (2) **The control side** is `Controller` in `sfx-engine`: it keeps the config of the file, the
live values on top (the overlay) and a `Plan` (the stages after neutral nodes were dropped, headroom
added and preamps merged). A live value is applied to a copy of the config, a new plan is made and
`Plan::diff` returns prepared `Change`s when only values moved (the headroom preamp follows a band's
gain by itself), or `None` when nodes appear, disappear or change type: then a whole graph is built
and swapped with the 20 ms fade. Rejected: a shadow copy of the effects (a second place to keep in
step with the graph). (3) **Names:** a node may have an `id` (letters, digits, `-`, `_`, unique);
its parameters are `<id>.gain_db`, `<id>.balance`, `<id>.band<N>.freq|gain_db|q` (counting from 0,
only the fields a band type has). The 32-bit key of a path (`key_hash` in `sfx-ipc`) is made in the
APO, so the engine knows no hashing; two paths with one key are logged and the second is not live.
(4) **The overlay survives a new file and ends on a new `generation`:** the tray writes the file,
empties the table and then raises the number; a reload by itself must not drop a value that is
newer than the file. A hand edit of `config.json` therefore does not move a parameter that has a live
value until the tray raises the generation. (5) **Meters:** the `Runner` measures peak and rms per
channel (8 at most) before and after the graph; skipped silence is not measured (1.4 us instead of
3.7 us per block). `Publisher` stores them, `blocks`, `swaps` and `bypass`/`active` into the shared
memory with relaxed atomics; `EngineEffect` calls it after every block. Cost with a 10-band chain:
33.6 us per block in the benchmark (31.4 us before). Gaps: `MODE_FAULTED` is never written (a panic
leaves the control thread running and `Processor` does not tell it) and `cpu_permille` stays 0 (the
timing lives in `Apo`); both belong with the tray in step 2. Rejected: `Mutex` around the
config (the audio thread would wait), applying a change with `set_param` on the audio thread (D-13).
**Result on the desktop** (HyperX Cloud 2, EFX, release DLL, `live-test.json`, 8776 blocks, about
90 s): `pre.gain_db -12` and `eq.band1.gain_db 10` went to the audio thread as prepared changes
(`changes: 3`: the preamp; then the band and the headroom preamp that follows it), `bal.balance
0.8` made a structural change (log: `preamp -22.0 dB > eq 3 bands > balance +0.80`), and `clear`
raised the generation, dropped the live values and swapped back (`preamp -6.0 dB > eq 3 bands`).
`swaps: 3` (the file copied while playing, the balance, the return), `trips: 0`, `leaked: 0`;
`timing: average 44.9 us, longest 386.1 us, 0.449 % of one core` for a preamp and 3 bands; the
meters showed in and out levels in `poke show`. Not exercised: a value for a parameter whose node
is not in the config yet (it is refused and not kept, so it is lost if a later file adds that
`id`; it does not happen when the tray writes only what the config has, but the tray must keep
that in mind), and the 10-band chain with live values. After the test a small fix: the counters
(`live_seen`, `blocks`, `swaps`) start from zero at each lock; before, `live_seen` kept counting
across runs because the file outlives the stream.

### D-55 · M4 step 2: the pipe protocol and a blocking client
After connecting the tray sends one line `{"event":"hello","app":"sfx-tray","protocol_version":1}`;
then each request `{"id","method","params"}` gets one `{"id","ok","result"|"error":{"code","message"}}`
with the same `id` (`id` is null only when the line could not be read). Methods: `status`
(every endpoint: engine state, stream, meters in channel count, live values with their path),
`params` (paths `set` accepts), `set {path,value}`, `clear`. Error codes are strings (`bad_request`,
`unknown_method`, `bad_params`, `engine_not_running`, `no_config`, `unknown_parameter`,
`key_collision`, `table_full`, `internal`). A line over 64 KB gets `bad_request` and the connection
is closed. The client (`sfx-ipc::client`) is **blocking**: a named pipe opens with `std::fs`,
retrying for up to 2 s on `ERROR_PIPE_BUSY`; clients skip lines with an `event` field they do not
know (room for pushed meters later). Rejected: an async client (`sfx-ctl` makes one call; every
client would carry `tokio`), `serde` tagged enums for requests (an unknown method would be a parse
error instead of an answer a newer client can read).

### D-56 · M4 step 2: what the tray service does with a command
**Alive** means the heartbeat in the shared file moves within 40 ms (the engine's control thread
beats every 15 ms) and the mode is not `stopped`: the mode alone lies after `audiodg` was killed.
`set` is checked against the live paths of `config.json` (`Config::live_paths`, sorted): unknown
path, a value that is not a finite `f32`, and two paths with one 32-bit key are refused; it
writes to every endpoint that is alive and never creates a shared file (that is the APO's job; a
file made by the tray would hold values for an engine that never started). `clear` empties the
table of every existing file and raises its `generation`. Endpoints are the `*.bin` files in `run\`
plus `default` always. `set` is **not** saved to the config yet: saving comes with presets (step
3). Rejected: trusting `mode` only; accepting any path and letting the APO ignore it (the owner
would see "ok" for a typo); one `set` per endpoint (until step 4 there is one engine per file anyway).

### D-57 · M4 step 2: the pipe server (refines D-48)
`tokio` with a `current_thread` runtime on a thread named `sfx-pipe`, one task per connection, the
blocking `Service::handle` on `spawn_blocking`. Features: D-48's `rt`, `net`, `io-util`, `sync`,
`macros` plus `time` (not used by the server itself, enabled for the runtime driver in tests) and
`signal` (Ctrl+C in the console build; removed again in step 3b, when the tray got its icon and an
"Exit" item). The first pipe instance is created with
`first_pipe_instance(true)`: a second tray fails with "Access is denied", which already makes
the pipe single-instance; the mutex of D-52 is still needed for the icon in step 3. The DACL is
`D:P(A;;GA;;;<current user SID>)` (protected: nothing inherited) and `reject_remote_clients(true)`;
the Win32 calls are in `sfx-tray::security`, the only `unsafe` besides one call into `tokio`.
Rejected: a multi-thread runtime (a handful of idle connections), the default pipe DACL (it
lets Everyone read), `ctrlc` as another dependency (`tokio::signal` is already there).
**Checked:** 20 + 10 tests in `sfx-tray` (service logic with a fake engine; the real server and
client on a real pipe: several clients, a broken line, a 64 KB line, a second server, stop), 4 + 5
in `sfx-ctl` (the built program against an in-process server); by hand `sfx-tray` and `sfx-ctl
status|params|set` against the real `ProgramData`. **Result on the desktop** (HyperX Cloud 2, EFX,
release DLL, `live-test.json`, `sfx-tray` and `sfx-ctl` as the user): `status` read `active`,
48000 Hz, 2 ch, with in and out levels; `params` listed the 9 live paths; `set pre.gain_db -12`,
`set eq.band1.gain_db 10` and `set bal.balance 0.8` were accepted, and the next `status` showed
`live seen 3`, `swaps 2` (the balance made the structural swap), the three values under `live:`
and the levels down by about 30 dB on the left (balance 0.8); `clear` answered `generation 2`.
The five commands were pasted at once, so the whole run took about 0.3 s (17 heartbeats, 25
blocks), which is why the levels still showed the glide. Not seen in the paste: the `status` after
`clear` (the table empty and the sound back), and the owner's ear on the clicks.

### D-58 · M4 step 3: presets, `save` and the files of the tray
`preset apply <name>` writes the preset's text atomically (temp file, then rename) into
`config.json`, then does what D-54 says: empties the live table and raises the `generation`.
It writes `config.json` only; per endpoint files come with step 4. `save` has two forms:
without a name it writes the config with the live values laid over it into `config.json`, then
clears; `save <name>` writes a new preset `presets\<name>.json` and leaves `config.json` and the
live values alone (refines the owner's "clear after save": clearing after a named save would drop
the very tweak the owner just saved). A name is letters, digits, spaces, `-`, `_` (64 at most);
an existing preset needs `--force`. The live values come from the first endpoint whose engine is
alive; none alive means the config as it is. `tray.json` (`{"version":1,"current_preset":...}`,
next to `presets\`) holds the name of the last preset applied; the menu and `presets` mark it
only while `config.json` still parses to the same `Config` as that preset, so a hand edit or a
`save` removes the mark. A file in `presets\` that does not parse is not offered (`presets` lists
it with `ok: false` and the reason, `apply` answers `bad_preset` and touches nothing). On first
start the tray writes `Flat`, `Bass boost` and `Vocal` if the `presets\` folder does not exist; they
carry node ids so they can be moved live, and are the owner's afterwards. Rejected: autosave after
1 s now (D-47; only `sfx-ctl` moves values until the interface, M6), "current preset" as a plain
remembered name (it lies after any edit), a preset format of its own (D-50).

**Step 3a checked:** `Config` is written back with `to_json` (ids kept, absent ids left out) and
`Config::with_values` lays values on paths; the tray's `Service` has `presets`, `preset_apply`
and `save` (error codes `bad_name`, `preset_not_found`, `preset_exists`, `bad_preset`), a
`PresetStore` (name check incl. Windows device names, list sorted without regard to case, the
three bundled presets written when the folder does not exist), `write_atomic` and `TrayState`;
`sfx-ctl preset list|apply` and `save [name] [--force]`. 53 tests in the `sfx-tray` library, 11
on the real pipe, 7 + 6 in `sfx-ctl`, 138 in `sfx-engine`. A preset that is applied is copied as
text, not re-written, so the owner's formatting stays; `save` writes the normalised JSON.
Not yet run on the desktop.

**Step 3a on the desktop** (HyperX Cloud 2, EFX, release DLL, `sfx-tray` + `sfx-ctl`): the
bundled presets were written and listed; `preset apply "Bass boost"` changed the sound and the
list marked it; `set pre.gain_db -6` then `save "Mine"` wrote `Mine.json` (1 live value) and left
the live value in place; `save` wrote `-6.0` into `config.json` and cleared (`swaps 2`: a file
reload is a whole-graph swap by design, D-38); the list then marked nothing, as meant. **Found in
the `apo.log` of that run:** after `save`, the APO dropped the live values at 02:41:04.108 but read
the new file at 02:41:04.405, so for about 300 ms the sound went back to the old file's value
(preamp -5 dB instead of -11 dB: 6 dB louder) before the new file brought it down again. The
cause is the two looks of the control thread (shared memory every 10 ms, the file every 500 ms);
D-54 had the order "file, then empty, then generation" but not that the APO must read the file
when it sees the generation. **Fixed:** `live_tick` reads the file right after it dropped the live
values (`file_tick`), so the file and the end of the overlay reach the audio thread together; a
test with a 300 ms file look and a 10 ms memory look failed with a drop of 0.249 before the fix and
passes after it. The `save` and `apply` of the owner's run were not checked by ear after the fix;
the DLL must be registered again for it.

### D-59 · M4 step 3: the icon, the menu and the process
The icon is the file `crates/sfx-tray/assets/tray.ico`, included in the program; a placeholder
made by a script until the owner draws one (same name, no code change). The menu lists the good
presets alphabetically with the current one checked, then "Open presets folder", "Start with
Windows" (a value `system-audio-fx` in `HKCU\...\Run`, the check read from the registry, off by
default) and "Exit". The tray looks at `presets\` about every 2 s and rebuilds the menu when
the list changed. One instance through the mutex `Local\system-audio-fx-tray` (the pipe's first
instance of D-57 stays as the second guard). In release `sfx-tray` is a GUI program
(`windows_subsystem = "windows"` without `debug_assertions`), in debug a console one; errors go to
`logs\tray.log`, rotated like `apo.log`. A failing menu click is logged, not shown (notifications
are step 6). Done in two parts: **3a** presets, `save` and the first-start presets (service, pipe,
`sfx-ctl`), **3b** icon, menu, mutex, autostart and the GUI process. Rejected: two icons by engine
state and a status line in the menu (both need the tray to ask the engine all the time), one
binary per mode.

**Step 3b checked:** `menu` (the model: good presets only, current one marked; item ids to
actions), `app` (what a click does, called in the tray's own process: the same `Service` as the
pipe; `perform` returns `Done`, `Exit` or `Open(folder)` so the part that starts Explorer stays in
`gui`), `instance` (mutex `Local\system-audio-fx-tray`), `autostart` (`HKCU\...\Run`, value
`system-audio-fx` with the quoted path; the menu check is read from the registry), `log`
(`logs\tray.log`, 512 KB then `.1`; in debug also on stderr) and `gui` (`tray-icon`: icon from
resource 1 of `tray.rc` = `assets/tray.ico`, menu rebuilt only when the model changed, checked
every 2 s and after every click; a loop of `MsgWaitForMultipleObjects` and `PeekMessageW` on the
main thread instead of timers or `GetMessage`, so clicks, the refresh and the exit are all
handled in one place). 22 tests for these (the registry tests use a key of their own under HKCU).
`tokio`'s `signal` feature is gone: Ctrl+C was only for the console build. By hand: the debug
program started, showed the icon without an error, answered `sfx-ctl preset list` on the pipe,
a second start exited at once with a line in the log. The ACLs of `ProgramData` already let a
normal user create files in `presets\`, `logs\` and next to `tray.json` (Users have write-data
on subfolders), so the scripts did not need to change; files made by an administrator's shell
(as in the tests so far) belong to that administrator and a normal-user tray could not replace
`tray.json` there. Release is a GUI program (subsystem 2), debug a console one (3).
**On the desktop** (release `sfx-tray.exe` started from a normal PowerShell): a click on `Flat` in the
menu applied it (`preset list` then marked `Flat`); "Start with Windows" wrote
`HKCU\...\Run\system-audio-fx` with the quoted path of the exe and the second click removed it;
"Exit" ended the process and the log has `the tray stopped`, with no `ERROR` line in the whole log.
`save "Test2"` from `sfx-ctl` worked while the tray ran. The owner then confirmed the rest as
good: the icon (placeholder) and its tooltip, `Test2` showing up in the menu by itself,
"Open presets folder", and the second start doing nothing visible. M4 step 3 is done.

### D-60 · M4 step 4: a file per endpoint, a target for every command, rules by hand (refines D-49)
Decided with `/grilling` (12 questions) after the spike of D-49. **The APO** keeps the GUID from
`PKEY_AudioEndpoint_GUID` (lowercase, no braces, validated so it can never carry a path into a file
name) and, when the stream starts, reads `config\<guid>.json` if it exists, else `config.json`; it
looks every 500 ms and switches, with the usual graph crossfade, when the first appears or goes
(`ConfigReloader` over a list of candidates). Its shared file is `run\<guid>.bin`; without an ID
it keeps `config.json` and `run\default.bin`. **The tray** manages the active endpoints that
have our CLSID in any `FxProperties` slot (a read-only registry scan on demand, no watcher).
Every command works on one **target**: the endpoint the request names (optional `endpoint` field,
protocol still version 1, `--device` in `sfx-ctl`), else the Windows default playback device if
it is managed, else the only managed one, else `no_endpoint`; with no managed endpoint the target
is the shared `default` files, so the tray still works before anything is registered. Files are
made lazily (`preset apply`, `save`, a rule), `sfx-ctl device reset` deletes one, `status` lists
every managed endpoint (`not_running` when idle) and `devices` lists them with their config and
preset. `tray.json` keeps `devices.<guid>.current_preset` and `rules: [{device, preset}]`, written by
hand; a rule is applied at tray start only to a plugged-in managed endpoint with no file of its own
(a starting point, not a law). The menu is flat with one endpoint, a submenu per endpoint with two or
more. Rejected: the fallback of D-49 (one `config.json` rewritten when the default device changes,
not needed: the ID is there), the long device ID `{0.0.0.00000000}.{guid}` as a file name (needs
encoding; its GUID is the same), a watcher on the registry (one more thread for a rare case), copying
`config.json` to every endpoint at start (editing `config.json` would stop doing anything),
applying rules at every start (a `save` would be lost), commands for rules (`sfx-ctl rule`, later with
the interface), an error instead of the shared files when no endpoint is managed.
**Verified on the desktop (HyperX Cloud 2, EFX, release build):** `endpoint: c9e83f64-...` in `apo.log`
at `Initialize`; `run\c9e83f64-....bin` made; a file created by hand and then by `preset apply` was
taken in within 0.5 s and the removal gave `config.json` back (`config file is now ...`); `sfx-ctl
device list`, `status` (name, meters), `params` and `set` (live value in `status` and `apo.log`) and
`clear` all worked on the endpoint; after a restart of the tray the rule applied `Bass boost` to
the endpoint without a file (`rule: preset "Bass boost" applied to HyperX Cloud 2`) and `tray.json`
kept the rule when the tray rewrote it. Not run: the submenu (one endpoint only; covered by tests),
two endpoints at once and `device reset` on an existing file (covered by tests; run for real in
step 7, see D-62).

### D-61 · M4 step 5: rules per application, the return restores what was there (refines D-51)

Four values chosen by Claude as the recommended defaults, **not** answered by the owner (who said
"fă cu valorile recomandate"); change any of them whenever the owner wants. (1) **Return:** a rule
that begins writes its preset into the endpoint's own file and saves in `tray.json`
(`devices.<guid>.rule_base`: the text before or none, the preset that counted, what the rule wrote);
about 3 s after the application is gone the tray puts the old text back (or removes the file), but
only while the file still holds what the rule wrote: if the owner applied another preset meanwhile,
that stays. The `rule_base` survives a restart: a new tray ends a rule whose game is gone, and
continues one whose game is still there. (2) **Sessions:** the tray's loop looks every second at the
WASAPI sessions (`IAudioSessionManager2`; only Active ones count, the system sounds are skipped,
exe name from the process ID) of the endpoints some rule can apply to; no notifications. (3) **Rule shape:** `{app?,
device?, preset, name?}`, at least one of `app` and `device`; with only `device` it stays the start
rule of D-60. (4) **Endpoints:** an `app` rule applies on every managed endpoint where that
application has a session, or only on its `device` when it names one; each endpoint has its own
clock. Rejected: WASAPI session notifications (COM callbacks and threads for a one-second gain),
returning to a fixed "default preset" (it would erase what the owner had), restoring without
comparing (it would undo a change the owner made during the game), watching the process list
instead of sessions (a program that is open but silent would trigger the rule).
**Changed by the owner after the first desktop run:** only Active sessions count, not Inactive
ones as D-51 said. On the desktop Discord kept an Inactive session open after the call ended, so a
rule would have stayed on while Discord was open; Brave playing a video is Active. Rejected: Active
or Inactive (a rule per program that merely stays open), a per-rule `when` field (not needed yet).
Cost: in a game, a silence longer than 3 s ends the rule and it begins again when sound returns.
**Verified on the desktop (HyperX Cloud 2, `discorddevelopment.exe` as the stand-in):** `Vocal` was
applied one second after the tray started while Discord was Active and, on a later call, at the
first sound; it ended about 3-4 s after leaving the call and the old file (Bass boost) was back,
`rule_base` gone; a tray started with a rule left in `tray.json` and the program silent ended it
after about 5 s. Two endpoints at once were run in step 7 (see D-62); two rules fighting for one
endpoint are covered by tests only.

### D-62 · M4 step 6: global shortcuts from `tray.json`, balloons through `Shell_NotifyIconW`

Chosen by the owner (recommended options): a shortcut does `preset <name>` or `next` / `previous`
(the good presets in the order of the menu, going round; without a current preset `next` is the
first and `previous` the last); it acts on the `device` it names, else on the Windows default
device (D-60); written by hand in `tray.json` as `hotkeys: [{keys, preset | action, device?}]`
(keys like `Ctrl+Alt+F9`, parsed by `global-hotkey`), read when the tray starts. Notifications:
balloons through `Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)` on the icon's own entry (Windows 11
shows them as toasts), for the result of a shortcut (`Bass boost on HyperX Cloud 2`) and for
errors (keys taken by another program, keys not understood, missing preset); not for the rules per
application (a game would give one at every start and end of sound). `tray-icon` has no
notification API and does not say which `uID` it gave the icon, so `notify::Balloons::find` tries
ids 1..8 with an empty balloon and keeps the one Windows accepts; without one, balloons are off
and the log still says everything. Defaults chosen by Claude, changeable: the same keys twice
keep the first entry, an entry with neither or both of `preset` and `action` is refused with a
line in the log and a balloon, the others still work. Rejected: WinRT toasts with an AUMID (more
code and a probable Start-menu shortcut for an unpackaged program), `sfx-ctl hotkey` commands (the
interface will do it), fixed keys in the code, `bypass` and `reset` actions (no bypass command in
the service yet), a balloon for each rule begin/end.
**Verified on the desktop (HyperX Cloud 2):** the icon had id 2 (found by the probe); four shortcuts
registered; F10 (Flat), F9 (Bass boost), F12 (next) and F11 (previous) each applied the right
preset, going round, and the APO loaded it within 10 ms; a balloon appeared for every press.
Found in the run: `device list` still said `rule: Vocal` after a preset chosen by hand during the
rule, because the `rule_base` lives until the rule ends; it now shows the rule only while the file
still holds what the rule wrote (D-61). Not run: keys taken by another program and the balloon for
an error (tests and the log only).
**Step 7 (HyperX Cloud 2 and VG248 registered together, M4's last step):** both endpoints ran at once
with their own `run\<guid>.bin` and config; Discord's rule applied on the monitor, where it had its
session, and the stale rule left on the HyperX ended with "changed meanwhile, left as it is"; a
shortcut with a `device` changed only the monitor (`Bass boost on VG248`); `device reset` on its
file gave `config.json` back in under 2 s and the second reset said "no config file of its own"; a
`set pre.gain_db -12` on the monitor glided without a click (heard by the owner) and left the
HyperX alone; the menu had a submenu per endpoint. No decision changed.

### D-63 · M5 scope: library + service + admin CLI; devices from `install.json`; slot by rule
Decided with `/grilling` (17 questions, all recommended options chosen). M5 delivers one crate,
`sfx-install-service`: a library (planner, `Registry` trait, backup, `install.json`) and one
`.exe` with subcommands (`run` = the service entry, `install`, `uninstall`, `update <dll>`,
`device add|remove|list|repair`, `status`, `simulate-driver-update`). It rewrites the `.ps1` scripts in
Rust (D-19); the MSI installer stays in R. The owner picks devices with the elevated CLI
(`device add <guid>`), which writes `ProgramData\system-audio-fx\install.json` (admin-writable
only); the tray has no path to HKLM, and M6 will launch the same CLI with a UAC prompt. Slot
chosen at `device add`: EFX if empty, else the first free of MFX, SFX (D-34: it depends on the
device), `--slot` overrides it, and the choice is stored. A foreign APO is never replaced without
`--replace`; a repair repeats the stored choice. Rejected: a pipe from the tray to the service
that edits HKLM (a standard user could register an APO in `audiodg`), every device automatically
(Dolby/Realtek devices, no opt-out), always EFX (does not run on the laptop endpoint), trying slots
at run time (needs playing sound and several audio restarts), only a service with the scripts kept
(two copies of the same logic), an installer inside M5 (belongs to R).

### D-64 · M5: detect with registry notifications, repair without surprises, tell the tray by a file
The service watches `MMDevices\Audio\Render` (subtree) with `RegNotifyChangeKeyValue`, debounces
about 2 s, ignores its own writes, and does a full check every 5 minutes (DLL, COM and APO keys,
the slot values of every device in `install.json`). It repairs every GUID of `install.json` that
still exists in the registry, even if the device is unplugged; a vanished GUID is `missing` (no
matching by name, two identical headsets could get mixed up). At most 3 repairs in 10 minutes
per device, then `conflict` (retry once an hour or `device repair`), so a driver or installer
that keeps rewriting the slot cannot start a loop. After a repair the service first tries
without restarting `audiosrv`; only if the step-1 spike shows that `audiodg` does not pick the
value up live, it restarts when no audio session is active and the tray says so. "Audio
enhancements" off is detected and shown (`enhancements_off`), never changed: balloon and a menu
item "Open sound settings" (`ms-settings:`). The service (session 0, cannot show anything) writes
`state\install-status.json` atomically (per device: ok, repaired at, missing, conflict,
enhancements_off, plus an event counter); the tray reads it in its once-a-second loop and gives a
balloon on change. Rejected: polling every 30 s (slow and wasteful), `IMMNotificationClient`
(COM in a service, does not cover a missing DLL), a read-only second pipe (more async code), the
Windows Event Log (hard for the tray to read), restarting audio after every repair (can cut a
film or a game), fixing `Disable_SysFx` automatically (undoes the user's choice).

### D-65 · M5: structure, backup, DLL source and migration
A pure `plan(wanted, observed) -> actions` tested with a fake `Registry` (like `Runner` and
`apprules`); the Windows layer is thin and holds the `unsafe`; no `tokio`: a main thread, a stop
event and the registry event. Start type Automatic, restart on failure, log in
`logs\install-service.log`. Fact found: an endpoint's `FxProperties` is owned by SYSTEM and
`Administrators` have `SetValue`, so SYSTEM needs no ACL change. Backup per device: the original
slot values go into `install.json` and a `reg export` into `backup\`; `device remove` restores
them, `uninstall` removes the service, the DLL, the COM/APO keys and every device; the service
never deletes anything on its own. DLL: `install` keeps a source copy in
`Program Files\system-audio-fx\bin\` (mirrored to System32 only if the spike says it must be
there); the service checks presence and hash and restores from the source copy; a new DLL goes in
only with `update <path>`, which stops audio once, announced. The D-25..D-34 spike has the DLL in
System32; Program Files was only tried before the VERSIONINFO, so step 1 tests it again.
Migration: `unregister-apo.ps1` on each endpoint, then `device add`; no importer of old backups;
the scripts are deleted after the real test (git keeps them), `trace-apo.ps1` may stay as a
debug tool. Rejected: a service on `tokio` (a runtime for a few checks a minute), PowerShell
launched by the service (nothing to test, against D-19), two crates (`install` and `service`)
sharing a core, re-saving the "original" at each repair (could record what a driver put over
ours), automatic DLL updates (an unrequested audio restart).

### D-66 · M5 step 1 (spike on the desktop): Program Files works; "Audio enhancements" is `FxProperties ,5`
Three facts, all read on the desktop (HyperX Cloud 2 and VG248, EFX). (1) **The DLL loads from
`C:\Program Files\system-audio-fx\`**: `apo.log` shows `LockForProcess: ok` and 98961 / 280623 blocks
with that DLL only (none in System32), so the VERSIONINFO was the missing piece of D-25 and
System32 is not needed; the mirror in System32 of D-65 is dropped. (2) **An editing of the slot value does not
reach a running graph:** with the value removed for 10 s and written back, `audiodg` logged no
`UnlockForProcess` and no new `LockForProcess`; only a restart of `audiosrv` unlocked the old
instance and a new `audiodg` locked it again. Not yet known: whether a value written while no
graph is open (after a real driver update, which rebuilds the graph) is taken at the next
stream without a restart; the answer decides how often the service must restart audio (D-64),
and is measured in steps 3 and 6. (3) **"Audio enhancements" off** adds the DWORD `1` to the
endpoint's `FxProperties` as `{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5` (it was absent before);
turning it on again **deletes** the value. So the service reads: present and non-zero = off. Seen
on the HyperX; the other values that differed between the two snapshots
(`Properties {1e94c58f-...},2`, a few bytes) changed on both endpoints and are not related.
Method: a temporary script and read-only snapshots of the registry (not kept in the repo).

### D-67 · M5 step 2: the library, with one `System` trait instead of a `Registry` trait
`sfx-install-service` has `slot`, `config`, `system`, `plan`, `device`, `limiter` and `fake` (45
tests, all without Windows). **One trait, `System`,** holds every read and write on the machine
(endpoint exists, read and write one slot, "enhancements off", the two class registrations, the
DLL) instead of D-65's `Registry` trait: the DLL and the classes need the same fake. A slot is a
`SlotValues { clsid, modes }` with `None` for a missing value, used for what is there, what we
want and the saved original, so one `write_slot` covers register, repair, restore and clear.
`observe` makes an `Observed` (a read error on one device marks only that device; one on the
DLL or the classes fails the whole look), `plan` is a pure function over it, `Plan::limit` asks
the `RepairLimiter` (keys: each device GUID and `"files"` for the DLL and classes together) and
`apply` runs the actions in order, files first, without stopping at a failure. The
limiter's retry is exact: after the hour one attempt is allowed and a second failure inside the
window is a conflict at once (no three new tries). `add_device` refuses an endpoint that already
holds our class in any slot (registered by the old scripts: unregister first, D-65); `remove_device`
restores the original only while the slot still holds our class. `write_atomic` moved from
`sfx-tray` to `sfx-ipc::files` (the tray re-exports it) and `paths::install_path()` was added.
Left for step 3 because they need Windows: how `DllState::Different` is decided (hash of the
installed DLL against the source copy), the `reg export` into `backup\`, and the ACL of
`install.json` (admin-writable only, D-63). Rejected: two traits (`Registry` and `Files`)
that every fake would implement together; a limiter that clears its history after the hour (three
free tries every hour against a driver that undoes each one).

### D-68 · M5 step 3: the real `System` on `winreg`, the CLI, and `install\` as a locked folder
**Registry:** `WindowsSystem` implements `System` with `winreg` (safe API, no `unsafe` of ours) and
`std::fs`; the registry root is a parameter, so 9 tests run the same code against a scratch key
under `HKCU` without administrator rights, and one of them is the whole driver-update repair.
`write_slot` opens `FxProperties` with only `KEY_SET_VALUE` (Administrators have no `CreateSubKey`
there, D-23) and writes the class ID last when it goes in and first when it goes out. A class is
`Ok` when its values equal the ones the old scripts wrote (checked against the real machine: the
scripts' registration reads `ok`). `DllState::Different` is a byte comparison of the installed DLL
with the source copy (600 KB, no hash crate); without a source copy it is `Ok`. **Layout (D-65
refined, D-66):** `Program Files\system-audio-fx\sfx_apo.dll` is what `audiodg` loads and what the COM
class points at, `bin\sfx_apo.dll` is the source copy; no System32. **CLI** (`clap` + `anyhow`,
one `.exe`): `install [--dll]`, `update <dll>`, `uninstall`, `status`, `device list [--all]`,
`device add <guid> [--slot] [--replace] [--restart-audio]`, `device remove`, `device repair [guid]`.
`device add` refuses before the classes exist, exports the endpoint's `FxProperties` with `reg
export` into `backup\` first, then registers, then saves `install.json`. Audio is stopped and
started with `net` and `sc` (the old scripts' way; `while_stopped` starts it again whatever the work
returned) only for `update`, `uninstall` and `--restart-audio`. **Permissions:** `install.json` moved
to `ProgramData\system-audio-fx\install\install.json` (changes D-63's path): Users may create files
in `system-audio-fx` (found with `icacls`), and an atomic write makes a new file that would not
keep an ACL set on the old one, so the folder carries it (inheritance removed; SYSTEM and
Administrators full, Users read); `backup\` is Administrators and SYSTEM only. `prepare_folders`
also makes `logs`, `config` and `run` with the old scripts' permissions. Rejected: `windows` crate
registry calls for this step (more `unsafe` for the same result; step 4 brings it for
`RegNotifyChangeKeyValue`), a hash crate, the service API for stopping audio, a command to adopt a
registration made by the scripts (D-65: unregister first).
**Verified on the desktop (elevated):** `unregister-apo.ps1 -BackupDir` for each endpoint, then
`install`, `device add c9e83f64-... --slot efx --replace` and `device add 35393ece-...
--restart-audio`: `status` reads DLL, classes and both devices `ok`; `install.json` kept the
original EFX of the HyperX (Equalizer APO's `{EC1CC9CE-...}`, `replace: true`) and `null` for
the VG248; the new `audiodg` locked the APO on the HyperX; `install\` has the intended ACL and
`backup\` refuses a normal user. Not run for real yet: `update`, `uninstall`, `device remove` and
`device repair` (covered by tests; `repair` is exercised for real in steps 4 and 6).

### D-69 · M5 step 4: the service loop, the status file and what is left for later
**Loop (`daemon`, `checker`):** a look at the start, then after every change under
`MMDevices\Audio\Render` (`RegNotifyChangeKeyValue`, subtree, a debounce of 2 s, re-armed before the
look) and every 5 minutes; each look is `Checker::check`: read `install.json` (a broken file keeps
the last good list and is said once), `observe`, `plan`, `Plan::limit`, `apply`, then the status.
The service's own writes wake it once more; that look finds everything fine and costs a few
reads, so there is no filter for "our own writes" (it would need the writer's identity). **Status
file** `state\install-status.json` (`StatusFile`, version 1): `events` grows by one when a device or
the files changed in any way (also `repaired` back to `ok`), `updated` is refreshed at least every
60 s so a stale file means a dead service, and each device keeps `repaired_at` after it is `ok`
again, because a repair shows as `repaired` for only the 2 s until the echo look: **the tray must
react to `events` and `repaired_at`, not to the word `repaired`.** The counter continues from an
existing file after a restart. **Windows service** `SfxInstallService` (`windows-service`): LocalSystem,
automatic start, restart after a crash (5, 30, 60 s), runs `bin\sfx-install-service.exe run`; `install`
stops it, copies this program to `bin\`, creates or corrects the service and starts it; `uninstall`
removes it first so that it does not repair what is being taken away. The only new `unsafe` is
`watcher` (an event, the registry notification and one `WaitForMultipleObjects`, 2 tests against
the real registry). `run --console` runs the same loop in a terminal (Ctrl+C), for debugging;
`simulate-driver-update <guid>` removes our values from a device. The file logger moved from the
tray to `sfx-ipc::log` (like `write_atomic`), the service logs to `logs\install-service.log`.
**Not done at first (deviation from D-64), done in D-72:** the service does **not** restart `audiosrv` after a
repair. The spike (D-66) showed that a running graph ignores a value written under it, but not what
Windows does after a real driver update (rebuilds the graph by itself, or not), and the check "no
audio session is active" needs COM in a service; both are measured in step 6 and the restart is
added then, with data. Until then a graph that already runs takes the repair after `device repair
--restart-audio` or any restart of the audio service. Rejected: restarting after every repair (cuts
a film), ignoring our own writes by timing (fragile), polling only.
**Verified on the desktop (elevated, real service):** `update` (audio restarted once), `install`
(service created and started), `status` shows `Service Running`; the first look wrote the status
(`events` 1); `simulate-driver-update` on the HyperX was repaired 2.3 s later (`repaired the efx slot
of c9e83f64-...` in the log, `repaired_at` set, `events` 3 after the echo look), twice in a row. Not
run yet: a conflict (four simulations in 10 minutes), a crash restart of the service, `uninstall`.

### D-70 · M5 step 5: the tray reads the install status file
**Where the types live:** `StatusFile`, `DeviceStatus`, `DeviceState` and `FilesStatus` moved from
`sfx-install-service` to `sfx_ipc::install_status` (with `parse`, `to_json` and `same_news`); the
service keeps only the function `status::build`. The tray must not depend on the install crate
(it would pull `winreg`, `windows-service` and the CLI into the tray), and a Rust `impl` must sit
in the crate that defines the type, so the methods moved with it. Rejected: the tray with its own
copy of the JSON structs (two definitions drift apart).
**Rules (`sfx-tray::installwatch`, pure, a passed-in clock):** no file means silence (the service
is optional); the first look reports only what is wrong now (a problem state, enhancements off, the
files), not old repairs; after that nothing happens while `events` is the same, and a diff says
what is new: `repaired_at` changed → "Registration restored on <device>", a problem state entered
→ a balloon with the detail, enhancements newly off, the files repaired or broken. If `updated` is
older than 15 minutes the service is taken as dead and that is said once until it is fresh again.
Device names come from the same `devices` call the menu uses, with the first 8 characters of the
GUID as a fallback. The balloons and the log line are the same text.
**Menu:** "Open sound settings" is always shown and runs `explorer ms-settings:sound` (`Action::
OpenSoundSettings` → `Outcome::OpenUri`), the place where the owner turns "Audio enhancements"
back on. Not done: a warning line in the menu when a device is in conflict (balloons only for now).
**Checked:** 10 tests of `installwatch`, 2 in `app`, the menu test; the whole workspace builds,
589 tests pass, clippy and fmt are clean. **On the desktop:** the owner ran the new tray with the
service active (a simulated driver update, the menu item, enhancements off) and everything worked.

### D-71 · M5 step 6: a real driver update gives the device a new endpoint; the service follows it
**What the real test showed (HyperX Cloud 2, "Update driver" → pick the same generic USB audio
driver, then the restart Windows asked for, together with a Windows Update):** the old endpoint key
`{c9e83f64-...}` was **deleted** and a new one `{dfd03a1c-...}` appeared for the same USB adapter
(`{b3f8fa53-...},2` = `{1}.USB\VID_0951&PID_16A4&MI_00\...` and the same name "HyperX Cloud 2"). Its
EFX slot held Equalizer APO's `{EC1CC9CE-...}`, not ours (who wrote that is unknown). The service
only said `missing` for the old GUID, forever. D-63..D-65 assumed that a driver update removes our
values; it can also change the device's identity.
**Decision (owner, `AskUserQuestion`):** follow the device automatically and move its settings.
`install.json` keeps an `identity` per device (the adapter instance and the endpoint name), learned
at `device add` or at the first look. When a managed endpoint is gone and **exactly one** endpoint
that nobody manages has the same identity, `adopt` registers the APO there in the same slot and with
the same `replace`, swaps the entry (the saved original becomes what the new endpoint held, so
`device remove` puts back the right thing), renames `config\<old>.json` to `<new>.json` (not over an
existing one) and writes the move into `install.json` (`moved`, kept for a week, at most 10). The
service copies `moved` into the status file; the tray moves its own settings (`tray.json`: the
remembered preset, the rule in force, rules and shortcuts that name the device) once per run,
and says so in a balloon. Two candidates, or two gone devices claiming one endpoint, are not guessed:
the old entry stays `missing` and the balloon tells the owner to run the new
`device adopt <old> <new>`, which does the same by hand. A saved `install.json` that does not parse
is never overwritten by a follow. **Rejected:** only telling the owner (not "repair automatic");
following without moving the settings (the EQ would be lost at every update); matching by name only
(two "Speakers" on different adapters); the tray editing `install.json` or the service editing
`tray.json` (each file keeps one writer; `moved` is the message between them).
**Limits:** a device the user renamed in Windows before the update has another name on the new
endpoint and is not matched (use `device adopt`). The old entries made before this step get their
identity only while their endpoint still exists. **Checked:** 17 new tests (matching rules, the
whole follow through `Checker`, a broken file, the registry code on a scratch key, the tray's state
and the balloon); 606 tests in the workspace. **On the desktop:** `device adopt` (the manual path)
moved the HyperX from `c9e83f64` to `dfd03a1c`: `install.json` holds the new id with `replace`, the
original `{EC1CC9CE-...}`, its identity and the `moved` entry; `config\<new>.json` exists;
`tray.json` (preset, rule) names the new id; the tray logged and showed the balloon.
**The automatic path on a real update (second driver update, same HyperX):** the endpoint changed its
GUID twice in 30 s (`dfd03a1c` -> `68fb8b6c` -> `73d52d70`); the service followed each one without any
command (about 1 s after Windows created the new key and deleted the old one), the settings moved
along (`config\73d52d70.json`, a `moved` chain of three entries) and the tray gave a balloon each time.
The new endpoint's `original` is empty: this time the driver did not copy Equalizer APO's value.
**Real tests of the CLI (owner, elevated, from `target\release`):** `device repair` by hand with the
service stopped puts the slot back and the second run says "Nothing to repair"; `update` stops audio
once and copies the DLL; `uninstall` removes the service, the COM and APO keys, the DLL and `bin\`,
gives HyperX its `{EC1CC9CE-...}` back and leaves the VG248 slot empty, keeps config, logs and the 19
backups; `install` plus two `device add` bring both back (`ok`) and `moved` survived. The old
scripts are deleted (git keeps them); `trace-apo.ps1` stays and no longer needs `apo-common.ps1`.
**Order of events and the audio restart (measured):** Windows creates the new endpoint key, then deletes
the old one (0.3 s later); the service registers the slot about 1 s after that. `audiodg` (same pid
all along) only probed our DLL (created and destroyed after 0 blocks, no `Initialize`, no
`run\<guid>.bin`) and did not process the new endpoint; after `Restart-Service audiosrv` the log
showed `shared memory open`, `config file` (the moved one) and `LockForProcess` on it. So after a
real driver update the repair needs an audio restart to take effect; the policy for that (when, who
decides, how it is announced) is still to be decided with the owner. **Left over:** `run\<guid>.bin`
of vanished endpoints is never deleted.

## D-72 · The service restarts the audio service by itself after a repair (M5 step 6)

The second real driver update (D-71) showed that a repair is not enough: `audiodg` only probed our
DLL on the new endpoint and processed nothing until `Restart-Service audiosrv`. **Decision (owner,
`AskUserQuestion`):** the service restarts the Windows Audio service **at once** after a successful
repair (slot, DLL or class) or a follow, without waiting for silence, and the sound stops for 2-3
seconds. Limits so that a driver that keeps undoing us cannot cut the sound in a loop: at least 20 s
between two restarts (a held-back one is retried every 5 s, not every 5 minutes) and at most 3 in 10
minutes (then one warning in the log, and `device repair --restart-audio` still works by hand). A
restart that fails is logged and counted, never retried in a loop; `audio::restart_quietly` starts
the service again even when stopping it failed, and tries the start twice. The time goes into the
status file (`audio_restarted`) after the status of the repair, and the tray says so in a balloon
(the old "applies the next time Windows restarts its audio engine" is gone from its texts).
**Rejected:** waiting until no audio session is active (the plan of D-64 and D-69: the owner prefers
the effect at once to a delayed one; it also needed WASAPI in a service), a menu item "Restart audio"
(a channel from the tray to the service), only telling the owner. **Limits:** a film or a call stops
for a moment at every driver update; the first look after the service starts also restarts audio if
it had to repair something. **Checked:** 10 new tests (the policy alone: nothing, one restart, the
cooldown, the limit, a failed attempt; the checker: a repair, a follow, a quiet machine, a second
repair in the cooldown, a failed restart, the time kept across a service restart; the tray's balloon
once and not at the first look); 616 tests in the workspace. **On the desktop:** `simulate-driver-update`
on the HyperX: the slot was repaired, the old `audiodg` (pid 16680) stopped its stream within 0.3 s
and the new one (pid 12064) opened `run\73d52d70-....bin` with the moved preset (preamp -3 dB, 3
bands) and locked the stream about 3 s after the repair, with no command from the owner; the status
file got `audio_restarted`. Two simulations 9 s apart: the first was restarted at once (00:06:31), the
second repair waited (the service looked again every 5 s) and its restart came at 00:06:54, 23 s
after the first; the rebuilt tray gave both balloons ("Registration restored...", "Windows audio was
restarted..."), twice. The limit of 3 is covered by tests only. The service log
writes the lines of one look together, so "restarting" and "running again" show the same
timestamp; the restart itself took about 5 s.

## D-73 · The service deletes the shared files of vanished endpoints (M5 step 6)

After two driver updates `run\` still held `c9e83f64.bin` and `dfd03a1c.bin`. At every look the
service deletes `run\<guid>.bin` when the GUID is neither in `MMDevices\Audio\Render` nor in
`install.json` (a managed device that is only unplugged keeps its file); `default.bin` and anything
that is not a GUID are never touched, nothing is deleted when the registry lists no endpoint at all
(more likely a failed read), and a file that is still open just stays until a later look.
**Rejected:** the APO deleting its own file (it runs in `audiodg` and does not know the endpoint is
gone), the tray doing it (the service already has the registry and the lists), also deleting
`config\<guid>.json` (those are the owner's settings; they move with a follow, D-71). **Checked:** 4
tests (the vanished one goes and the rest stays, a managed unplugged device, an empty registry list,
no folder given); 620 tests in the workspace. **On the desktop:** after `install` of the new exe the first look deleted
`c9e83f64.bin` and `dfd03a1c.bin` and logged "removed 2 shared file(s)"; the two live ones and
`default.bin` stayed.

## D-74 · The interface is built with GPUI (M6)

Decided with `/grilling`. **Decision (owner):** GPUI, with `gpui` and `gpui_platform` at the exact
version `=0.3.0` from crates.io (pre-1.0, so an upgrade is its own step; no fork, so the types are
not mixed) and `gpui-component =1.0.0` for the plain controls (it depends on exactly `gpui =0.3.0`);
the EQ curve, the meters and the chain list are drawn by us. Windows: Direct3D 11 and DirectWrite;
a `--release` build needs `fxc.exe` of the Windows SDK (present on the desktop, SDK 10.0.26100).
The theme follows Windows (light or dark). **Safety net:** step 1 of M6 is a spike (a window with the
EQ curve dragged with the mouse on fixed data); if it fails on build, 60 fps, text or DPI, we go to
Slint and grill only what changes. **Rejected:** a prototype in all three candidates (the owner had
decided), Tauri (a JS/TS stack next to Rust), a GPUI fork (a small group of maintainers).

## D-75 · M6 scope, the pipe methods for the interface and how edits apply

**Scope of v1:** chain editor (reorder, bypass, add, remove), EQ curve, preamp, balance, presets,
a device selector (default: the Windows default device), live meters. Spectrum, A/B, CPU and latency
per effect and undo come later in M6, each decided when reached; rules per application, shortcuts
and device registration stay in files and the CLI. **Pipe:** new methods `config_get`,
`config_set` (the whole chain, validated by the tray with the compiler, written atomically) and
`effect_types` (the catalogue from `ParamInfo`, so the effects of M7 show up without UI code). Every
config has a generation number that grows with every write; `config_set` carries the generation it
started from and is refused if it is no longer current, and the interface reloads with a short
message when something else changed the config (an app rule, `sfx-ctl`, a shortcut). **Edits are
live:** a slider uses `set` (glide), a structural change uses `config_set`, no Apply button; a preset
is saved explicitly and "Revert" goes back to the last preset. Meters come from `status` at about
30 Hz over the pipe. **Process:** `sfx-tray` starts `sfx-ui.exe` from "Open", one instance, closed
like a normal window. **Code:** a pure, tested model (chain state, EQ curve, Hz/dB to pixels) and a
thin GPUI view; the pipe goes through a background thread with the blocking `sfx-ipc` client, no
`tokio` in the interface; the curve comes from a new frequency-response function in `sfx-dsp`, so
what is drawn uses the coefficients of what is heard. **Rejected:** a draft with an Apply button
(the EQ would not answer to the slider), last write wins (a rule's preset could be overwritten
unseen), small chain operations in the pipe (much more code in the tray now), the interface
writing preset files itself (breaks "only talks to the service"), reading the mapped file from the
interface (the layout would leak), formulas written again in the interface (what is seen could drift
from what is heard).

## D-76 · M6 step 2: the revision of a config is a hash of its file; the catalogue comes from the effects

Refines D-75. **Decision:** `config_get` returns a `revision`, a hash (FNV-1a, 16 hex digits) of the
text of the file the engine reads, and `config_set` must send it back; `none` stands for "no
config file yet". The rule is the same as the "generation number" of D-75, but a hash also sees a
hand edit, a preset applied by a rule or `sfx-ctl`, and a file moved by the install service, which
a counter kept in the tray would miss, and it needs no state to keep. `config_get` gives the file
with the live values laid over it (what is heard), `config_set` refuses a stale revision
(`config_changed`) or a config the engine would not read (`bad_config`: the strict parse of
`sfx_engine::Config`), passes on the compiler's warnings, writes the endpoint's own file
atomically and drops the live values like a preset does; two `config_set`s cannot both pass
(a lock around compare and write). `effect_types` is built in `sfx-engine::catalog` from the
effects' own `params()`, so ranges cannot differ from what an effect enforces. Nodes need an `id` for
live sliders (D-47): the interface gives them when it adds an effect. **Rejected:** a counter in the
tray (blind to hand edits), a counter in the shared file (it exists only while an engine runs),
the types of the catalogue in `sfx-ipc` (it would have to depend on `sfx-engine`; the pipe carries
them as JSON values). **Limits:** the compare and a rule's write (`begin_rule`) are not under one lock,
so a rule that writes in the same few milliseconds can still be overwritten; the next `config_get`
shows what happened. **Checked:** 22 new tests (catalogue 5, protocol 1, tray 13, over the real pipe
1, `sfx-ctl` 2); 644 in the workspace (622 before); not yet run on the desktop (the running tray is the
old build).

## D-77 · M6 step 3: the curve is computed in `sfx-engine`, from the filters that run

Refines D-75 ("a new frequency-response function in `sfx-dsp`"): the function was already there
(`Coefficients::magnitude_db`, tested to 1e-9 against the theory), so `sfx-dsp` got nothing new. What was
missing is the step from a config to its filters, which only `sfx-engine` knows (limits, default Q,
band kinds). **Decision:** `ParametricEq::response_db(freqs, sample_rate)` is the combined curve of the
bands as the EQ accepted them (values limited like the engine limits them), `Band::response_db` is one
band's shape and `Node::response_db` the node's curve: an EQ's, a flat line at a preamp's gain, 0 dB for
a balance (its two sides differ). The sample rate is a parameter because the curve bends near Nyquist
(the stream's rate comes from `status`). **Rejected:** a curve formula in the interface (D-75), an
overall chain curve with the automatic headroom (the headroom is a separate gain; the interface can show
it next to the curve), putting the config-to-filter step in `sfx-dsp` (it would have to know `Config`).
**Checked:** 5 tests, among them one that runs a sine through the real compiled graph at six
frequencies and finds the same gain as the curve within 0.05 dB; 649 tests in the workspace.

## D-78 · A node can be bypassed, with a `bypass` field in the config (M6 step 4)

D-75 promised a bypass for each effect in the chain editor, but the config format had none.
**Decision (owner, `AskUserQuestion`):** every node may carry `"bypass": true` (missing means false and
is not written back, `version` stays 1, so every old file still reads). The compiler leaves a bypassed
node out like a neutral one, so live parameters, the plan diff and the glide work as before; a
bypassed EQ no longer asks for automatic headroom, its curve is flat (`Node::response_db`), and its live
paths still exist (moving them changes the file's meaning, not the sound). The values stay in the file,
so switching the node on again gives back what it was. **Rejected:** no bypass in v1, and a bypass
kept only in the window (it would vanish with the window and never show in presets). **Checked:** 4
tests (read and write, switch back on, the engine drops it with no warning, live paths stay).

## D-79 · M6 step 4: the interface's logic is a library, `sfx-ui` has a lib and a bin

**Decision:** `sfx-ui` is a library (`catalog`, `chain`, `plot`, `link`) and a thin binary (the GPUI
window). `Chain` holds the config the tray sent and its edits (add, remove, move, bypass, band edits,
limited to the catalogue's ranges) and says for each edit whether it is `Live` (the node has an `id`:
send `set`, it glides) or `Structure` (send the whole chain with `config_set`); new effects get an `id`
(`preamp-1`, ...) and nodes loaded without one go through `config_set`, nothing is rewritten behind the
owner's back. `Axes` is the plot's geometry. `Link` is one thread with the blocking `sfx-ipc` client:
it connects (and again after a loss, every second), loads the config, catalogue, devices and presets,
asks for `status` about 20 times a second (the tray's answer takes about 40 ms, so 30 Hz is not
reachable), looks twice a second whether the revision changed (D-76), sends only the latest value of
each live path, and says a refusal of `status` once. A missing config is an answer (`config: None`): the
window starts empty and the first push uses `REVISION_NONE`. **Rejected:** `tokio` in the interface,
one thread per request, polling the config at the meter rate. **Known cost:** `set` goes through the
tray's `alive_file`, which waits about 40 ms to see the heartbeat move, so a drag sends at most 20-25
values a second; the engine glides between them, but if it feels slow in step 6 the tray can remember
a positive check for a moment. **Checked:** 18 unit tests in the library and 7 against a real tray
server on a real pipe (load, push, stale push, a change by someone else, a burst of live values, no
config, a tray that starts late and comes back); 676 tests in the workspace.

## D-80 · M6 step 5: the screens, their look and how edits travel

**Decision:** the window is the signal path on the left (Input meter, the effects joined by a line, "Add
effect", Output meter) and the editor of the selected effect on the right: the EQ curve full width with
a pill per band and a row of typed values (type, frequency, gain, Q), or one big readout and a fader for
preamp and balance. Header: engine state, device and preset menus (save as preset there). Look: night
indigo (`#14131F`, `#1D1B2C`) or lavender paper (`#F1F0F7`), following Windows; one signal pink
(`#FF5C8A`, deeper on light) used only for the curve, the selected effect and the point being moved;
meters stay green, amber, red because there the colour is information. Type: Segoe UI Variable with
equal-width digits, icons from Segoe Fluent Icons, sentence case, no all-caps labels. Edits: a value of a
node with an `id` goes out as a live `set` (the link coalesces them); adding, removing, moving, bypassing
and changing a band's kind send the whole chain with `config_set`, one at a time (a second one waits for
the answer, so its revision is right). A refused `set` (no engine running) falls back to `config_set`; a
stale revision reloads and says so. The link writes live values into the file after 700 ms of stillness
(`Event::Saved`), so what you hear is what is saved (D-75). Typed values come from `gpui-component`'s text
field, parsed with `fmt` on Enter or when the field loses focus. Menus are our own (`deferred` panels over
a click-catching backdrop). The tray gets "Open interface", which starts `sfx-ui.exe` from its own folder
and does nothing while that window is open. **Rejected:** a ready-made component kit look (it reads as
every other app), a theme toggle in the window (follows Windows, D-74), a top bar of tabs per effect (the
order of effects is the sound, so it is shown as a path), undo (D-75). **Checked:** `sfx-ui` against a
stand-in tray (`examples/dev_tray.rs`: a real pipe server over a temporary folder, two fake devices, a
fake engine that moves the meters) with the real window: selecting, dragging a point, typing a frequency,
reordering, bypass, the device and preset menus, light and dark. Not done yet: tooltips on the icon
buttons, Escape to close a menu, remembering the window's size; the owner's test on the desktop is step 6.

## D-81 · The engine says which config format it understands; the window warns when it is older

**Decision:** `sfx_engine::CONFIG_FORMAT` (now 2: 1 was the first format, 2 added `bypass`) is a
level raised with every new config field. The APO writes it into the shared memory when it opens the
stream (`Status::config_format`, in four bytes that were padding, so `LAYOUT_VERSION` stays 1 and an
old DLL simply leaves 0), the tray passes it in `status` (`config_format`, default 0), and
`sfx_ui::engine::is_outdated` is true when an engine is running on the endpoint with a lower level than
the window's own build. The window then shows an amber strip under the header saying that some
changes are not heard and how to update (`sfx-install-service update`, as administrator). It was found
when `bypass` did nothing on the desktop: the installed DLL rejected the file (`unknown field`) and kept
the last graph, which is the right fallback but was invisible. **Rejected:** a new `LAYOUT_VERSION`
(the new tray would read an old DLL's file as "not running"), asking the DLL for a version through COM
(the pipe and shared memory already connect them), refusing the edit in the window (the engine may be
newer than the window, and a warning is enough). An engine that is not running says nothing, since the
value in its file may be left over. **Checked:** unit tests for the level, the old JSON without the
field, the tray's status and the APO publishing it; seen in the window against the stand-in tray.

## D-82 · The window names effects that have no `id` the first time it sends the chain

**Decision:** an effect without an `id` cannot be moved live (the path `<id>.band2.gain_db` has nothing
to name), so every edit of it sent the whole chain through the file. The owner asked for ids to be added:
the first time the window sends the chain (`config_set`: any add, remove, move, bypass, or an edit of an
effect that had no id), `Chain::assign_missing_ids` gives each such effect `<kind>-<n>` (`eq-1`,
`balance-1`), and from then on its values move live. Opening the window writes nothing; effects that
already have an `id` keep it. This refines D-79 ("nothing is rewritten behind the owner's back"): the
rewrite now happens, with the owner's agreement, at the first edit. **Rejected:** assigning on load (the
file changes just by looking at it, and a shared `config.json` would be rewritten by opening the
window), a separate "make live" button (one more thing to find for no gain). **Checked:** a unit test
(ids appear, existing ones stay, the same edit becomes `Live`, a second call changes nothing).

## D-83 · M6: the spectrum before and after the whole chain, computed in the engine

**Decision:** one spectrum for the input of the chain and one for its output (the left and right sum, so
the same two points the meters read), shown in a panel under the editor of every effect, titled as the
whole chain; on the EQ it lines up in frequency with the curve above it. It is computed **in the
engine**, not in the window: the audio thread only copies the mono sum into two lock-free rings while the
spectrum is wanted (a copy, no more); the control thread of the APO runs a 4096-point FFT every 50 ms
and writes 121 bands (1/12 octave from 20 Hz) per signal, as dB, into the reserved words of the shared
memory (a request counter, a version, a sequence number, then the bands; four bytes per band fit in
the 4 KB). The tray's new `spectrum` method bumps the request counter and reads the bands; the engine
computes only while the counter has moved in the last second, so a closed or frozen window costs
nothing. The window smooths in time (rise at once, fall about 24 dB/s), adds a tilt of 4.5 dB per octave
around 1 kHz so music reads flat, and draws on a fixed scale of about -90 to -6 dBFS. The panel can be
hidden (on by default); an engine without the spectrum (version word 0) gets a line saying to update it.
This changes D-75 and the notes that said "FFT in the interface": 4 KB hold about 512 samples per
signal, 94 Hz between bins, which blurs the bass. **Rejected:** FFT on the audio thread (breaks its
rules), raw samples to the window with a bigger shared block (a new `LAYOUT_VERSION` would make an old
DLL and a new tray unable to talk, as with the config format in D-81), a spectrum per effect (a copy
after every effect, all the time, and graph changes; later if wanted), left and right apart, an
auto-scaled axis (a louder output would not look louder), an overlay only on the EQ plot (it is not the
EQ's spectrum when the chain has other effects). **Checked:** a sine through the analyzer reads in its own band and 70 dB lower 36 bands away; through the
tap and the APO side a 996 Hz sine reads -6.02 dB before and -12.04 dB after a -6 dB chain; the tap
takes samples only while wanted, drops them when full and never allocates on the audio thread; the
tray's `spectrum` and the window's link are tested over a real pipe and a fake engine file; the panel
was looked at with screenshots (light and dark, EQ and preamp) against `examples/dev_tray.rs`, which
now moves a fake spectrum. Run on the desktop after `sfx-install-service update`: the owner reported that the spectrum works on real audio. Details settled while building: the tray's answer for
an engine without the spectrum is `version: 0` with no bands (the window says to update it), a file
that does not exist is `engine_not_running`, and the window shows "Waiting for audio" when the input is
silent or no new picture came for a second.

## D-84 · M6: A/B between two variants of the chain, kept in the window

**Decision:** an "A/B" button in the header starts a comparison: B is a copy of the chain as it is, A is
heard. A strip under the header shows an A | B switch (also Ctrl+1 and Ctrl+2, anywhere in the window),
how much louder one variant is estimated to be than the other, "Done", which keeps the variant that
is heard and drops the other, and "Cancel", which goes back to A (the chain as it was before the
comparison, plus what was edited in A) and drops B (added after the owner's first listening). The chain being edited is always the heard one, so every screen, the meters
and the spectrum work on it as before; the other variant waits in the window's memory and is swapped in
(`sfx-ui::compare`). Switching sends the whole chain with `config_set` (the engine glides or crossfades,
no click), so the config file on disk is always the heard variant and closing the window leaves that one
in place. Nothing is saved for A/B itself: it is lost when the window closes. A preset applied or saved
during A/B goes to the heard variant (preset against "my own" is the typical use); another device, a
reconnect or a change by something else (a rule per application, `sfx-ctl`) ends A/B with a message
instead of writing over it. **Level:** the strip shows the estimated difference and turns amber above
0.5 dB with a hint that louder tends to sound better; it does not correct anything. The estimate is
`Config::estimated_gain_db` in `sfx-engine`: preamps, EQ curves and the automatic headroom added up
(headroom matters: a boost makes the engine cut the whole chain), averaged with the same weight for
every octave between 50 Hz and 10 kHz, as pink noise spreads its energy. It comes from the settings, not
from the music, so it is stable and shown before you switch. **Rejected:** an "original vs processed"
switch only (that is the bypass); a preset as a fixed B; two slots that always exist (a control for
people who do not want it, and B undefined); slots saved on disk (a format, state in the tray, and the
rules per application rewriting the config under it); automatic loudness matching (needs loudness
measurement in the engine, M7 material); a difference measured from the output meters (it jumps with the
song and appears only after both were heard); a global hotkey from the tray (a new tray action and the
tray would have to know B). **Checked:** the estimate is tested (empty chain 0, a preamp is its gain,
a bypassed node does not count, a boost costs its automatic headroom, bass below 50 Hz counts less than
the middle); the slots are tested (B starts as a copy, each variant keeps its edits across switches, the
revision stays, the difference is B minus A whichever is heard); looked at with screenshots against
`examples/dev_tray.rs` (switching by click and by Ctrl+1 / Ctrl+2, the louder text). The shortcuts needed
a focus handle on the window's root: an action only reaches a view that is in the path of the focused
element. Not run on the desktop with real audio yet; no DLL update is needed, only the new tray and
window.

## D-85 · M6: what the chain costs and delays, measured only while a window looks

**Decision:** the header's status shows a small second line, `0.64 % CPU · peak 0.09 of 10 ms · delay
0 ms`, and each effect in the signal path shows its own share of one core at the right of its row
(`-` for one the engine left out: bypassed or neutral). The figures are the engine's average over about
half a second, plus the longest block and the time a block has; nothing is smoothed again in the window.
A share is amber above 2 % (the project's target for a typical chain) and red above 10 %; the peak turns
red only when one block took as long as the audio it held (that is a dropout). **How:** the `Runner` times
its blocks, and each effect inside the `Graph` (`process_timed`, two clock reads per effect), only while a
shared flag is set, and adds nanoseconds to atomic counters (`sfx-engine::cost`). The APO's control thread
(`CostSide`, like the spectrum's side in D-83) sets the flag while the tray's request counter moves, every
500 ms takes the counters and writes parts per million of a core (a finer unit than the old
`cpu_permille`, which stays unused), the longest block, the block length, the latency in frames and, for
each effect, the config node it comes from, its share and its latency, into reserved words of the shared
memory (a second block after the spectrum's; `LAYOUT_VERSION` unchanged). The tray's new `cost` method
bumps the counter and reads them; the window asks twice a second. The compiler now records which config
node each stage comes from (`Graph::node_of`): nodes it drops (neutral, bypassed) have no stage, merged
preamps count for the first, and the automatic headroom belongs to no node, so it is in the total only.
**Latency** is the sum of the effects' `latency_samples()`; all of today's effects have none, so it reads
0 ms until M7. **`MODE_FAULTED`:** `Effect::on_fault()` (new, does nothing by default) is called once after
a caught panic; the engine uses it to write `MODE_FAULTED`, and the window's existing red "Passing audio
through" shows. An engine without this (version word 0) shows no figures. **Rejected:** timing all the time
(two clock reads per effect on every block even with the window closed); the APO's old whole-block
`Timing` for the total (it lives in the COM layer, out of the runner's reach, and is read only at
unlock), so the total is timed by the runner too and covers its own work (meters, fades); only a total in
the header (does not say which effect is dear, useless once M7 brings heavy ones); only the average (hides
the one long block that makes a click); a latency figure left out until an effect has one (the wiring
would be untested when M7 needs it). **Checked:** the timing tap is tested (nothing counted until
asked, a stage past the limit is ignored, describing a new graph drops the old counts, the share of a core
is work over audio time); the runner times blocks and the one stage only while wanted; the compiler's
node for each stage is tested (headroom joins the next preamp, dropped and merged nodes); the APO side
turns 6 ms of work in one second of audio into 6000 ppm and the stage's 4000, at most every 500 ms, and
lets the request expire; the tray's `cost` and the window's link are tested over a fake engine file and a
real pipe; a panic reaches `on_fault` once and `MODE_FAULTED` is written. The header and the rows were
looked at with screenshots against `examples/dev_tray.rs`, which now writes fake figures. Run on the
desktop after `sfx-install-service update`: the owner reported that the figures work.

## D-86 · M6: undo and redo of the chain, a step per gesture, kept in the window

**Decision:** Ctrl+Z undoes and Ctrl+Y (or Ctrl+Shift+Z) redoes the last change to the chain; two
buttons in the header do the same, grey when there is nothing to go to, with a tooltip naming the step
("Undo: moved a band (Ctrl+Z)"), and a notice after each ("Undid: moved a band"). **A step is a gesture:**
a whole drag (from press to release), a typed value, a reset, an add / remove / move / bypass, a changed
band type; quick turns of the wheel on a Q (less than 0.5 s apart) are one step. A preset applied from the
menu is one step too (the chain comes back whole from the tray, so the step is closed when it arrives).
Undoing selects the effect and band the step touched. **How:** `sfx-ui::history` keeps whole copies of
the `Config` (a few KB each, 100 steps at most): a step holds the chain as it was before the gesture and
the selection then; going back swaps it with the chain being edited and sends the whole chain to the tray
like any structural change (`switched`). A gesture that changed nothing is not a step; a new step empties
redo. **A/B (D-84):** each variant has its own history, swapped together with the chain; switching is not a
step; Done keeps the history of the variant kept, Cancel that of A. **Cleared** on another device, a new
read of the settings, a change from outside, and when the window closes (not saved to disk). The keys are
bound in a context `SfxWindow && !Input`, so in a text field Ctrl+Z still undoes the text.
**Rejected:** one step per value sent to the engine (a drag would be dozens of steps); undo only for
structure changes (typed values and drags are most of the edits); inverse commands instead of copies (one
inverse per kind of edit to write and keep right, for a saving of a few KB); one history across A and B
(undoing in A would change B's chain, or the other way round); a history saved on disk (a file and
rules for when it no longer fits the chain); keys that also work inside a text field (the field's own
undo would never be reachable). **Checked:** the history is tested (undo and redo give back the right
chain, a gesture without change is not a step, a new step empties redo, merging of quick steps and the
pause that ends it, the 100-step limit, clearing); on `examples/dev_tray.rs` with screenshots: a drag is
one step and Ctrl+Z / Ctrl+Y move the fader and the figure back and forth, Ctrl+Z inside the gain field
undoes the text and leaves the chain, A and B show separate histories. Run on the desktop with the
release build of `sfx-ui`: the owner tried it and it all works.

## Open

Decided when the roadmap reaches them; ask the owner first.

- **Licence:** GPL-3.0, MIT or other. Before the first public release; until then GPL code
  is read-only reference.
- **External plugins:** in the engine with a watchdog, or in a separate process (M8).
- **Noise suppression:** RNNoise vs DeepFilterNet (M9).
- **Own WASM plugin SDK, ARM64, Windows 10:** later, no date.
