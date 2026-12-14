# CLAUDE.md

System-wide audio effects for Windows, as an APO written in Rust: a modern alternative to
Equalizer APO. Free and open source, built by one person, Windows 11 x64 first.

## Where to find more

- [.claude/project.md](.claude/project.md) - the application plan: goals, architecture,
  effects, plugins, AI, settled vs open decisions, known challenges. Read it before design
  or architecture work.
- [docs/ROADMAP.md](docs/ROADMAP.md) - milestones and current status (what is done, what is
  next). Check which milestone is in progress before starting work.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) - how the parts are connected: processes,
  crates, data flow; marks what exists now vs what is planned.
- [docs/DECISIONS.md](docs/DECISIONS.md) - why X was chosen over Y, a few lines per decision;
  also the list of open decisions.
- [docs/system-audio-fx-overview.pdf](docs/system-audio-fx-overview.pdf) - the original
  overview (13 pages); [.claude/project.md](.claude/project.md) summarises it, read the PDF
  only if a detail is missing there.
- [docs/rust-for-cpp-csharp.md](docs/rust-for-cpp-csharp.md) - Rust notes for the owner.
- [docs/references.md](docs/references.md) - curated links per milestone (DSP formulas,
  existing crates, real-time audio, APO docs). Check it before implementing a milestone.
- Other folders can have their own `CLAUDE.md` with rules for that part of the code
  (e.g. [crates/CLAUDE.md](crates/CLAUDE.md)). Add one when a folder gets rules that matter
  only there, instead of growing this file.
- Links in these files are Markdown links with paths relative to the file they are in;
  code names and commands stay in backticks.

## Ideas are not fixed

The plan describes current thinking, not a final specification. When the docs conflict with
what the owner says now, follow the owner and update the docs. Don't treat open questions as
settled; decide them when the roadmap reaches them, and ask the owner.

## Working with the owner

- The owner is new to Rust and knows C++ and C#/Java well. Claude writes the code and
  explains the Rust concepts it uses, comparing them with C++ / C#, briefly and tied to the
  code just written.
- Chat in the language the person starting the conversation writes in; code, comments and
  docs in the repo stay in English.
- For planning and open decisions, use the global `grilling` skill (`/grilling`): it
  interviews the owner in rounds of numbered questions, each with a recommended answer,
  before design or architecture work starts. The owner picks the answers: ask each round with
  the `AskUserQuestion` tool (2-4 concrete options per question, the recommended one first and
  marked "(Recommended)", at most 4 questions per call), not as a text list with only a
  recommended answer. Never treat the recommendation as accepted until the owner chooses.
- Small, working steps that build and pass the checks, over large unfinished changes.
- Keep [docs/ROADMAP.md](docs/ROADMAP.md) and [.claude/project.md](.claude/project.md) up to
  date when plans change.
- **End of every task, before saying it is done:** update [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
  (crates, connections, status), [docs/DECISIONS.md](docs/DECISIONS.md) (new or changed
  decisions, 3-4 lines each, with the alternative rejected) and [docs/ROADMAP.md](docs/ROADMAP.md)
  ("Where we are" and the status table). If nothing changed in one of them, leave it alone and
  say so in one line.

## Non-negotiables

- Audio never stops because of this app: on any error the engine falls back to bypass.
- Code on the audio thread never allocates, locks, does I/O or panics (details in
  [crates/CLAUDE.md](crates/CLAUDE.md)).

## Git

- Commit only when the owner asks.
- Conventional Commits: `type(scope): short description`, e.g. `feat(dsp): add biquad filter`,
  `fix(engine): ...`, `chore: ...`, `docs: ...`, `refactor: ...`, `test: ...`, `build: ...`,
  `ci: ...`, `perf: ...`. Scope is optional (usually the crate without the `sfx-` prefix).
- One short subject line only: no body, no bullet list, no `Co-Authored-By` or other
  trailers, no mention of Claude.

## Commands

Run all of these before calling a change done:

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```
