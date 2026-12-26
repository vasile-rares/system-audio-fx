# crates/

Rules for the Rust code. Project-wide context: root [CLAUDE.md](../CLAUDE.md) and
[.claude/project.md](../.claude/project.md).

## Layout

- Cargo workspace; shared metadata, lints and profiles in the root
  [Cargo.toml](../Cargo.toml). New crates inherit them (`version.workspace = true`,
  `[lints] workspace = true`) and are added to `members`.
- [sfx-dsp](sfx-dsp/) - DSP building blocks. [sfx-engine](sfx-engine/) - `Effect` trait,
  effect graph, configuration. Both stay platform-independent: no Windows, COM or
  file-system assumptions.
- Other crates are created when their milestone starts ([docs/ROADMAP.md](../docs/ROADMAP.md);
  names tentative).
- `unsafe` and Windows/COM code stays in the platform crates, behind safe functions.
- A crate-specific `CLAUDE.md` can be added inside a crate when it gets its own rules.

## Audio-thread rules

Code that runs inside `Effect::process` (and anything it calls):
- no memory allocation, no locks, no system calls, no file access, no logging;
- no `unwrap`/`expect`/panicking paths; a panic is caught at the COM boundary → bypass;
- coefficients are recomputed off the audio thread; parameters are smoothed;
- denormals flushed to zero; NaN or severe clipping → bypass.

[sfx-apo/tests/alloc.rs](sfx-apo/tests/alloc.rs) fails when processing allocates or frees. A new
thing the audio thread can do (an effect, a message, a tap) gets its step in that test.

Targets: about 5 ms or less of added latency, 1-2 % of one CPU core for a typical chain,
close to zero CPU during silence.

## Code

- Don't overdo comments in code: clear names and small functions first. Comment only the
  non-obvious (why, not what): a formula's source, a real-time constraint, an `unsafe`
  justification. Rust concepts are explained in chat and in
  [docs/rust-for-cpp-csharp.md](../docs/rust-for-cpp-csharp.md), not in code comments.
- New DSP code comes with unit tests (frequency response, no NaN, silence in → silence out).
- When a new Rust concept appears, explain it to the owner and extend
  [docs/rust-for-cpp-csharp.md](../docs/rust-for-cpp-csharp.md).
