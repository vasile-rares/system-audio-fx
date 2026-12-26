# Decisions

Why X was chosen over Y, in a few lines per decision. Newest decisions go at the end of their
section. When a decision changes, don't delete it: mark it **Superseded by D-nn** and add the
new one, so the reasoning stays traceable. Context: [ARCHITECTURE.md](ARCHITECTURE.md),
[ROADMAP.md](ROADMAP.md).

Format: **Decision** - *chosen* over *alternative*. Why. Cost / when to revisit.

Keep it short: test counts, timings, pids and logs of a manual run do not belong here (git history
and [ROADMAP.md](ROADMAP.md) keep them). Keep what a later reader needs: the choice, the reason, what was
rejected, the limits, and any fact about Windows that was found and cannot be guessed. The `D-nn`
numbers are cited from the code, so never renumber.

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
stable filters is stable. Cost: the filter in between is not exactly "peaking at an in-between
gain", which is inaudible in 10 ms. `set_param` still does the trigonometry, so it must not
be called from the audio thread. `ParametricEq` bands have a fixed type (peaking, shelf, pass)
and live frequency, gain and Q; gain is ignored on low/high-pass bands.

### D-14 · `sfx-wav-cli`: a library plus a thin binary, temporary JSON preset
The tool's logic lives in `lib.rs` and `main.rs` only parses arguments and prints, so everything
is unit-testable. It streams the file in 512-frame blocks and writes the same sample format as it
read. Libraries: `hound` (WAV), `serde` + `serde_json`, `clap`, `anyhow`. The JSON preset format
was **provisional** (**superseded by D-35 and D-36**: the tool now reads the engine's config).
Unknown fields and band types are errors, values outside the EQ's ranges are limited with a
warning. Rejected: reading the whole file into memory (long files would not fit).

### D-15 · Automatic headroom: a separate preamp, sized from the EQ's combined peak
`Preamp` is its own effect (a smoothed gain in dB). `ParametricEq::headroom_db` finds the
highest point of the bands' **combined** response curve (DC, Nyquist, each band centre and a
2048-point log grid) and the preamp is set to minus that. Chose this over "minus the largest
single band gain": bands in series add up (two +6 dB bands at one frequency give +12), and a
high-pass with Q = 5 rings by about +14 dB with no gain setting at all. Over a limiter: it
changes the sound and is a separate, later feature (the "protection limiter"). Cost: it is the
worst case for a full-scale sine at the peak frequency, so music is often a few dB quieter than
needed. The preamp range is -60 to +24 dB, so an EQ boosting more than 60 dB in total is not
fully covered.

### D-16 · Gain is the preamp; `Balance` only turns the opposite side down
The roadmap's "gain/balance" became one new effect, `Balance` (-1 left to +1 right); gain is
`Preamp`, which also lets the user win back the volume that headroom took. Balance attenuates
the opposite channel linearly in amplitude and never boosts (+0.5 gives -6 dB on the left, +1
silences it). Rejected: an equal-power pan law (made for panning a mono source, it would lower
the centre by 3 dB) and a dB-law fader. Only channels 0 and 1 are affected. Revisit if surround
balance (front/back) is wanted.

### D-17 · Benchmarks: criterion, one 10 ms block, setup not timed
`crates/sfx-engine/benches/effects.rs` times one block of 480 stereo frames (the usual APO
period) on reproducible noise, with a fresh copy of the input per run (outside the timing).
Criterion without default features (text output only, faster to build). Rejected: timing a
loop by hand (no statistics). Measured costs are in [ARCHITECTURE.md](ARCHITECTURE.md). One
result changes how D-13 reads: `set_param` costs 47 ns, so recomputing coefficients on the
audio thread would have been affordable; D-13 stands because it keeps the audio thread's work
predictable, not because it saves CPU.

### D-18 · APO written directly with the `windows` crate, not `tympan-apo`
The APO's COM interfaces are implemented by hand with `windows` + `#[implement]`. Rejected
`tympan-apo`: one release (0.1.0, May 2026), 72 downloads, one author, and it would sit inside
`audiodg.exe` where a bug stops all audio (D-03). Writing it directly also teaches what each
method does. Cost: about 300-400 lines of `unsafe` glue. Revisit only if the direct approach
blocks M2; `tympan-apo` stays as reading material.

### D-19 · M2 test setup: EFX slot, "Headphones" endpoint, script registration
The spike registers as the **EFX** (post-mix) APO, one instance per device; SFX is the fallback.
Test device: the "Headphones" endpoint (only Microsoft's own effect); Equalizer APO stays
installed. Registration is a PowerShell script in `scripts/` that backs up every value it changes
first, plus an undo script; rewritten in Rust in M5 (D-63). The DLL goes to `C:\Program Files\
system-audio-fx\` (LocalService must read it; `audiodg` locks it while loaded, so the script stops
`audiosrv` first). Signing: try the unsigned DLL first (HVCI and Secure Boot are off on the dev
machine). Rejected: a Rust registration tool now (more than a go/no-go spike needs).

### D-20 · M2 "go / no-go": the bar and the fallback
Go: a gain set in code is audible on the test device, a deliberate panic never takes the audio
engine down, and the APO survives a restart of `audiosrv` - on the dev machine, test-signing
allowed. A real code-signing certificate is a risk for the release milestone, not a reason for
no-go. On no-go we stop and run `/grilling` again; no plan B is chosen in advance. Rejected:
"go only without test-signing" (would block the project on something a certificate solves).

### D-21 · `sfx-apo`: safe `processor`, thin unsafe `com`, `dll` exports; panics stop at the boundary
Three modules: `processor` (safe: the effect, the format check and the panic-to-bypass state,
tested without Windows), `com` (the unsafe interface glue) and `dll` (`DllGetClassObject` and
friends). `Processor` wraps `process` and `prepare` in `catch_unwind`; the first panic sets a
sticky atomic flag and every later block passes through unchanged until the APO instance is
recreated. Accepted formats: float32 interleaved, any sample rate, 1-8 channels; anything else
means bypass. The spike's effect is `Preamp` at -12 dB (clearly audible, cannot clip). A
deliberate panic exists only behind the Cargo feature `fault-injection`, off by default.
Logging never happens from `APOProcess`. Known gap: the block in which a panic happens is left
half processed.

### D-22 · APO COM details found while building M2 step 2
(1) A format we cannot process is refused in `IsInputFormatSupported` / `IsOutputFormatSupported`
(`APOERR_FORMAT_NOT_SUPPORTED`), so Windows itself leaves our APO out of the chain; the
pass-through in `Processor` is the second line of defence. (2) The APO's mutable state sits in an
`UnsafeCell` inside a `SharedCell` that is `unsafe impl Sync`: COM objects must be `Send + Sync`
and a `Mutex` is forbidden on the audio thread; the argument is that Windows never runs
`APOProcess` together with `LockForProcess`. Rejected: `Mutex`, an atomic swap of the whole state.
(3) Silent blocks (`BUFFER_SILENT`) are passed on flagged silent without touching the buffer; the
block is clamped to the `u32MaxFrameCount` promised at lock time, so a lying host cannot make us
write out of bounds.

### D-23 · Registration scripts: what the registry needs, and how they stay safe
Facts (read from this machine and from Equalizer APO's registration; no code copied). An effect
APO needs: the COM class (`HKLM\SOFTWARE\Classes\CLSID\{clsid}\InprocServer32`,
`ThreadingModel=Both`), its description (`...\AudioEngine\AudioProcessingObjects\{clsid}`,
`Flags=13` = in place + same sample rate + same sample size, one interface
`IAudioProcessingObject`), and on the endpoint's `FxProperties` two values: `{d04e05a6-...},7` =
the CLSID (`PKEY_FX_EndpointEffectClsid`) and `{d3993a3f-...},7` = the processing mode
(`REG_MULTI_SZ`). `Administrators` already have `SetValue` on `FxProperties`, so no ownership or
ACL change is needed (rejected: taking ownership, riskier). Safety: the script refuses an
endpoint that already has another EFX, writes a backup (`reg export` plus a JSON of the original
values) to `%ProgramData%\system-audio-fx\backup` first, rolls back on any error, always starts
the audio service again, and has `-DryRun`; `unregister-apo.ps1` restores from the newest backup.

### D-24 · The APO also logs to a file in the spike (extends D-21)
The first run registered fine but the sound did not change and nothing told us whether Windows
had loaded the DLL. D-21 had chosen `OutputDebugStringW` only. Now every lifecycle step
(`DllGetClassObject`, `CreateInstance`, `Initialize`, each format check, `LockForProcess`,
`UnlockForProcess`, `Drop`, a block counter) goes to the debugger **and** to
`%ProgramData%\system-audio-fx\logs\apo.log` (cut at 512 KB). The script creates that folder and
grants LOCAL SERVICE Modify on it; the APO never creates folders and ignores write errors. Still
no logging in `APOProcess`. Rejected: a DebugView-only workflow (a download, runs elevated), a
log under the user profile (LocalService cannot see it).

### D-25 · First finding of M2: `audiodg` finds our APO but looks for the DLL by bare name
A Process Monitor capture (`scripts/trace-apo.ps1`) around an `audiosrv` restart showed
`AUDIODG.EXE` (build 26300) reading our EFX value, opening our CLSID and `InprocServer32`, reading
the full DLL path - and never opening it; it only probed the bare name `sfx_apo.dll` in
`System32`, `System`, `Windows` and `PATH`, found nothing and gave up. Registration was right;
the load step differed from what we assumed. Next experiment: `-InstallInSystem32` puts the DLL
where a by-name search finds it. (Resolved by D-27 and D-66: the cause was the missing
VERSIONINFO, not the path.)

### D-26 · Second finding: unsigned APOs do load; ours is mapped read-only and dropped
With the DLL in `System32`, `audiodg` opened it, created a `PAGE_READONLY` section, read the
headers and closed it without a `Load Image`. A differential trace with Equalizer APO (also
unsigned) showed it mapped `PAGE_EXECUTE` and loaded. So Windows does not refuse unsigned
third-party APOs on this build (no signing experiment needed); the problem was specific to our
DLL. The only structural difference in the PE headers: ours had no `.rsrc`/VERSIONINFO. Rejected
for now: a self-signed certificate (adds machine trust, no evidence it is needed).

### D-27 · The VERSIONINFO fixed the load; EFX is not used on this PC, so we try MFX
With a version resource (`build.rs` + `sfx_apo.rc`, `embed-resource`, only into the cdylib)
`audiodg` loads the DLL but only creates one probe instance and calls nothing. On the laptop
Equalizer APO sits in the SFX (`,5`) and MFX (`,6`) slots, not EFX (`,7`); Microsoft's APOs are
also SFX/MFX. So the slot became a choice per run (`-Slot Efx|Sfx|Mfx`, plus `-ReplaceExisting`
when the slot holds another APO; the original goes into the backup). First try: **MFX**, the
post-mix slot of the DEFAULT mode. Rejected: SFX first (processes each stream before the mix,
not the final sound). D-34 shows the "EFX is not used" part held for the laptop only.

### D-28 · The engine creates effect APOs with COM aggregation; refusing it kills the endpoint
First MFX test: no audio at all (0x80040110 = `CLASS_E_NOAGGREGATION`). `audiodg` called
`CreateInstance(outer, IID_IUnknown)` about 80 times a second; our factory refused any
`pUnkOuter` and the engine treats a failed effect as fatal and retries. Our own test had
codified the wrong assumption. Fix: `aggregate.rs`, a hand-written COM object that is the
"inner" non-delegating `IUnknown` (aggregation with another IID is still refused, as COM
requires). Lesson: a creation failure takes the whole endpoint down, so every real test keeps
the unregister script at hand.

### D-29 · The engine also requires `IAudioSystemEffects3` on an effect APO
Second MFX test failed again: the log showed `QueryInterface` for `IAudioSystemEffects3`
(`C58B31CD-...`) answered `E_NOINTERFACE`, then the object released and the stream failing. The
APO now implements `IAudioSystemEffects2` and `3`; both effect lists are empty (we expose
nothing the user can switch), `SetAudioSystemEffectState` returns `E_NOTIMPL`. Rejected: guessing
further interfaces up front; the log prints every `QueryInterface`, so the next missing one is
visible in one test.

### D-30 · `audiodg.exe` crashes after the notifications interface is refused
Third MFX test: `audiodg.exe` crashed (access violation, fault offset `0x2bf80`) about once per
second, right after `IAudioProcessingObjectNotifications` was refused. Resolving the offset with
the public `AudioDG.pdb` gave `CSystemEffectWrapper::QIInternal`, reading `m_pUnkInner->
QueryInterface` from a null `m_pUnkInner`. The APO now implements the interface with an empty
registration list (needs the `windows` feature `Win32_UI_Shell_PropertiesSystem`). This was a
symptom, not the cause (D-31).

### D-31 · Aggregation must be complete: interface pointers delegate to the outer object
The crash remained after D-30. Disassembling `Init`, `NDRelease` and the destructor showed the
real cause: the engine's wrapper creates us with itself as outer, stores interface pointers it
gets from our inner `IUnknown`, and releases its own reference after each QI, relying on those
pointers' `AddRef` to count on the **outer** object, as COM aggregation requires. Ours counted on
the `Apo`, so the wrapper's count hit zero early, it destroyed itself and the engine kept using
it. Fix: `aggregate.rs` is a full aggregable object: one slot (static vtable + back pointer) per
interface; `QueryInterface`/`AddRef`/`Release` of every slot call the outer object, the inner
`IUnknown` is the only non-delegating one and owns the object; other methods forward to the
`Apo`. Outer null = not aggregated. Rejected: `#[implement]` (no aggregation hook in `windows`
0.101) and the shortcut (proven to crash). The real proof is `audiodg`, not unit tests.

### D-32 · The spike works in the MFX slot: go for loading and processing
After D-31: no crash, `LockForProcess` at 48 kHz / 2 ch / float32, blocks processed, the owner
heard the -12 dB, and unregistering released the APO cleanly. What it took: DLL with a VERSIONINFO
resource (D-25..D-27), the MFX slot, full COM aggregation (D-28, D-31), `IAudioSystemEffects3`
and `IAudioProcessingObjectNotifications` (D-29, D-30). Rejected: continuing in the EFX slot.

### D-33 · Panic test: one injected panic about 10 s after the lock
`fault-injection` (off by default) makes `Processor::process` panic once, on block 1000 (about
10 s), inside the same `catch_unwind` as the real effect; the processor then stays in `Faulted`
(bypass) until the instance is recreated, and `UnlockForProcess` logs the mode so the log proves
it. Rejected: a trigger file or registry flag (more code in the APO for a one-off test) and a
panic on the first block (hides whether the sound was running before). Result: the volume rose to
the unprocessed level after 10 s, mode `Faulted` in the log, no `audiodg` crash. The DLL for the
test (`cargo build -p sfx-apo --features fault-injection`) must never stay installed.

### D-34 · EFX works on the desktop PC: the slot depends on the device, not on our APO
On the desktop ("HyperX Cloud 2") Equalizer APO is installed in **SFX + EFX** (its option
"Install as SFX/EFX"; MFX holds Microsoft's `WM audio GFX APO`), on the laptop in SFX + MFX. Our
APO in the **EFX** slot worked there with no problem, so D-27's "EFX is never run" held for the
laptop endpoint only: Windows runs an effect in a slot when something sensible sits there on that
device. Consequence: the installer cannot assume one slot; it must read the endpoint's
`FxProperties`, see what is where, and pick per device (D-63). Also found: our APO and Equalizer
APO coexist (theirs in SFX, ours in EFX), and **each of Equalizer APO's two instances applies its
config on its own** (a `Copy: L=R R=L` swap was heard with our APO in EFX and with theirs alone);
how they behave when both are in place is not known. Test note: the log prints the block count
only at `UnlockForProcess`. Rejected: fixing MFX as the only slot (fails where Windows leaves MFX
unused).

### D-35 · M3 config: JSON `version` 1, one `chain`, one file for every endpoint
Decided with `/grilling` for M3. JSON (`serde_json`): `{ "version": 1, "headroom": "auto" | "off",
"chain": [ {"type": "preamp", "gain_db": 0}, {"type": "eq", "bands": [...]}, {"type": "balance",
"balance": 0.2} ] }`. List order is processing order; new effects (M7) are new `type`s. The chain
is serial only (nothing in M3 or M7 needs branches). One file serves every APO instance (D-49:
a file per endpoint overrides it). Location: `%ProgramData%\system-audio-fx\config\config.json`;
LOCAL SERVICE gets Read and Users Modify on the folder, so the tray can write it as a normal user.
An invalid file (syntax, unknown field or `type`, newer `version`) is rejected whole: the last good
graph keeps running, the error goes to `apo.log`, and with no good graph yet the APO stays in
bypass (D-03). Values outside the ranges are limited with a warning. Rejected: TOML, Equalizer APO
`config.txt` import (out of v1), fixed `preamp`/`eq`/`balance` sections (does not grow to M7),
ignoring unknown fields (a typo would silently change the sound), a default chain when the file is
missing. Replaces the provisional preset of D-14.

### D-36 · Config parsing and the graph compiler live in `sfx-engine`; I/O stays in `sfx-apo`
`sfx-engine` gets the `serde` structs, validation and the compiler (`&str` + `StreamConfig` ->
prepared `Graph` plus warnings), so it touches no file and no Windows code and the same code runs
in the APO and in `sfx-wav-cli`. Reading and watching the file and everything platform-specific
stay in `sfx-apo`. `sfx-wav-cli` moves to the same format: `--config` replaces `--preset`, and
`--gain`, `--balance`, `--no-headroom` are removed (one code path). Rejected: everything in
`sfx-apo` (untestable without COM), a new `sfx-config` crate, keeping `--preset` (two formats).

### D-37 · Graph compiler: drop neutral nodes, merge preamps, automatic headroom up front
The compiler runs off the audio thread. Neutral nodes are dropped: preamp at 0 dB, balance at 0, an
EQ with no bands or only peaking/shelf bands at 0 dB (low/high-pass are never neutral; an EQ is
dropped whole, so band indexes stay stable for live parameters). `headroom: auto` measures the
combined peak of all EQ bands (D-15), puts a negative preamp at the front, and adjacent preamps
are merged by adding their dB (the user's first preamp absorbs it); 0 dB is dropped. The user's
gain is not compensated. Rejected: an `auto_headroom` flag on the preamp node, manual headroom
only, no optimisation.

### D-38 · Reload without clicks: polling thread, two `rtrb` queues, 20 ms crossfade
A background thread (started in `LockForProcess`, joined in `UnlockForProcess`) checks the config
file's modified time and size every 500 ms, reads, compiles and prepares the new graph. The audio
thread receives it through a lock-free `rtrb` queue and sends the old graph back through a second
one, so graphs are freed on the background thread. The `Runner` (in `sfx-engine`) crossfades
linearly over about 20 ms, running both graphs on a scratch buffer allocated at lock. A reload
that changes latency is applied, logs a warning, and is reported at the next lock. Rejected:
`ReadDirectoryChangesW` (more `unsafe` for 0.5 s gained), an event from the service (not there
before M4), `arc-swap` (the last `Arc` could drop on the audio thread), `std::sync::mpsc` (its
receiver can free memory), a direct swap (new filters start at zero state: a click), copying
filter state (breaks when the structure changes).

### D-39 · Audio-thread safety nets: input copy, `MXCSR`, silence rule
(1) The runner keeps a copy of the input block. If the output holds NaN, infinity or a sample
above 4.0 (+12 dBFS), the block is replaced by the copy, the effects are reset, and the chain
stays in bypass until the next successful reload; a panic stays sticky until the instance is
recreated (D-21). (2) Denormals: `MXCSR` flush-to-zero and denormals-are-zero are set at the start
of every `APOProcess` and restored at the end, in one small `unsafe` function (x64 only; the
thread belongs to `audiodg`, so it must not stay changed). (3) Silence: when the input is exact
zeros and the output peak is below 1e-6 (-120 dB) for two blocks in a row, `process` is skipped
and the effects are reset; the first non-zero block resumes. A rule on measured level, not on a
fixed time, so a long tail is never cut. Rejected: no clipping threshold, a threshold of 2.0
(loud mastered music plus a boost would trip it), an anti-denormal offset in each filter, a fixed
one second of zeros.

### D-40 · M3 measuring, logging, slot and order of work
`APOProcess` is timed with `QueryPerformanceCounter` into atomics; average, maximum and the
percentage of one core go to `apo.log` at `UnlockForProcess`, never from `APOProcess`. Log lines
get a level, config reloads and errors are logged, the file rotates to `apo.log.1` at 512 KB. The
slot stays chosen per endpoint (D-34); automatic choice is M5. "Done" for M3 needed: no sample
jump at a reload, NaN to bypass, silence skipping, live editing while music plays, and a typical
chain within 1-2 % of one core. Rejected: a logging crate (a large dependency in a DLL inside
`audiodg`), fixing one slot, measuring only with `criterion`.

### D-41 · `Runner` details that D-38 and D-39 left open
(1) A swap only starts when the queue back to the control thread has two free slots, so a graph is
never freed on the audio thread; if a push still failed, the graph is leaked and counted
(`RunnerStats::leaked`, should stay 0). (2) A block whose input is NaN, infinite or beyond +12 dBFS
is passed through untouched and does not trip the bypass (NaN would poison an IIR filter's state for
good, and the input is not our fault). (3) After a trip the old graph is stale: the next graph
fades in from the unprocessed input; a graph passed to `Runner::new` starts at once. (4) Skipped
silence ends at the first non-zero sample; a new graph or a trip clears it. (5) A host block
longer than the promised `max_frames` is processed in pieces; a buffer with another channel count
passes through. (6) New graphs are taken one at a time and only when no fade runs, so a burst of
reloads becomes a row of 20 ms fades. Rejected: skipping to the newest graph, a spare slot for
stuck graphs.

### D-42 · M3 step 3: how the APO runs the engine
(1) `EngineEffect` is an `Effect` that owns the `Runner` and the watcher, so `Processor` is
unchanged; the `Effect` trait got a default `release()` (called inside `catch_unwind`) to stop the
watcher at unlock. Rejected: a `Processor` that knows about `Runner`, a thread stopped only when the
APO is destroyed. (2) The runner uses pieces of at most 4096 frames, not the lock's
`u32MaxFrameCount`. (3) The watcher sleeps with `mpsc::recv_timeout`, so dropping the sender stops
it at once; the file is compared by modified time and size and read once per change, a removed
file keeps the last graph. (4) Tests set the config path with `paths::use_config_file` (a
`OnceLock`), not an environment variable that production could be fooled by. (5) Four log levels
(`ERROR`, `WARN`, `INFO`, `DEBUG`). (6) Timing excludes `BUFFER_SILENT` blocks. (7) `MXCSR` is
read and written with inline `asm!` because the `std::arch` intrinsics are deprecated. (8) The
registration script creates `config` with LOCAL SERVICE read and Users modify (rejected:
Administrators only, the tray must write as a normal user).

### D-43 · M3 step 4 on the desktop: the engine works inside `audiodg.exe`
Desktop, HyperX Cloud 2, EFX: the owner edited the config while music played; changes were heard
almost at once with no break or click, 0 trips, 0 leaked, bad files kept the last graph, and the
ACL worked (a normal user wrote `config.json`, LOCAL SERVICE read it). Cost for a preamp and two
bands: 0.25 % of one core, above the benchmark's per-band cost because it includes the input
copy, scans, `MXCSR` guard and a cold cache inside `audiodg`. Fix found on the way: the
unregister script picked the newest backup folder by name and hit a one-off folder without
`backup.json`; both scripts now only look at folders that have one. Not yet seen: the silence
skip in the real engine, the NaN bypass, the laptop (MFX).

### D-44 · M3 closed on the desktop: 10 bands cost 0.65 % of a core, the laptop is skipped
With a 10-band chain edited live (a value of 30 dB limited to 24 with a warning): 0.65 % of one
core, the longest block 6 % of the 10 ms period. That meets M3's "1-2 % of one core" target with a
factor of 1.5-3 to spare; the cost is about 2.3 times the benchmark, which is the APO's fixed work
and a cold cache. The owner closed M3 without a laptop (MFX) run: the same engine ran in MFX in M2
and nothing in M3 depends on the slot, but it is unverified with the new engine. Rejected: keeping
M3 open for it (M5 chooses a slot per endpoint and tests it again).

### D-45 · M4 scope, order of work and test client
Decided with `/grilling` (22 questions). Steps: (1) `sfx-ipc` and the shared memory, read by the
APO; (2) pipe protocol and a minimal tray without icon; (3) presets, writing the config, the icon;
(4) rules per device; (5) rules per application; (6) hotkeys and notifications; (7) real test on
the desktop with two registered endpoints, a real game or player, laptop skipped as in D-44. The
test client is a permanent crate `sfx-ctl` (`set`, `preset apply`, `status` with meters); the
tray's integration tests use it too. Rejected: moving hotkeys and notifications to M6, a throwaway
PowerShell client (does not test the real protocol).

### D-46 · Shared memory: one memory-mapped file per endpoint, in `ProgramData`
`%ProgramData%\system-audio-fx\run\<endpoint-id>.bin`, a fixed `#[repr(C)]` layout with a `version`
and reserved space, created by the APO at lock when missing and opened by the tray. It carries
live parameters (tray to engine), meters (peak/RMS per channel, in and out, atomics written by the
audio thread) and a status block (mode, swaps, measured CPU). The folder has the same ACL as
`config`. Rejected: a `Global\` object (a normal user cannot create one without
`SeCreateGlobalPrivilege`, and the tray would have nothing to open until audio plays), one file
with a slot table (needs allocation between APO instances). Verified (D-53): LOCAL SERVICE inside
`audiodg` creates and writes the file and a normal user reads and writes it.

### D-47 · Live parameters: overlay, polled table, fast path, stable node ids
(Refined by D-54.) A live value is an **overlay** on the config, never the source of truth (D-05).
The tray writes entries {key, value, seq} into the table; a control thread in the APO reads it
every 10 ms (atomics, no lock) and sends only what changed (named events need `Global\` too, hence
polling). Fast path: the control thread computes coefficients and the audio thread only applies
them with the 10 ms glide of D-13. When a change alters the graph's structure (D-37) the whole
graph is compiled and swapped (D-38). Persistence: the tray writes the file about 1 s after the
last change and raises a `generation` in the memory; the APO drops the overlay on a new generation.
Addressing: every chain node gets an optional `id` (additive, the format stays `version` 1; a
parameter is `eq-main.band3.gain_db`), so it survives reordering and the compiler's dropping and
merging. Rejected: swap only (a dragged slider gives a row of 20 ms fades), an event ring (the live
state is lost when the APO restarts), an unsaved overlay, writing the file on every tick,
addressing by chain index.

### D-48 · The pipe: JSON lines, `tokio`, current user only
`\\.\pipe\system-audio-fx`: one JSON message per line; a request has an `id`, the answer repeats
it, the server also sends events, and a `protocol_version` is exchanged at connect. The server is
`tokio` with minimal features, one task per connection, on a thread of its own; the Win32 message
loop (icon, hotkeys) stays on the main thread. The DACL allows only the SID of the user running
the tray; remote clients are rejected. Rejected: a binary format (message volume is small),
`std` threads (the roadmap asks to learn async), a pipe open to every local user.

### D-49 · Rules per device: one config file per endpoint (extends D-35)
The APO learns its endpoint at `Initialize` and reads `config\<endpoint-id>.json`, else
`config.json` as the default. The tray writes each endpoint's file from the rules, so two devices
playing at once get their own chain. The tray only manages endpoints that have our CLSID in
`FxProperties`. With no live APO the tray still works: it writes files and presets, live commands
answer `engine_not_running` (D-03: audio never depends on the tray). **Fact found by the step 4
spike (desktop, HyperX, EFX):** Windows passes `APOInitSystemEffects3` and its
`pAPOEndpointProperties` holds `{1DA5D803-D492-4EDD-8C23-E0C0FFEE7F0E},4`
(`PKEY_AudioEndpoint_GUID`) = `{C9E83F64-...}`, exactly the key under `MMDevices\...\Render`. Not
`{24DBB0FC-...},0`, which looks like `{0.0.0.00000000}.{guid}` but is another GUID. Collection item
1 has the right ID too but `nSoftwareIoDeviceInCollection` is 0 there, so the property is the
source. Rejected: a fallback to one shared chain (all devices would share it), managing every
active render endpoint (a rule would seem to work where the APO is not installed), queuing live
commands for later.

### D-50 · Presets: the engine's own format, in `ProgramData`
A preset is a JSON `version` 1 file in `%ProgramData%\system-audio-fx\presets\<name>.json`, the
same format as `config.json`, so one parser checks both and `sfx-wav-cli --config` can try any
preset. Applying one writes its content atomically (temp file plus rename, so the watcher never
sees half a file) into the endpoint's config. Rules and tray settings go into `tray.json`.
Machine-wide like `config.json`; revisit at the installer (R). Rejected: `%APPDATA%` per user.

### D-51 · Rules per application: exe name, list order, while the session exists
Rules live in `tray.json` as `{device?, app?, preset}`. An application rule matches on the exe
file name, case-insensitive. When several matching applications have a session on the same
endpoint, the **first rule in the list** wins; the order of kinds is application rule, device
rule, default. A rule applies while the process has a WASAPI session on the endpoint (only
Active since D-61), and the previous preset returns about 3 s after it ends, so pauses in a game's
sound do not flip the preset. Effects still apply to all audio, the rule only chooses the preset
(per-application effects are out of scope in `project.md`). Rejected: matching on the full path
(breaks when a game updates into a versioned folder), "most recently started wins" (a browser's
notification mid-game would change the preset), numeric priorities, Active-only with a grace
period.

### D-52 · Tray shell: `tray-icon`, `global-hotkey`, `windows`; single instance
The icon and menu come from `tray-icon`, the hotkeys from `global-hotkey` (both from the Tauri
team, MIT), the WASAPI sessions from the `windows` crate. The tray is not inside `audiodg`, so a
crate with a problem is far cheaper than in the APO (D-18). One instance through a named mutex;
"Start with Windows" writes `HKCU\...\Run`, off by default until the installer. Rejected:
everything by hand with `Shell_NotifyIconW` and `RegisterHotKey` (about 300 lines more, no gain),
a mutex without autostart.

### D-53 · M4 step 1a: an all-atomic block, `memmap2`, 10 ms look in the watcher
The block in `sfx-ipc` holds only atomics, so both sides use it through `&`; all-zero bytes are a
valid empty block, and opening prepares it by writing the version and then the magic. A live entry
packs a 32-bit FNV-1a key and the `f32` into one `u64` (no torn reads, no seqlock; the writer must
check that its names do not collide, 64 entries). The file is mapped with `memmap2` (`MmapRaw`),
one small `unsafe` cast in our code. The watcher wakes every 10 ms and raises a heartbeat; the
config is still read every 500 ms. The file is `run\default.bin` until the APO knows its endpoint
(D-60); the registration script creates `run` with LOCAL SERVICE and Users modify, the APO never
creates the folder, and without it the engine runs as before (D-03). Rejected: `CreateFileMapping`
by hand, a seqlock per entry, logging each live value above `DEBUG`. **Finding (desktop):**
the heartbeat ran at about 64 per second, not 100, because `recv_timeout(10 ms)` rounds up to the
15.6 ms Windows timer tick. A live value is picked up within about 16 ms, which suits the 10 ms
glide; do not count on 10 ms, and do not raise the timer resolution inside `audiodg` without a
reason.

### D-54 · M4 step 1b: live values reach the audio thread (refines D-47)
(1) **One queue, not a third:** graphs and prepared changes travel in one `rtrb` queue
(`Message::Graph` / `Message::Change`), so a change always lands on the graph it was prepared for;
the runner applies a change to the newest graph at once and leaves a graph queued while a fade
runs. (2) **The control side** is `Controller` in `sfx-engine`: the file's config, the live values
on top (the overlay) and a `Plan`. A live value gives a new plan; `Plan::diff` returns prepared
`Change`s when only values moved (the headroom preamp follows a band's gain by itself), or `None`
when nodes appear, disappear or change type: then a whole graph is swapped with the 20 ms fade.
Rejected: a shadow copy of the effects. (3) **Names:** a node may have an `id` (letters, digits,
`-`, `_`, unique); its parameters are `<id>.gain_db`, `<id>.balance`, `<id>.band<N>.freq|gain_db|q`.
The 32-bit key (`key_hash` in `sfx-ipc`) is made in the APO; two paths with one key are logged and
the second is not live. (4) **The overlay survives a new file and ends on a new `generation`:** the
tray writes the file, empties the table, then raises the number; a hand edit of `config.json`
therefore does not move a parameter that has a live value until the generation rises. (5)
**Meters:** the `Runner` measures peak and rms per channel (8 at most) before and after the graph
(skipped silence is not measured); `Publisher` stores them with relaxed atomics. Gaps then:
`MODE_FAULTED` never written (fixed by D-85) and `cpu_permille` unused. Rejected: a `Mutex` around
the config, applying a change with `set_param` on the audio thread (D-13). Limit: a value for a
node that is not in the config yet is refused and not kept, so the tray must write only what the
config has. Fixed after the desktop run: the counters start from zero at each lock.

### D-55 · M4 step 2: the pipe protocol and a blocking client
After connecting the tray sends `{"event":"hello","app":"sfx-tray","protocol_version":1}`; then
each request `{"id","method","params"}` gets one `{"id","ok","result"|"error":{"code","message"}}`
with the same `id`. Methods: `status`, `params` (paths `set` accepts), `set {path,value}`,
`clear`. Error codes are strings (`bad_request`, `unknown_method`, `bad_params`,
`engine_not_running`, `no_config`, `unknown_parameter`, `key_collision`, `table_full`,
`internal`). A line over 64 KB gets `bad_request` and the connection is closed. The client
(`sfx-ipc::client`) is **blocking**: it opens the pipe with `std::fs`, retries up to 2 s on
`ERROR_PIPE_BUSY`, and skips lines with an `event` field it does not know. Rejected: an async
client (every client would carry `tokio`), `serde` tagged enums for requests (an unknown method
would be a parse error instead of an answer a newer client can read).

### D-56 · M4 step 2: what the tray service does with a command
**Alive** means the heartbeat in the shared file moves within 40 ms and the mode is not `stopped`
(the mode alone lies after `audiodg` was killed). `set` is checked against the live paths of
`config.json`: an unknown path, a value that is not a finite `f32`, and two paths with one key are
refused; it writes to every alive endpoint and never creates a shared file (that is the APO's
job). `clear` empties every table and raises its `generation`. Endpoints are the `*.bin` files in
`run\` plus `default`. `set` is not saved to the config (saving comes with presets, D-58).
Rejected: trusting `mode` only; accepting any path (the owner would see "ok" for a typo).

### D-57 · M4 step 2: the pipe server (refines D-48)
`tokio` with a `current_thread` runtime on a thread named `sfx-pipe`, one task per connection, the
blocking `Service::handle` on `spawn_blocking`. The first pipe instance uses
`first_pipe_instance(true)`: a second tray fails with "Access is denied", which makes the pipe
single-instance too (the mutex of D-52 is still needed for the icon). The DACL is
`D:P(A;;GA;;;<current user SID>)` (protected) with `reject_remote_clients(true)`; the Win32 calls
are in `sfx-tray::security`. Rejected: a multi-thread runtime, the default pipe DACL (lets
Everyone read), `ctrlc` (`tokio::signal` was there; removed again in step 3b when the tray got an
"Exit" item).

### D-58 · M4 step 3: presets, `save` and the files of the tray
`preset apply <name>` writes the preset's text atomically into `config.json`, then empties the live
table and raises the `generation` (D-54). `save` without a name writes the config with the live
values laid over it into `config.json`, then clears; `save <name>` writes a new preset
`presets\<name>.json` and leaves `config.json` and the live values alone (clearing after a named
save would drop the tweak just saved). A name is letters, digits, spaces, `-`, `_` (64 at most); an
existing preset needs `--force`. `tray.json` (`{"version":1,"current_preset":...}`) holds the last
preset applied; the menu marks it only while `config.json` still parses to the same `Config`, so a
hand edit or a `save` removes the mark. A preset that does not parse is not offered (`apply`
answers `bad_preset`). On first start the tray writes `Flat`, `Bass boost` and `Vocal` if
`presets\` does not exist; they carry node ids and are the owner's afterwards. A preset that is
applied is copied as text (the owner's formatting stays); `save` writes normalised JSON. Rejected:
autosave after 1 s now, "current preset" as a plain remembered name (it lies after any edit), a
preset format of its own (D-50). **Bug found on the desktop and fixed:** after `save`, the APO
dropped the live values on the new generation but read the new file up to 500 ms later (two looks:
memory every 10 ms, file every 500 ms), so the sound went back to the old file's value for about
300 ms. `live_tick` now reads the file right after it dropped the live values, so the file and
the end of the overlay reach the audio thread together.

### D-59 · M4 step 3: the icon, the menu and the process
The icon is `crates/sfx-tray/assets/tray.ico`, included in the program (a placeholder until the
owner draws one). The menu lists the good presets alphabetically with the current one checked,
then "Open presets folder", "Start with Windows" (read from the registry) and "Exit"; the tray
looks at `presets\` about every 2 s and rebuilds the menu when the list changed. One instance
through the mutex `Local\system-audio-fx-tray` (the pipe's first instance of D-57 is the second
guard). In release `sfx-tray` is a GUI program (`windows_subsystem = "windows"` without
`debug_assertions`), in debug a console one; errors go to `logs\tray.log`. The main thread loops on
`MsgWaitForMultipleObjects` + `PeekMessageW` instead of timers or `GetMessage`, so clicks, refresh
and exit are handled in one place. Note: files made by an administrator's shell belong to that
administrator and a normal-user tray cannot replace them. Rejected: two icons by engine state and
a status line in the menu (the tray would have to ask the engine all the time), one binary per
mode.

### D-60 · M4 step 4: a file per endpoint, a target for every command, rules by hand (refines D-49)
Decided with `/grilling` (12 questions). **The APO** keeps the GUID from `PKEY_AudioEndpoint_GUID`
(lowercase, no braces, validated so it can never carry a path into a file name), reads
`config\<guid>.json` if it exists, else `config.json`, and looks every 500 ms, switching with the
usual crossfade when the first appears or goes. Its shared file is `run\<guid>.bin`; without an ID
it keeps `config.json` and `run\default.bin`. **The tray** manages the active endpoints that have
our CLSID in any `FxProperties` slot (a read-only registry scan on demand). Every command works on
one **target**: the endpoint the request names (optional `endpoint` field, `--device` in
`sfx-ctl`), else the Windows default playback device if managed, else the only managed one, else
`no_endpoint`; with no managed endpoint the target is the shared `default` files. Files are made
lazily; `sfx-ctl device reset` deletes one. `tray.json` keeps `devices.<guid>.current_preset` and
`rules: [{device, preset}]`, written by hand; a device-only rule is applied at tray start only to a
plugged-in managed endpoint with no file of its own (a starting point, not a law). The menu is flat
with one endpoint, a submenu per endpoint with two or more. Rejected: the fallback of D-49, the
long device ID as a file name (needs encoding), a watcher on the registry, copying `config.json`
to every endpoint at start, applying rules at every start (a `save` would be lost), commands for
rules (later, with the interface), an error instead of the shared files when nothing is managed.

### D-61 · M4 step 5: rules per application, the return restores what was there (refines D-51)
Four values chosen by Claude as the recommended defaults, **not** answered by the owner (who said
"fă cu valorile recomandate"); change any whenever the owner wants. (1) **Return:** a rule that
begins writes its preset into the endpoint's own file and saves in `tray.json`
(`devices.<guid>.rule_base`: the text before or none, the preset that counted, what the rule
wrote); about 3 s after the application is gone the tray puts the old text back (or removes the
file), but only while the file still holds what the rule wrote: if the owner applied another
preset meanwhile, that stays. `rule_base` survives a restart. (2) **Sessions:** the tray looks
every second at the WASAPI sessions (`IAudioSessionManager2`; system sounds skipped, exe name from
the process ID) of the endpoints some rule can apply to; no notifications. (3) **Rule shape:**
`{app?, device?, preset, name?}`, at least one of `app` and `device`. (4) **Endpoints:** an `app`
rule applies on every managed endpoint where that application has a session, or only on its
`device`; each endpoint has its own clock. Rejected: WASAPI session notifications (COM callbacks
and threads for a one-second gain), returning to a fixed "default preset" (would erase what the
owner had), restoring without comparing, watching the process list instead of sessions. **Changed
by the owner after the first desktop run:** only Active sessions count, not Inactive ones as D-51
said: Discord kept an Inactive session open after a call, so a rule would have stayed on. Cost: in
a game, a silence longer than 3 s ends the rule and it begins again when sound returns.

### D-62 · M4 step 6: global shortcuts from `tray.json`, balloons through `Shell_NotifyIconW`
Chosen by the owner (recommended options): a shortcut does `preset <name>` or `next` / `previous`
(the good presets in menu order, going round); it acts on the `device` it names, else the Windows
default device; written by hand in `tray.json` as `hotkeys: [{keys, preset | action, device?}]`
(keys like `Ctrl+Alt+F9`, parsed by `global-hotkey`), read at tray start. Notifications: balloons
through `Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)` on the icon's own entry (Windows 11 shows them
as toasts), for the result of a shortcut and for errors; not for rules per application (a game
would give one at every start and end of sound). `tray-icon` has no notification API and does not
say which `uID` it gave the icon, so `notify::Balloons::find` tries ids 1..8 with an empty balloon
and keeps the one Windows accepts; without one, balloons are off. Defaults chosen by Claude: the
same keys twice keep the first entry; an entry with neither or both of `preset` and `action` is
refused with a log line and a balloon. Rejected: WinRT toasts with an AUMID (more code, probably a
Start-menu shortcut), `sfx-ctl hotkey` commands, fixed keys, `bypass` and `reset` actions, a balloon
for each rule begin/end. Found in the step 7 run (two endpoints at once, M4 closed): `device list`
showed a rule after a preset chosen by hand during it; it now shows the rule only while the file
still holds what the rule wrote (D-61).

### D-63 · M5 scope: library + service + admin CLI; devices from `install.json`; slot by rule
Decided with `/grilling` (17 questions, all recommended options chosen). One crate,
`sfx-install-service`: a library (planner, backup, `install.json`) and one `.exe` with subcommands
(`run` = the service entry, `install`, `uninstall`, `update <dll>`, `device add|remove|list|repair`,
`status`, `simulate-driver-update`). It rewrites the `.ps1` scripts in Rust (D-19); the MSI
installer stays in R. The owner picks devices with the elevated CLI (`device add <guid>`), which
writes `install.json` (admin-writable only); the tray has no path to HKLM, and M6 will launch the
same CLI with a UAC prompt. Slot chosen at `device add`: EFX if empty, else the first free of MFX,
SFX (D-34), `--slot` overrides it, and the choice is stored. A foreign APO is never replaced
without `--replace`; a repair repeats the stored choice. Rejected: a pipe from the tray to the
service that edits HKLM (a standard user could register an APO in `audiodg`), every device
automatically (Dolby/Realtek devices, no opt-out), always EFX, trying slots at run time (needs
playing sound and several audio restarts), keeping the scripts (two copies of the logic), an
installer inside M5.

### D-64 · M5: detect with registry notifications, repair without surprises, tell the tray by a file
The service watches `MMDevices\Audio\Render` (subtree) with `RegNotifyChangeKeyValue`, debounces
about 2 s, and does a full check every 5 minutes (DLL, COM and APO keys, the slot values of every
device in `install.json`). It repairs every GUID of `install.json` that still exists in the
registry, even if unplugged; a vanished GUID is `missing` (no matching by name; D-71 refines
this). At most 3 repairs in 10 minutes per device, then `conflict` (retry once an hour or `device
repair`), so a driver that keeps rewriting the slot cannot start a loop. Restarting `audiosrv`
after a repair: decided by D-72. "Audio enhancements" off is detected and shown
(`enhancements_off`), never changed: balloon plus a menu item "Open sound settings". The service
(session 0, cannot show anything) writes `state\install-status.json` atomically; the tray reads it
in its once-a-second loop and gives a balloon on change. Rejected: polling every 30 s,
`IMMNotificationClient` (COM in a service, does not cover a missing DLL), a read-only second pipe,
the Windows Event Log, restarting audio after every repair (D-72 later accepted it with limits),
fixing `Disable_SysFx` automatically (undoes the user's choice).

### D-65 · M5: structure, backup, DLL source and migration
A pure `plan(wanted, observed) -> actions` tested with a fake; the Windows layer is thin and holds
the `unsafe`; no `tokio` (a main thread, a stop event and the registry event). Start type
Automatic, restart on failure, log in `logs\install-service.log`. Fact: an endpoint's
`FxProperties` is owned by SYSTEM and `Administrators` have `SetValue`, so SYSTEM needs no ACL
change. Backup per device: the original slot values go into `install.json` and a `reg export` into
`backup\`; `device remove` restores them, `uninstall` removes the service, DLL, COM/APO keys and
every device; the service never deletes anything on its own. DLL: `install` keeps a source copy in
`Program Files\system-audio-fx\bin\`; the service checks presence and content and restores from
it; a new DLL goes in only with `update <path>`, which stops audio once. Migration:
`unregister-apo.ps1` on each endpoint, then `device add`; no importer of old backups; the scripts
are deleted after the real test, `trace-apo.ps1` stays. Rejected: a service on `tokio`, PowerShell
launched by the service, two crates sharing a core, re-saving the "original" at each repair (could
record what a driver put over ours), automatic DLL updates.

### D-66 · M5 step 1 (spike on the desktop): Program Files works; "Audio enhancements" is `FxProperties ,5`
Facts, read on the desktop. (1) **The DLL loads from `C:\Program Files\system-audio-fx\`**; the
VERSIONINFO was the missing piece of D-25, System32 is not needed and the System32 mirror of D-65
is dropped. (2) **Editing the slot value does not reach a running graph:** with the value removed
and written back, `audiodg` logged no unlock or new lock; only a restart of `audiosrv` did it.
Whether a value written while no graph is open is taken without a restart decided D-72. (3)
**"Audio enhancements" off** adds the DWORD `1` to the endpoint's `FxProperties` as
`{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5` (absent before); turning it on again **deletes** the
value. So the service reads: present and non-zero = off.

### D-67 · M5 step 2: the library, with one `System` trait instead of a `Registry` trait
`sfx-install-service` has `slot`, `config`, `system`, `plan`, `device`, `limiter` and `fake`, all
tested without Windows. **One trait, `System`,** holds every read and write on the machine
(endpoint exists, read and write one slot, "enhancements off", the two class registrations, the
DLL) instead of D-65's `Registry` trait. A slot is a `SlotValues { clsid, modes }` with `None` for
a missing value, used for what is there, what we want and the saved original, so one `write_slot`
covers register, repair, restore and clear. `observe` makes an `Observed` (a read error on one
device marks only that device; one on the DLL or classes fails the whole look), `plan` is a pure
function over it, `Plan::limit` asks the `RepairLimiter` and `apply` runs the actions in order,
files first, without stopping at a failure. The limiter's retry is exact: after the hour one
attempt is allowed and a second failure inside the window is a conflict at once. `add_device`
refuses an endpoint that already holds our class in any slot (unregister first, D-65);
`remove_device` restores the original only while the slot still holds our class. `write_atomic`
moved to `sfx-ipc::files`. Rejected: two traits (`Registry` and `Files`) that every fake would
implement together; a limiter that clears its history after the hour.

### D-68 · M5 step 3: the real `System` on `winreg`, the CLI, and `install\` as a locked folder
`WindowsSystem` implements `System` with `winreg` (safe API) and `std::fs`; the registry root is a
parameter, so tests run the same code against a scratch key under `HKCU` without administrator
rights. `write_slot` opens `FxProperties` with only `KEY_SET_VALUE` (Administrators have no
`CreateSubKey` there) and writes the class ID last when it goes in and first when it goes out.
`DllState::Different` is a byte comparison with the source copy (no hash crate). **Layout (D-65
refined, D-66):** `Program Files\system-audio-fx\sfx_apo.dll` is what `audiodg` loads and the COM
class points at, `bin\sfx_apo.dll` is the source copy; no System32. **CLI** (`clap` + `anyhow`):
`install [--dll]`, `update <dll>`, `uninstall`, `status`, `device list [--all]`, `device add <guid>
[--slot] [--replace] [--restart-audio]`, `device remove`, `device repair [guid]`. `device add`
refuses before the classes exist, exports the endpoint's `FxProperties` with `reg export` into
`backup\` first, then registers, then saves `install.json`. Audio is stopped and started with `net`
and `sc` only for `update`, `uninstall` and `--restart-audio`. **Permissions:** `install.json`
moved to `ProgramData\system-audio-fx\install\install.json` (changes D-63's path): Users may create
files in `system-audio-fx`, and an atomic write makes a new file that would not keep an ACL set on
the old one, so the folder carries it (inheritance removed; SYSTEM and Administrators full, Users
read); `backup\` is Administrators and SYSTEM only. Rejected: `windows` crate registry calls for
this step (more `unsafe`), a hash crate, the service API for stopping audio, a command to adopt a
registration made by the scripts.

### D-69 · M5 step 4: the service loop, the status file and what is left for later
**Loop (`daemon`, `checker`):** a look at the start, then after every change under
`MMDevices\Audio\Render` (debounce 2 s, re-armed before the look) and every 5 minutes; each look is
read `install.json` (a broken file keeps the last good list), `observe`, `plan`, `Plan::limit`,
`apply`, then the status. The service's own writes wake it once more; that look costs a few reads,
so there is no filter for "our own writes". **Status file** `state\install-status.json`
(`StatusFile`, version 1): `events` grows by one when a device or the files changed in any way,
`updated` is refreshed at least every 60 s so a stale file means a dead service, and each device
keeps `repaired_at` after it is `ok` again, because a repair shows as `repaired` for only 2 s:
**the tray must react to `events` and `repaired_at`, not to the word `repaired`.** **Windows
service** `SfxInstallService` (`windows-service`): LocalSystem, automatic start, restart after a
crash (5, 30, 60 s), runs `bin\sfx-install-service.exe run`; `install` stops it, copies the program
to `bin\`, creates or corrects the service and starts it; `uninstall` removes it first so that it
does not repair what is being taken away. The only new `unsafe` is `watcher` (an event, the
registry notification and one `WaitForMultipleObjects`). `run --console` runs the same loop in a
terminal; `simulate-driver-update <guid>` removes our values from a device. The file logger moved
to `sfx-ipc::log`. The restart of `audiosrv` after a repair was left for D-72. Rejected:
restarting after every repair (then), ignoring our own writes by timing, polling only.

### D-70 · M5 step 5: the tray reads the install status file
`StatusFile`, `DeviceStatus`, `DeviceState` and `FilesStatus` moved to `sfx_ipc::install_status`
(with `parse`, `to_json`, `same_news`): the tray must not depend on the install crate (it would
pull `winreg`, `windows-service` and the CLI into the tray), and a Rust `impl` must sit in the
crate that defines the type. Rejected: the tray with its own copy of the JSON structs. **Rules
(`sfx-tray::installwatch`, pure, a passed-in clock):** no file means silence (the service is
optional); the first look reports only what is wrong now; after that nothing happens while `events`
is the same, and a diff says what is new (`repaired_at` changed, a problem state entered,
enhancements newly off, files repaired or broken). If `updated` is older than 15 minutes the service
is taken as dead and that is said once. Device names come from the same `devices` call as the menu,
the first 8 characters of the GUID as a fallback. **Menu:** "Open sound settings" is always shown
and runs `explorer ms-settings:sound`. Not done: a warning line in the menu when a device is in
conflict (balloons only).

### D-71 · M5 step 6: a real driver update gives the device a new endpoint; the service follows it
**Fact found in a real test (HyperX Cloud 2, "Update driver" to the generic USB audio driver):**
the old endpoint key was **deleted** and a new one appeared for the same USB adapter (the
adapter instance `{1}.USB\VID_...\...` and the name stayed). A driver update can change the
device's identity, not only remove our values; the service had only said `missing` forever.
**Decision (owner, `AskUserQuestion`):** follow the device automatically and move its settings.
`install.json` keeps an `identity` per device (the adapter instance and the endpoint name), learned
at `device add` or at the first look. When a managed endpoint is gone and **exactly one** endpoint
that nobody manages has the same identity, `adopt` registers the APO there in the same slot and
with the same `replace`, swaps the entry (the saved original becomes what the new endpoint held),
renames `config\<old>.json` to `<new>.json` (not over an existing one) and writes the move into
`install.json` (`moved`, kept for a week, at most 10). The service copies `moved` into the status
file; the tray moves its own settings (`tray.json`: remembered preset, rule in force, rules and
shortcuts that name the device) once per run and says so in a balloon. Two candidates, or two gone
devices claiming one endpoint, are not guessed: the old entry stays `missing`, the balloon tells
the owner to run `device adopt <old> <new>`, which does the same by hand. A saved `install.json`
that does not parse is never overwritten by a follow. Rejected: only telling the owner; following
without moving the settings (the EQ would be lost at every update); matching by name only (two
"Speakers" on different adapters); the tray editing `install.json` or the service editing
`tray.json` (each file keeps one writer; `moved` is the message between them). **Limits:** a
device the user renamed in Windows before the update is not matched (use `device adopt`); old
entries get their identity only while their endpoint still exists. **Facts from the real runs:**
Windows creates the new endpoint key, then deletes the old one 0.3 s later, and the endpoint's
GUID changed twice in 30 s during one update, which the service followed each time about 1 s
later; the new endpoint's `original` can be empty (the driver did not copy the old foreign APO's
value); and `audiodg` only probed our DLL on the new endpoint and processed nothing until the
audio service was restarted (D-72).

### D-72 · The service restarts the audio service by itself after a repair (M5 step 6)
A repair is not enough after a real driver update (D-71). **Decision (owner, `AskUserQuestion`):**
the service restarts the Windows Audio service **at once** after a successful repair (slot, DLL or
class) or a follow, without waiting for silence; the sound stops for 2-3 seconds. Limits so that a
driver that keeps undoing us cannot cut the sound in a loop: at least 20 s between two restarts (a
held-back one is retried every 5 s) and at most 3 in 10 minutes (then one warning in the log;
`device repair --restart-audio` still works by hand). A restart that fails is logged and counted,
never retried in a loop; `audio::restart_quietly` starts the service again even when stopping it
failed, and tries the start twice. The time goes into the status file (`audio_restarted`) and the
tray says so in a balloon. Rejected: waiting until no audio session is active (the plan of D-64
and D-69: the owner prefers the effect at once; it also needed WASAPI in a service), a menu item
"Restart audio" (a channel from the tray to the service), only telling the owner. **Limits:** a film
or a call stops for a moment at every driver update; the first look after the service starts also
restarts audio if it had to repair something. The limit of 3 is covered by tests only.

### D-73 · The service deletes the shared files of vanished endpoints (M5 step 6)
At every look the service deletes `run\<guid>.bin` when the GUID is neither in
`MMDevices\Audio\Render` nor in `install.json` (a managed device that is only unplugged keeps its
file). `default.bin` and anything that is not a GUID are never touched, nothing is deleted when the
registry lists no endpoint at all (more likely a failed read), and a file still open stays until a
later look. Rejected: the APO deleting its own file (it runs in `audiodg` and does not know the
endpoint is gone), the tray doing it, also deleting `config\<guid>.json` (the owner's settings;
they move with a follow, D-71).

### D-74 · The interface is built with GPUI (M6)
Decided with `/grilling`. **Decision (owner):** GPUI, with `gpui` and `gpui_platform` at the exact
version `=0.3.0` from crates.io (pre-1.0, so an upgrade is its own step; no fork, so the types are
not mixed) and `gpui-component =1.0.0` for the plain controls; the EQ curve, the meters and the
chain list are drawn by us. Windows: Direct3D 11 and DirectWrite; a `--release` build needs
`fxc.exe` of the Windows SDK. The theme follows Windows (light or dark). **Safety net:** step 1 of
M6 was a spike (a window with the EQ curve dragged on fixed data); if it failed on build, 60 fps,
text or DPI, we would go to Slint. **Rejected:** a prototype in all three candidates, Tauri (a
JS/TS stack next to Rust), a GPUI fork.

### D-75 · M6 scope, the pipe methods for the interface and how edits apply
**Scope of v1:** chain editor (reorder, bypass, add, remove), EQ curve, preamp, balance, presets, a
device selector (default: the Windows default device), live meters; spectrum, A/B, CPU and latency
and undo come later in M6; rules per application, shortcuts and device registration stay in files
and the CLI. **Pipe:** new methods `config_get`, `config_set` (the whole chain, validated by the
tray with the compiler, written atomically) and `effect_types` (the catalogue from `ParamInfo`, so
M7 effects show up without UI code). `config_set` carries the config's revision (D-76) and is
refused if it is stale; the interface reloads with a short message when something else changed the
config. **Edits are live:** a slider uses `set` (glide), a structural change uses `config_set`, no
Apply button; a preset is saved explicitly and "Revert" goes back to the last preset. Meters come
from `status` over the pipe. **Process:** `sfx-tray` starts `sfx-ui.exe` from "Open", one instance.
**Code:** a pure, tested model and a thin GPUI view; the pipe goes through a background thread with
the blocking `sfx-ipc` client, no `tokio` in the interface; the curve comes from the engine's own
filters (D-77), so what is drawn is what is heard. **Rejected:** a draft with an Apply button, last
write wins (a rule's preset could be overwritten unseen), small chain operations in the pipe, the
interface writing preset files itself, reading the mapped file from the interface (the layout
would leak), formulas written again in the interface.

### D-76 · M6 step 2: the revision of a config is a hash of its file; the catalogue comes from the effects
Refines D-75. `config_get` returns a `revision`, a hash (FNV-1a, 16 hex digits) of the text of the
file the engine reads, and `config_set` must send it back; `none` means "no config file yet". A
hash also sees a hand edit, a preset applied by a rule or `sfx-ctl`, and a file moved by the install
service, which a counter kept in the tray would miss, and it needs no state. `config_get` gives the
file with the live values laid over it (what is heard); `config_set` refuses a stale revision
(`config_changed`) or a config the engine would not read (`bad_config`), passes on the compiler's
warnings, writes the endpoint's own file atomically and drops the live values like a preset does;
two `config_set`s cannot both pass (a lock around compare and write). `effect_types` is built in
`sfx-engine::catalog` from the effects' own `params()`, so ranges cannot differ from what an effect
enforces. The interface gives nodes an `id` when it adds an effect (D-47). Rejected: a counter in the
tray (blind to hand edits), a counter in the shared file (exists only while an engine runs), the
catalogue types in `sfx-ipc` (it would depend on `sfx-engine`). **Limit:** the compare and a rule's
write are not under one lock, so a rule that writes in the same few milliseconds can still be
overwritten; the next `config_get` shows what happened.

### D-77 · M6 step 3: the curve is computed in `sfx-engine`, from the filters that run
Refines D-75: the frequency-response function already existed (`Coefficients::magnitude_db`), so
`sfx-dsp` got nothing new; what was missing is the step from a config to its filters, which only
`sfx-engine` knows (limits, default Q, band kinds). `ParametricEq::response_db(freqs, sample_rate)`
is the combined curve of the bands as the EQ accepted them, `Band::response_db` one band's shape,
`Node::response_db` the node's curve (an EQ's, a flat line at a preamp's gain, 0 dB for a balance).
The sample rate is a parameter because the curve bends near Nyquist (it comes from `status`).
Rejected: a curve formula in the interface, an overall chain curve with the automatic headroom
(a separate gain; the interface can show it next to the curve), putting the config-to-filter step
in `sfx-dsp` (it would have to know `Config`). A test runs a sine through the real compiled graph
and finds the curve's gain within 0.05 dB.

### D-78 · A node can be bypassed, with a `bypass` field in the config (M6 step 4)
D-75 promised a bypass for each effect, but the config format had none. **Decision (owner,
`AskUserQuestion`):** every node may carry `"bypass": true` (missing means false and is not written
back; `version` stays 1, so every old file still reads). The compiler leaves a bypassed node out
like a neutral one, so live parameters, the plan diff and the glide work as before; a bypassed EQ no
longer asks for automatic headroom and its curve is flat, and its live paths still exist. The values
stay in the file, so switching it on again gives back what it was. Rejected: no bypass in v1, a
bypass kept only in the window (it would vanish with the window and never show in presets).

### D-79 · M6 step 4: the interface's logic is a library, `sfx-ui` has a lib and a bin
`sfx-ui` is a library (`catalog`, `chain`, `plot`, `link`) and a thin binary (the GPUI window).
`Chain` holds the config the tray sent and its edits (limited to the catalogue's ranges) and says
for each edit whether it is `Live` (the node has an `id`: send `set`, it glides) or `Structure`
(send the whole chain with `config_set`). `Link` is one thread with the blocking `sfx-ipc` client:
it connects (again after a loss, every second), loads config, catalogue, devices and presets, asks
for `status` about 20 times a second (the tray's answer takes about 40 ms, so 30 Hz is not
reachable), looks twice a second whether the revision changed (D-76), sends only the latest value
of each live path. A missing config is an answer (`config: None`): the window starts empty and the
first push uses `REVISION_NONE`. Rejected: `tokio` in the interface, one thread per request,
polling the config at the meter rate. **Known cost:** `set` goes through the tray's `alive_file`,
which waits about 40 ms to see the heartbeat move, so a drag sends at most 20-25 values a second;
if it feels slow the tray can remember a positive check for a moment.

### D-80 · M6 step 5: the screens, their look and how edits travel
The window is the signal path on the left (Input meter, the effects joined by a line, "Add effect",
Output meter) and the editor of the selected effect on the right: the EQ curve full width with a
pill per band and a row of typed values, or one big readout and a fader for preamp and balance.
Header: engine state, device and preset menus (save as preset there). Look: night indigo
(`#14131F`, `#1D1B2C`) or lavender paper (`#F1F0F7`), following Windows; one signal pink
(`#FF5C8A`, deeper on light) used only for the curve, the selected effect and the point being
moved; meters stay green, amber, red because there the colour is information. Type: Segoe UI
Variable with equal-width digits, icons from Segoe Fluent Icons, sentence case. Edits: a value of
a node with an `id` goes out as a live `set` (the link coalesces them); adding, removing, moving,
bypassing and changing a band's kind send the whole chain with `config_set`, one at a time (a
second waits for the answer, so its revision is right). A refused `set` (no engine) falls back to
`config_set`; a stale revision reloads and says so. The link writes live values into the file after
700 ms of stillness, so what you hear is what is saved (D-75). Typed values use `gpui-component`'s
text field, parsed on Enter or on blur. Menus are our own. The tray gets "Open interface", which
starts `sfx-ui.exe` from its own folder and does nothing while that window is open. Rejected: a
ready-made component kit look (reads as every other app), a theme toggle in the window, tabs per
effect (the order of effects is the sound, so it is shown as a path), undo (then; D-86). Not done:
tooltips on icon buttons, Escape to close a menu, remembering the window's size.

### D-81 · The engine says which config format it understands; the window warns when it is older
`sfx_engine::CONFIG_FORMAT` (now 2: 1 was the first format, 2 added `bypass`) is a level raised
with every new config field. The APO writes it into the shared memory when it opens the stream
(`Status::config_format`, in four bytes that were padding, so `LAYOUT_VERSION` stays 1 and an old
DLL leaves 0), the tray passes it in `status`, and `sfx_ui::engine::is_outdated` is true when an
engine is running on the endpoint with a lower level than the window's build; the window then shows
an amber strip saying some changes are not heard and how to update (`sfx-install-service update`,
as administrator). Found when `bypass` did nothing: the installed DLL rejected the file (`unknown
field`) and kept the last graph, the right fallback but invisible. Rejected: a new `LAYOUT_VERSION`
(the new tray would read an old DLL's file as "not running"), asking the DLL for a version through
COM, refusing the edit in the window (the engine may be newer than the window). An engine that is
not running says nothing (its file may be left over).

### D-82 · The window names effects that have no `id` the first time it sends the chain
An effect without an `id` cannot be moved live, so every edit of it sent the whole chain. The owner
asked for ids to be added: the first time the window sends the chain (`config_set`), 
`Chain::assign_missing_ids` gives each such effect `<kind>-<n>` (`eq-1`, `balance-1`); existing ids
stay. Opening the window writes nothing. Refines D-79 ("nothing is rewritten behind the owner's
back"): the rewrite now happens, with the owner's agreement, at the first edit. Rejected:
assigning on load (a shared `config.json` would be rewritten by opening the window), a separate
"make live" button.

### D-83 · M6: the spectrum before and after the whole chain, computed in the engine
One spectrum for the input of the chain and one for its output (the left and right sum, the same
two points the meters read), in a panel under the editor, titled as the whole chain; on the EQ it
lines up in frequency with the curve. It is computed **in the engine**: the audio thread only
copies the mono sum into two lock-free rings while the spectrum is wanted; the APO's control thread
runs a 4096-point FFT every 50 ms and writes 121 bands (1/12 octave from 20 Hz) per signal, as dB,
into the reserved words of the shared memory (a request counter, a version, a sequence number, then
the bands, four bytes per band). The tray's `spectrum` method bumps the request counter and reads
the bands; the engine computes only while the counter has moved in the last second, so a closed or
frozen window costs nothing. The window smooths in time (rise at once, fall about 24 dB/s), adds a
tilt of 4.5 dB per octave around 1 kHz so music reads flat, and draws on a fixed scale of about
-90 to -6 dBFS; the panel can be hidden; an engine without the spectrum (version 0) gets a line
saying to update it; the window says "Waiting for audio" when the input is silent. Changes D-75's
"FFT in the interface": the 4 KB would hold about 512 samples per signal, 94 Hz between bins, which
blurs the bass. Rejected: FFT on the audio thread, raw samples to the window with a bigger shared
block (a new `LAYOUT_VERSION` would break old DLL and new tray, as in D-81), a spectrum per effect
(a copy after every effect all the time; later if wanted), left and right apart, an auto-scaled
axis (a louder output would not look louder), an overlay only on the EQ plot.

### D-84 · M6: A/B between two variants of the chain, kept in the window
An "A/B" button starts a comparison: B is a copy of the chain as it is, A is heard. A strip shows an
A | B switch (also Ctrl+1 and Ctrl+2), the estimated loudness difference, "Done" (keeps the heard
variant, drops the other) and "Cancel" (back to A, drops B). The chain being edited is always the
heard one, so every screen, meter and the spectrum work on it as before; the other variant waits in
the window's memory (`sfx-ui::compare`). Switching sends the whole chain with `config_set` (the
engine crossfades, no click), so the file on disk is always the heard variant. Nothing is saved for
A/B itself. A preset applied or saved during A/B goes to the heard variant; another device, a
reconnect or a change by something else (a rule, `sfx-ctl`) ends A/B with a message instead of
writing over it. **Level:** the strip turns amber above 0.5 dB with a hint that louder tends to
sound better; it corrects nothing. The estimate is `Config::estimated_gain_db` in `sfx-engine`:
preamps, EQ curves and the automatic headroom added up (a boost makes the engine cut the whole
chain), averaged with equal weight per octave between 50 Hz and 10 kHz (pink noise). It comes from
the settings, not the music, so it is stable and shown before you switch. Rejected: an "original vs
processed" switch only (that is the bypass); a preset as a fixed B; two slots that always exist;
slots saved on disk (rules per application would rewrite the config under it); automatic loudness
matching (needs loudness measurement, M7); a difference measured from the meters (jumps with the
song); a global hotkey from the tray. Note: an action only reaches a GPUI view that is in the path
of the focused element, so the window's root needs a focus handle.

### D-85 · M6: what the chain costs and delays, measured only while a window looks
The header shows a second line (`0.64 % CPU · peak 0.09 of 10 ms · delay 0 ms`) and each effect
shows its own share of one core (`-` for one the engine left out). The figures are the engine's
average over about half a second, plus the longest block and the block's time; nothing is smoothed
again in the window. A share is amber above 2 % (the project's target) and red above 10 %; the peak
turns red only when one block took as long as the audio it held (a dropout). **How:** the `Runner`
times its blocks, and each effect inside the `Graph` (`process_timed`, two clock reads per effect),
only while a shared flag is set, and adds nanoseconds to atomic counters (`sfx-engine::cost`). The
APO's control thread (`CostSide`, like the spectrum's side in D-83) sets the flag while the tray's
request counter moves and every 500 ms writes parts per million of a core, the longest block, the
block length, the latency in frames and, per effect, its config node, share and latency into
reserved words of the shared memory (`LAYOUT_VERSION` unchanged). The tray's `cost` method bumps
the counter and reads them. The compiler records which config node each stage comes from
(`Graph::node_of`): dropped nodes have no stage, merged preamps count for the first, the automatic
headroom belongs to no node (total only). **Latency** is the sum of `latency_samples()`; all of
today's effects have none. **`MODE_FAULTED`:** `Effect::on_fault()` (default does nothing) is
called once after a caught panic and the engine writes `MODE_FAULTED`, so the window's red "Passing
audio through" shows. An engine without this (version 0) shows no figures. Rejected: timing all
the time, the APO's old whole-block `Timing` for the total (lives in the COM layer, read only at
unlock), only a total (useless once M7 brings heavy effects), only the average (hides the one long
block that makes a click), leaving latency out until an effect has one.

### D-86 · M6: undo and redo of the chain, a step per gesture, kept in the window
Ctrl+Z undoes and Ctrl+Y (or Ctrl+Shift+Z) redoes the last change to the chain; two header buttons
do the same, with a tooltip naming the step and a notice after each. **A step is a gesture:** a
whole drag, a typed value, a reset, an add / remove / move / bypass, a changed band type; quick
turns of the wheel on a Q (less than 0.5 s apart) are one step; a preset applied from the menu is
one step. Undoing selects the effect and band the step touched. **How:** `sfx-ui::history` keeps
whole copies of the `Config` (a few KB each, 100 steps at most): a step holds the chain as it was
before the gesture and the selection then; going back swaps it with the chain being edited and
sends the whole chain to the tray like any structural change. A gesture that changed nothing is not
a step; a new step empties redo. **A/B (D-84):** each variant has its own history, swapped with the
chain; switching is not a step; Done keeps the history of the variant kept, Cancel that of A.
**Cleared** on another device, a new read of the settings, a change from outside, and when the
window closes (not saved to disk). The keys are bound in a context `SfxWindow && !Input`, so in a
text field Ctrl+Z still undoes the text. Rejected: one step per value sent to the engine (a drag
would be dozens), undo only for structure changes, inverse commands instead of copies (one inverse
per kind of edit to keep right, for a saving of a few KB), one history across A and B, a history
saved on disk, keys that also work inside a text field.

### D-87 · Every managed device owns a config file, made when it is registered
`device add` and `device adopt` make `config\<guid>.json` as a copy of `config.json` (an empty
chain if that is missing or not JSON with a `version`); the install service does the same at every
look for a managed device that has none (the ones registered before this, or a deleted file) and
never touches a file that is there. The file is made by a hard link of a temporary file, so a
preset applied in the same moment is not overwritten. A device that moves to a new endpoint (D-71)
takes its file along first; the new file is made only if there was none. `device reset` no longer
deletes the file: it replaces it with a fresh copy of `config.json`, so the device never goes back
to following the shared file (the reply field `removed` became `replaced`). `config.json` stays as
the APO's last fallback and as the starting text. Rejected: making the file in the tray (not
running at install time), keeping `device reset` as a delete (the service would remake the file
within minutes), an empty chain for every new device (a device would go quiet when the owner had
set a shared sound).

### D-88 · A test counts allocator calls on the audio thread
The test binaries of `sfx-apo` install their own global allocator that counts `alloc`, `realloc`
and `dealloc` on the thread that is processing, only while it processes. `alloc.rs` drives
`Processor::process` through live values, a new graph, silence, a long block, NaN, a trip and
back, with spectrum and cost on; `com.rs` counts around `APOProcess`. The panic path is left out.
Rejected: `assert_no_alloc` (old, and about 40 lines of our own do it), reading the code only.

### D-89 · The legacy EFX value works next to composite effect keys
The laptop's Realtek speakers hold their effects only in the composite values
(`{d04e05a6-...},13..15`), which we neither read nor write, so `device list` shows the three slots
free. Writing the legacy EFX value (`,7`) worked anyway: the APO processed the sound (measured
2026-12-26). Not checked: whether Realtek's own endpoint effects still run next to ours. Rejected
for now: writing the composite values (more to back up and repair, and no case that needs it yet).

## Open

Decided when the roadmap reaches them; ask the owner first.

- **Licence:** GPL-3.0, MIT or other. Before the first public release; until then GPL code
  is read-only reference.
- **External plugins:** in the engine with a watchdog, or in a separate process (M8).
- **Noise suppression:** RNNoise vs DeepFilterNet (M9).
- **Own WASM plugin SDK, ARM64, Windows 10:** later, no date.
