# Rust for C++ and C# developers

Short notes for reading and writing the code in this project. Each concept is compared with
what you already know from C++ and C#/Java, then linked to the milestone where it first appears
(see [ROADMAP.md](ROADMAP.md)).

For depth: [The Rust Book](https://doc.rust-lang.org/book/) (chapters 1-10 cover M1),
[Rust by Example](https://doc.rust-lang.org/rust-by-example/), and later
[The Rustonomicon](https://doc.rust-lang.org/nomicon/) for `unsafe`.

## Tooling

| Rust | C++ | C# |
|------|-----|----|
| `cargo` (build, test, deps) | CMake + vcpkg/Conan | `dotnet` CLI + NuGet |
| crate | library / executable target | project / assembly |
| workspace | CMake super-project | solution (`.sln`) |
| `Cargo.toml` | `CMakeLists.txt` | `.csproj` |
| crates.io | vcpkg registry | nuget.org |
| `cargo clippy` | clang-tidy | Roslyn analyzers |
| `cargo fmt` | clang-format | `dotnet format` |
| `cargo test` (tests live next to the code) | GTest | xUnit / NUnit |

## Ownership and moves (M1)

Every value has exactly one owner. When the owner goes out of scope, the value is dropped
(destructor runs). Assignment **moves** by default.

- C++: like every object being a `std::unique_ptr` / move-only type, with RAII everywhere,
  except the compiler forbids using a moved-from value.
- C#: no garbage collector. Memory is freed deterministically, like `using`/`Dispose` on
  everything, automatically.

```rust
let a = vec![1.0_f32, 2.0];
let b = a;          // moved; using `a` now is a compile error
let c = b.clone();  // explicit deep copy
```

Small plain types (`f32`, `u32`, `bool`, structs marked `Copy`) are copied instead of moved.

## Borrowing (M1)

Instead of copying, you lend a reference:

- `&T`: shared, read-only reference. Any number at once.
- `&mut T`: exclusive, mutable reference. Only one, and no `&T` at the same time.

C++ comparison: `const T&` and `T&`, but the compiler proves no reference outlives its
data and no one mutates something another reference is reading. This removes dangling
pointers and data races at compile time. That is why `process(&mut self, buf: &mut AudioBuffer)`
in the `Effect` trait is safe without locks.

## Structs, `impl`, traits (M1)

```rust
pub struct Gain { factor: f32 }

impl Gain {                              // methods, like a class body
    pub fn new(db: f32) -> Self { Self { factor: 10f32.powf(db / 20.0) } }
}

pub trait Effect {                       // like a C# interface / C++ pure virtual class
    fn process(&mut self, buf: &mut [f32]);
}

impl Effect for Gain {
    fn process(&mut self, buf: &mut [f32]) {
        for s in buf { *s *= self.factor; }
    }
}
```

- No inheritance of data. Behaviour is shared through traits.
- `Box<dyn Effect>` = heap object called through a vtable (C++ `unique_ptr<IEffect>`,
  C# interface reference). Used for the effect chain.
- `fn f<T: Effect>(e: T)` = generics resolved at compile time (C++ templates with concepts).

## Enums and `match` (M1)

Rust enums carry data (like `std::variant`, or a C# discriminated union that the language
doesn't have yet). `match` must handle every case.

```rust
enum FilterKind { Peaking { gain_db: f32, q: f32 }, LowShelf { gain_db: f32 }, HighPass }
```

`Option<T>` replaces null: either `Some(value)` or `None`.

`FilterKind` in `sfx-dsp` is exactly this: `Peaking { gain_db, q }` carries its own data,
and `Coefficients::new` uses `match kind { ... }` with one formula per variant. Add a
variant and the compiler lists every `match` that now needs a new arm. A `match` arm can
also return a tuple, `let (b0, b1, b2, a0, a1, a2) = match kind { ... };`, which is
destructured on the spot (C#: tuple deconstruction).

Other things used there: `const IDENTITY: Self = ...` on a struct is an associated
constant (like `static constexpr` / `const` in a class); `f64::from(x)` is a lossless
conversion and `y as f32` a lossy cast, both explicit.

## Errors: `Result` instead of exceptions (M1)

```rust
fn load(path: &Path) -> Result<Preset, Error> {
    let text = std::fs::read_to_string(path)?;   // `?` returns early on error
    Ok(parse(&text)?)
}
```

No exceptions. Errors are return values, like C++ `std::expected`. `panic!` exists, but means
"bug", like an assertion failure. In this project a panic must never cross into
`audiodg.exe`: it is caught at the COM boundary and the engine switches to bypass (M2).
That is also why clippy warns on `unwrap()` / `expect()`.

## Lifetimes (M1-M3)

Annotations like `&'a [f32]` tell the compiler how long a reference is valid. Most of the
time they are inferred. When the compiler asks for one, it is pointing at a real question:
"which data does this reference come from?"

A struct that holds a reference needs one too. `AudioBuffer<'a>` in `sfx-engine` wraps a
`&'a mut [f32]` that the host owns: the `'a` says "this buffer cannot outlive the slice it
borrows". C++ comparison: a class holding a `std::span<float>`, except the compiler rejects
a buffer that outlives its data (no dangling span). C# has no equivalent: `Span<T>` is a
`ref struct` with similar limits, but only for stack data.

## Modules, `pub`, `use` (M1)

One file = one module, declared in the parent with `mod name;`. Everything is private by
default; `pub` exports it. `pub use buffer::AudioBuffer;` in `lib.rs` re-exports a name so
users write `sfx_engine::AudioBuffer` and don't see the file layout. C++ comparison: a
header that includes and exposes selected names; C#: namespaces, but with private as the
default and no `internal` split across projects.

## `derive`, default methods, `Result` as a return type (M1)

- `#[derive(Debug, Clone, PartialEq)]` asks the compiler to generate those trait
  implementations (C++: `= default` on comparison and copy; C#: what `record` generates).
- A trait method can have a body, which implementors may keep or replace
  (`Effect::reset`, `Effect::latency_samples`). Like a C# default interface method.
- `impl std::error::Error for BufferError {}` makes an enum a proper error type that works
  with `?`, `Box<dyn Error>` and, later, `anyhow`. Errors are plain enums with data, not
  exception classes.
- Tests live in a `#[cfg(test)] mod tests` at the bottom of the same file, so they can see
  private items. `cargo test` runs them; they are not compiled into the release build.

## Threads: `Send`, `Sync`, `Arc`, atomics (M3)

- `Send`: safe to move to another thread. `Sync`: safe to share between threads.
  The compiler checks these automatically: data races are compile errors.
- `Arc<T>` = `std::shared_ptr<T>` with atomic refcount. `Mutex<T>` wraps the data it protects
  (you cannot touch the data without locking).
- On the audio thread we avoid `Mutex` and allocation entirely, and use atomics and
  lock-free swaps instead (§7 of the overview).

## `unsafe` and FFI (M2)

`unsafe { ... }` allows raw pointers, calling C/COM functions and similar. It doesn't turn the
checks off; it marks the places where *you* guarantee the rules. The goal is to keep it in a
thin layer (the APO crate) and expose safe functions to the rest of the code. The `windows`
crate generates Rust bindings for COM interfaces, similar to C++/WinRT.

### COM in Rust: `#[implement]`, raw pointers, `unsafe impl Sync` (M2)

- `#[implement(IFoo, IBar)] struct Apo { .. }` generates the COM plumbing (vtables,
  `QueryInterface`, reference counting) around a normal struct, like ATL's
  `CComObjectRootEx` in C++. You then write `impl IFoo_Impl for Apo_Impl` with one method per
  COM method; `Apo_Impl` is the generated wrapper that holds your struct. Methods take `&self`
  (COM has no `&mut`), return `Result<T>` where C++ would return an `HRESULT` plus an out
  parameter, and the `windows` crate converts between the two.
- Reference counting is automatic: cloning an interface (`.clone()`) is `AddRef`, dropping it
  is `Release`; when the count hits zero the struct is dropped (our `Drop` impl).
- A raw pointer (`*const T`, `*mut T`) is a C pointer: reading it needs `unsafe`, and every
  `unsafe` block carries a `// SAFETY:` comment naming who guarantees what. `&*ptr` turns a
  pointer you have checked for null into a normal reference.
- COM objects must be `Send + Sync`. Interior mutability through `&self` normally needs a
  `Mutex` (C#: `lock`); where a lock is forbidden we wrap `UnsafeCell` in our own type and
  write `unsafe impl Sync`, which means "the compiler cannot prove it, I guarantee it" (here:
  the APO threading contract). Wrong guarantees are undefined behaviour, so it stays rare and
  commented.
- `extern "system"` is the Windows calling convention; `#[unsafe(no_mangle)]` keeps the
  function name as written so `GetProcAddress` finds it.
- **Aggregation** (`aggregate.rs`): the audio engine creates an APO with `pUnkOuter` set, i.e.
  "you live inside my object". The factory then returns a separate `IUnknown` (the C++
  `INonDelegatingUnknown` of ATL's `CComAggObject`) and the outer object forwards `QueryInterface`
  to it. `#[implement]` cannot do that, so the object is written by hand: a `#[repr(C)]` struct
  whose first field is a pointer to a static vtable (`IUnknown_Vtbl`, three `extern "system"`
  functions). Complete aggregation needs one such pointer per interface: a `Slot` struct
  (`#[repr(C)]`: vtable pointer first, then a back pointer to the whole object) is what COM
  sees as "the interface pointer", like the sub-objects of a C++ class with multiple
  inheritance; the slot's `QueryInterface`/`AddRef`/`Release` call the *outer* object and its
  other methods forward to the real `Apo`. The forwarding functions are generated with
  `macro_rules! forward` (a pattern-matching macro, like a C++ template/preprocessor macro but
  checked by the compiler). `Box::into_raw` hands ownership to COM (like `new` without a `delete`); the last
  `Release` does `Box::from_raw` to take it back and drop it, the Rust form of `delete this`.

### Panics, `catch_unwind` and `cdylib` (M2)

- **Cargo features** are compile-time switches (C++: `#ifdef`/`-D`, C#: `#if` symbols). Code
  under `#[cfg(feature = "fault-injection")]` does not exist in a normal build, so the test
  panic cannot ship by accident. Turn it on with `cargo build --features fault-injection`.

- A **panic** is Rust's unrecoverable error (a failed `assert!`, an index out of range, an
  `unwrap` on `None`). By default it *unwinds* the stack like a C++ exception, running `Drop`
  on the way. Unlike C#, you do not catch it in normal code: errors are `Result`.
- `std::panic::catch_unwind(|| ...)` is the one place a panic is stopped; it returns `Err` if
  the closure panicked. It is the `try { } catch (...) { }` of the COM boundary: a panic that
  escapes into a C/COM caller aborts the whole process (here `audiodg.exe`, so all system
  audio), so every method Windows calls must wrap its work in it. `AssertUnwindSafe` tells
  the compiler "I know the data may be half-updated after a panic, and I handle that": here
  the answer is a sticky bypass flag.
- `AtomicBool` is a `std::atomic<bool>`: `load` and `store` with an `Ordering`. `Relaxed`
  is enough for a flag that guards nothing else.
- `Box<dyn Effect>` is a heap pointer to any type implementing the trait (a `unique_ptr` to
  an abstract base, or a C# interface reference). It is created once; calls through it are
  virtual calls and allocate nothing.
- `crate-type = ["cdylib", "rlib"]`: `cdylib` is a C-style DLL (only `extern "system"` /
  `#[unsafe(no_mangle)]` items are exported); `rlib` is the normal Rust library that tests and
  other crates link. A crate can build both.

## Memory layout (M4)

`#[repr(C)]` gives a struct C layout, needed for shared memory between processes.
Without it, Rust may reorder fields.

- **A block made only of atomics** (`sfx-ipc`): `AtomicU32` and `AtomicU64` have interior
  mutability, like `std::atomic<T>` in C++, so you can write them through a shared `&`. That is
  why two processes can hold a `&SharedBlock` over the same memory without `&mut`. A test
  checks `size_of` and `align_of`, the Rust version of a `static_assert` on `sizeof`.
- **A memory-mapped file**: `memmap2::MmapRaw` is `CreateFileMapping` + `MapViewOfFile`, freed
  by `Drop` like a C# `using`. We get a raw pointer and turn it into `&SharedBlock` in one
  `unsafe` block whose comment lists the three facts that make it sound (size, alignment,
  lifetime).
- **A callback as `impl FnMut(u32, f32)`**: `live.tick(|key, value| moved.push((key, value)))`
  is a lambda that captures `moved` by mutable reference, like `[&moved](auto k, auto v)` in C++
  or an `Action<uint, float>` in C#. `impl FnMut` in a parameter is a generic, so the call has
  no allocation and no virtual call.
- **An enum that carries data as a message** (`Message::Graph(Graph)` or `Message::Change(..)`):
  like a `std::variant`. One queue with one type of message keeps the order of a graph and the
  changes meant for it. `peek()` looks at the front without taking it, so the audio thread can
  leave a graph in the queue until the fade ends, and still take the changes behind it.
- **`HashMap<String, Target>`** is `unordered_map` / `Dictionary`; iterating it gives no
  order, so `Controller::paths` sorts before it returns.

## Async, `tokio` and a blocking client (M4 step 2)

- **`async fn` is lazy.** In C#, calling an `async Task` method starts it; in Rust it only builds
  a *future* (a state machine, like the one the C# compiler makes) and nothing runs until
  something polls it. That something is a *runtime*, here `tokio`; C# has it built in
  (`SynchronizationContext` + thread pool). `.await` is the same word with the same meaning.
- **One thread for all connections.** `Builder::new_current_thread()` makes a runtime that runs
  every task on the calling thread; `tokio::spawn` is `Task.Run` but cooperative: a task only
  yields at an `.await`, so a long blocking call would freeze every connection. Blocking work
  (`Service::handle` reads files and sleeps 40 ms) goes to `spawn_blocking`, which is a thread
  pool, like `Task.Run` in C#.
- **`tokio::select!`** waits for the first of several futures and drops the others; here "a client
  connected" or "stop was asked". C# has no direct twin (`Task.WhenAny` is close, but the loser
  keeps running there, while here it is cancelled by being dropped).
- **A channel for one message:** `oneshot::channel()` is a `TaskCompletionSource<T>` that can be
  completed once; `std::sync::mpsc` is a `BlockingCollection<T>`. `ServerHandle` keeps the
  sender of the first and `Drop` sends "stop" and joins the thread: RAII for a thread, like a
  `using` around a worker in C#, or a destructor that calls `join()` in C++.
- **`Arc<Service>`** is `shared_ptr<const Service>`: every connection task holds a clone, and
  `handle(&self)` only needs `&`, so no lock is needed.
- **The client has no `async` at all.** A named pipe opens like a file, so `OpenOptions::new()
  .read(true).write(true).open(r"\\.\pipe\name")` is `CreateFileW` and the result is a normal
  `File`; `BufReader::read_line` reads a line. One request at a time does not need a runtime.
  The cost of `async` (a runtime in every program) is paid only where there are many
  connections.
- **`unsafe impl Send for PipeSecurity {}`** is a promise to the compiler, like a C++
  `// thread-safe` comment that is checked by nobody: the type holds a raw pointer, so Rust
  assumes it is not thread-safe; we know the memory it points to is never changed.
- **Win32 out-parameters:** `OpenProcessToken(.., &mut token)` is C's `HANDLE*`; the `windows`
  crate returns `Result<()>` and we map the error with `.map_err(io::Error::other)`. Memory that
  Windows allocates (`LocalAlloc`) is freed with `LocalFree` by hand, since Rust does not know
  about it; the `Drop` of `PipeSecurity` does that.
- **`clap` derive** reads `#[arg(...)]` and `#[command(...)]` attributes on a struct and an enum
  and writes the argument parser: like `System.CommandLine` with attributes, but resolved at
  compile time. `anyhow::Result` is "any error, with a message chain": what `main` returns in a
  program that only wants to print the error and exit with code 1.
- **`if let ... && let ...`** (edition 2024) chains patterns in one `if`, like several `is`
  patterns joined with `&&` in C#.

## Presets and files (M4 step 3a)

- **`include_str!("../presets/Flat.json")`** puts a file's text into the program at compile time,
  as a `&'static str`: like an embedded resource in C#, or `#embed` in C23. The path is
  relative to the source file. A missing file is a compile error, not a run-time one.
- **`#[derive(Serialize)]` next to `Deserialize`**: the same attributes (`rename_all`, `tag`,
  `skip_serializing_if = "Option::is_none"`) steer both directions, so a config written with
  `to_json` is read back by `parse`; a test checks the round trip. `unwrap_or_default()` on the
  `Result` of the write gives an empty string if it ever failed, and the caller parses the text
  again before it writes a file.
- **`#[serde(default)]` on a whole struct** fills every missing field from `Default::default()`:
  `tray.json` from an older or newer build loads, and a broken or missing file is the default.
- **`Result::inspect_err`** runs a closure on the error and passes the `Result` on unchanged:
  here it removes the temporary file when the rename fails, before `?` leaves the function.
- **Atomic write:** `fs::write(temp)` then `fs::rename(temp, path)`; on Windows `rename`
  replaces the target (std uses `MoveFileExW` with replace), so a reader gets the old file or the
  new one. It is the same idea as writing to a temp file and calling `File.Replace` in C#.
- **Error enums with `thiserror`** (`PresetError`) keep each failure a case the caller can
  match (`NotFound`, `Exists`, `Bad(..)`), and `#[from] io::Error` makes `?` convert file
  errors. `preset_failure` is the one place that turns a case into a protocol error code.
- **Sorting with a key:** `sort_by_key(|p| p.name.to_lowercase())` is `OrderBy(p => p.Name
  .ToLower())` in C#; it allocates one string per element, which is fine for a menu.

## The tray: a message loop, a registry value, a build script (M4 step 3b)

- **The Win32 message loop** is the same thing as in C++: a loop that takes messages from the
  thread's queue and gives them to the windows (`PeekMessageW`, `TranslateMessage`,
  `DispatchMessageW`). A crate like `tray-icon` makes a hidden window and a menu on the thread
  that built them, so that thread must run the loop: that is why it is the main thread, and the
  pipe server (`tokio`) has a thread of its own. In C# this is `Application.Run()`.
- **Menu clicks come as events**, not as callbacks that touch our state: the handler only sends
  the item id into an `mpsc` channel and the loop reads it. That avoids sharing `App` between a
  handler (`Fn + Send + Sync`, so it could be called from anywhere) and the loop, with no `Mutex`.
- **`Arc<dyn Fn(..) + Send + Sync>`** is how the crate stores that handler: a reference-counted
  pointer to a closure, `std::shared_ptr<std::function<...>>` in C++.
- **The registry** is `RegCreateKeyExW` and friends. Each call returns a `WIN32_ERROR` that is
  turned into an `io::Result` by one function (`check`); a struct (`Key`) holds the open `HKEY`
  and its `Drop` closes it, like a `using` around a `RegistryKey` in C#. (`Microsoft.Win32`
  does the same for you there.)
- **A build script** (`build.rs`) is a small program Cargo runs before the crate is compiled.
  Ours calls `embed-resource` to compile `tray.rc` with `rc.exe` and link the icon into the
  program, which is why `Icon::from_resource(1, ..)` finds it and Explorer shows it for the
  file. Like a `.rc` file in a Visual Studio project, or `<ApplicationIcon>` in a `.csproj`.
- **`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`** reads: when the
  build has no debug assertions (release), mark the program as a Windows GUI program, so no
  console window appears. Debug builds keep the console, where `eprintln!` shows the log.
- **Returning data instead of acting:** `perform` gives back `Outcome::Open(folder)` and the GUI
  starts Explorer. The logic then has no process to start and tests stay simple, as with a
  C# method that returns a command object for the caller to run.

## Devices and a late-known value: `dyn Trait`, `OnceLock`, RAII guards (M4 step 4)

- **`Arc<dyn DeviceSource>`** is an interface injected into a class. `Service` asks it which
  endpoints exist and which is the default, and never knows if the answer comes from the registry
  (`SystemDevices`), from a list written in a test (`FixedDevices`) or from nothing (`NoDevices`).
  The trait needs `Send + Sync` because the service runs on several threads; `Arc` is the shared
  owner, `shared_ptr<IDeviceSource>` in C++ or the interface reference in C#. Tests get a
  fake with no mocking library.
- **`OnceLock<String>`** is a cell that can be written once, from any thread, and read many times
  with no lock. The APO needs its endpoint ID only after the object exists (`Initialize` comes
  after the constructor), so `Apo` and its `EngineEffect` share an `Arc<EndpointFiles>` and
  `Initialize` fills it. In C++ that is a `std::call_once` flag plus a value; in C#
  a `Lazy<T>` you set from outside does not exist, so you would write a volatile field.
- **`let ... else`** (in `ConfigReloader::load_initial`) is "unpack or leave": if the pattern does not
  match, the `else` block must `return`. It replaces a nested `if let` and keeps the happy path
  flat. **`find_map`** is `FirstOrDefault` and a conversion in one go: the first candidate file
  that exists, already turned into the value we want.
- **RAII guards for foreign handles:** `Key` closes the registry handle in `Drop`, `ComScope`
  calls `CoUninitialize` only if its `CoInitializeEx` succeeded. Same idea as `using` /
  `IDisposable`, but the compiler inserts the call at every exit, including `?` and panics.
- **Returning early with `?` on `Option`:** `Key::open(..)?` inside a closure that returns
  `Option` leaves the closure with `None`. It is how `scan` skips an endpoint that has no
  `DeviceState` or no `FxProperties` without any `if`.
- **`as_chunks::<2>()`** gives the pairs of a byte slice as `&[[u8; 2]]` (and the leftover), the
  checked way to read UTF-16 from registry bytes; clippy asks for it over `chunks_exact(2)`.

## Numeric casts with `as` (M1)

`as` between numeric types never panics. Float to integer **saturates**: `-5.0 as u32` is
`0`, `f64::NAN as u32` is `0`, and too-large values stop at the maximum. In C++ the same
casts are undefined behaviour for out-of-range values; in C# they are unchecked and give
platform-specific results. `SmoothedValue::set_ramp_time` relies on this: a bad sample rate
or time simply means "no smoothing". Integer to float (`n as f32`) rounds.

## No indexing on the audio thread: `get`, `let ... else`, `zip` (M1)

`v[i]` panics when `i` is out of range, and a panic on the audio thread is not allowed. So
`ParametricEq` never indexes with a number it did not check:

- `v.get_mut(i)` returns `Option<&mut T>` (C++: `at()` without the exception; C#: a safe
  `TryGet`). `let Some(band) = self.bands.get_mut(i) else { return; };` unwraps it or leaves
  the function: no nesting, no `unwrap`.
- `frame.iter_mut().zip(self.channels.iter_mut())` walks two sequences in step and stops at
  the shorter one, so there is no index to get wrong.
- `vec![chain; n]` builds `n` copies by calling `Clone` (one filter chain per channel).
- A struct holding `Vec<Vec<Biquad>>` owns everything inside it; dropping the EQ frees it all,
  and `Send` is inferred because every part is `Send`.

## A real program: `lib.rs` + `main.rs`, `serde`, `anyhow`, `Drop` (M1)

- A crate with both `src/lib.rs` and `src/main.rs` is a library **and** an executable.
  `main.rs` is thin (arguments, printing); the logic is in the library so tests can call it.
  Files in `tests/` are separate crates that use only the public API, and
  `env!("CARGO_BIN_EXE_<name>")` gives the path of the built binary to run it for real.
- **`serde`**: `#[derive(Deserialize)]` generates the JSON parser from the type, like C#
  `System.Text.Json` but at compile time and without reflection. `#[serde(tag = "type")]` on
  an enum picks the variant from the `"type"` field; `deny_unknown_fields` turns typos into
  errors; `#[serde(default = "f")]` fills a missing field.
- **Generics with bounds**: `fn process<R: Read, W: Write + Seek>(input: R, output: W)` takes
  any reader and writer: a file in the real tool, an in-memory `Cursor<Vec<u8>>` in tests
  (C++: templates with concepts; C#: `where T : Stream`-style constraints).
- **`Box<dyn Iterator<Item = ...> + '_>`**: one return type for several different iterator
  types, chosen at run time (C#: `IEnumerable<T>`). The `'_` says it borrows from the reader.
- **`anyhow::Result` and `.context("...")`**: for applications, any error type fits in one
  `anyhow::Error`, and `.context` stacks a human sentence on top ("cannot read the preset X:
  caused by: ..."). `main` returning `Result` prints the chain and exits with code 1. Libraries
  that others depend on use their own error enums instead (like `BufferError`).
- **`Drop`**: the destructor. `TempDir` in `tests/cli.rs` deletes its folder when it goes out
  of scope, even if the test panics (C++ RAII; C# `IDisposable` + `using`, but automatic).

## A list of different effects, and math on floats (M1)

- `Vec<Box<dyn Effect>>` holds effects of different types in one list (C++:
  `vector<unique_ptr<IEffect>>`; C#: `List<IEffect>`). A function takes it as a slice,
  `&mut [Box<dyn Effect>]`, and walks it with `for effect in effects.iter_mut()`.
- `fn run(wav: &[u8], effect: impl Effect + 'static)` accepts any value of any type that
  implements `Effect`; `'static` means it holds no borrowed data, which `Box<dyn Effect>`
  needs. `impl Trait` in an argument is shorthand for a generic `<E: Effect + 'static>`.
- `f64` is not `Ord` (NaN has no order), so there is no `.max()` on an iterator of floats.
  Use `.fold(f64::NEG_INFINITY, f64::max)`, and `.filter(|x| x.is_finite())` first.
  That is how `peak_gain_db` finds the highest point of the curve.
- Iterators are lazy and chain: `[0.0, nyquist].into_iter().chain(centres).chain(grid)
  .map(response)` builds no list; each frequency is produced and consumed one at a time.
- Floats have `-0.0`: `-x` of `0.0` is `-0.0`, which prints as "-0.0". `0.0 - x` gives
  `+0.0`. The same holds in C++ and C#.

## Slice patterns (M1)

`if let [left, right, ..] = frame { *left *= l; *right *= r; }` matches a slice by its shape:
"at least two elements; call the first two `left` and `right`, ignore the rest". It binds
mutable references to them, and when the slice is shorter (a mono frame) it simply does not
match, so there is no `frame[1]` that could panic. C++ has nothing like it (structured
bindings need a fixed size); C# 11 has list patterns (`is [var l, var r, ..]`) but they
copy values instead of binding references. This is how `Balance` touches only the first two
channels of a surround frame.

## Config, a compiler and error types (M3)

- **Two passes over the same text.** `Config::parse` first reads only `{ "version": ... }` into
  a tiny `struct VersionOnly` (serde ignores fields a struct does not list, unless
  `deny_unknown_fields`), checks the number, and only then parses the full `Config`. A file from
  a newer version is then reported as "version 2 is not supported" and not as "unknown field".
- **`thiserror`**: `#[derive(Error)]` on an enum writes `impl Display` and `impl Error` from
  the `#[error("...")]` text; `#[from]` also writes `impl From<serde_json::Error>`, which is
  why `?` turns a JSON error into `ConfigError::Invalid` by itself. Same job as the hand-written
  `BufferError`, without the boilerplate. Libraries use their own enum (`thiserror`),
  applications use `anyhow` (C#: a custom exception class vs. a plain `Exception` with a
  message).
- **A value that moves into a `Box<dyn Trait>`**: `Stage::into_effect(self)` takes `self` by
  value, so the `ParametricEq` inside is *moved* into the box, no copy and no clone. The stage
  is gone afterwards; the compiler stops you from using it again (C++: `std::move` into a
  `unique_ptr`, but checked).
- **`matches!(value, Pattern)`** is a one-line `match` that returns `bool`
  (`matches!(band.kind, BandKind::Peaking | BandKind::LowShelf)`); C# 9: `kind is A or B`.
- **`let VersionOnly { version } = ...;`** destructures a struct into variables right in the
  `let`. The `match (merged.last_mut(), stage)` in `merge_preamps` matches **two values at
  once** as a tuple and reaches into the last list item through a mutable reference
  (`Some(Stage::Preamp(total)) => *total += gain_db`), which in C# would be a cast plus a null
  check.
- **`impl Config { ... }` in another file.** An inherent `impl` block may sit in any module of
  the same crate, so `config.rs` holds the data and `compile.rs` adds `Config::compile`
  (C#: a `partial class`, loosely).

## Handing objects between threads: `rtrb`, `take`, `replace` (M3)

- **A lock-free queue of whole objects.** `RingBuffer::new(8)` gives a `(Producer<Graph>,
  Consumer<Graph>)` pair. `push(graph)` *moves* the graph into the queue (no copy of the audio
  chain, just its few fields), `pop()` moves it out on the other side. The type system makes
  the hand-over safe: after `push` the sender no longer owns the graph and cannot touch it
  (C++: `std::move` into a queue, but a use-after-move is a compile error here; C#: a
  `ConcurrentQueue` where the sender simply must not keep a reference). A `Graph` can cross
  threads because it is `Send`, which holds since every `Box<dyn Effect>` in it is `Send`.
- **Who frees it matters.** A value is dropped (its destructor runs, its memory is freed) where
  its last owner goes out of scope. So the audio thread never drops an old graph: it pushes it
  into a second queue, and `GraphSender::collect_retired` drops it on the control thread. A test
  checks the thread id inside a `Drop` impl. `std::mem::forget(x)` skips the destructor (a leak,
  but safe); it is the fallback that is never expected to run.
- **`Option::take` and `replace`.** `self.fade.take()` moves the value out of an `Option` field
  and leaves `None` behind, `self.current.replace(new)` puts `new` in and returns the old
  value. Rust does not let you move out of a field of `&mut self` and leave it empty, so these
  are the way to "steal" a field (C++: `std::exchange`; C#: read the field and set it to
  `null`).
- **Disjoint field borrows.** In `process_piece` the method holds `&mut self.dry` and
  `&mut self.fade` at the same time; Rust allows it because they are different fields, but not
  if one of the borrows came from a `&mut self` *method* call. That is why helper functions like
  `run(graph, samples, channels)` and `mix(...)` are free functions and not methods.
- **`let ... else`** (`let Some(x) = y else { return };`) leaves the function early when the
  pattern does not match; it is the audio-thread replacement for `unwrap`.
- **NaN and comparisons.** `!(x <= limit)` is true for NaN, which is why it was written that
  way, but clippy dislikes it; `x.is_finite() && x.abs() <= limit` says the same in words.

## A background thread inside a DLL (M3)

- **`thread::Builder::new().name(..).spawn(move || { .. })`** starts a thread; `move` gives the
  closure ownership of what it uses (the file reloader and the queue end), so nothing is shared
  and no lock is needed. It returns `io::Result<JoinHandle>` because the OS can refuse
  (C#: `new Thread(..).Start()`, but you see the failure; C++: `std::thread` throws).
- **A channel as sleep and stop signal.** `wake.recv_timeout(500 ms)` returns `Err(Timeout)`
  after the time (look at the file) or `Err(Disconnected)` the moment the other end is
  dropped (stop). The owner just drops the `Sender`; no flag and no `Sleep` that cannot be
  interrupted (C#: `CancellationToken.WaitHandle.WaitOne(timeout)`).
- **`Drop` that joins the thread.** `impl Drop for Watcher` drops the sender and then
  `join()`s, so the thread is gone before the APO (and the DLL it lives in) can go; a thread
  running code of an unloaded DLL would crash `audiodg.exe`. The same destructor runs when a
  test fails, which keeps the tests from leaking threads. `Option::take()` is how `drop` moves
  the sender and the handle out of `&mut self`.
- **`OnceLock<PathBuf>`** is a value that is set at most once, from any thread, and then read
  freely (C#: `Lazy<T>`; C++: `std::call_once` plus a static). `use_config_file` sets it,
  `config_path` reads it, and the second `set` simply fails.
- **`asm!`** is inline assembly (`stmxcsr [ptr]`), always inside `unsafe`; the options
  `nostack, preserves_flags` promise what the instruction does not touch. It is the stable way
  to reach a register the language has no name for; elsewhere the same function is compiled out
  with `#[cfg(target_arch = "x86_64")]`.
- **`if let ... && condition`** (let chains, edition 2024) joins a pattern match and a test in one
  `if`, which is what clippy asks for instead of two nested ones.

## Benchmarks (M1)

- A file in `benches/` is a program of its own. `[[bench]] name = "effects"` with
  `harness = false` in `Cargo.toml` tells Cargo that the file brings its own `main` (the one
  `criterion_main!` generates) instead of the built-in test runner. `cargo bench` builds it
  with optimisations; `cargo test` and `cargo build` leave it alone, `cargo clippy
  --all-targets` still checks it.
- `criterion` (C#: BenchmarkDotNet; C++: Google Benchmark) runs the code thousands of times
  and reports a time with a confidence range. `iter_batched_ref(setup, routine, ...)` runs the
  setup outside the timing and hands the routine a `&mut` to what it made, here a fresh copy
  of the audio block.
- `std::hint::black_box(x)` hides a value from the optimiser, so it cannot delete the work
  because the result is never used (same idea as `benchmark::DoNotOptimize` in C++).
- `#![allow(clippy::unwrap_used)]` at the top of the file switches a lint off for that file
  only; here because a benchmark may `unwrap`, the audio thread may not.

## A clock you pass in, `Mutex<Option<T>>`, `is_none_or` (M4 step 5)

- **The clock is an argument.** `Machine::tick(now: Instant, ...)` never calls `Instant::now()`;
  the tests pass `t0 + RETURN_DELAY` and the 3 s are not waited for. In C++ it is a `Clock&` you
  inject, in C# an `ITimeProvider` or `TimeProvider`; in Rust a plain parameter is often enough.
  `Instant` is a monotonic point, `Duration` the difference, and `instant + duration` works.
- **`Mutex<Option<Machine>>`** is a value built at the first use: `guard.get_or_insert_with(||
  Machine::resume(...))` fills the `None` once and gives a `&mut` to what is inside. The lock is
  needed because `App::tick` takes `&self` (the same `App` is shared); in C++ it is a
  `std::mutex` next to a `std::optional`, in C# a `lock` around a nullable field. The guard
  unlocks when it goes out of scope, so there is no `unlock()` to forget.
- **`Option::is_none_or(|x| ...)`** says "no value, or the value passes the test": a rule with
  no `device` applies everywhere, one with a `device` only there. C# would write
  `device is null || Matches(device)`.
- **Borrow checker, one more time:** looping over `wanted.keys().chain(self.live.keys())` kept
  `self.live` borrowed while the body changed it. The fix is to copy the keys first
  (`.cloned().collect()` into a `BTreeSet<String>`): in C++ it is the "iterator invalidated by
  insert" bug, which Rust refuses to compile instead of crashing.

## Callbacks you pass down, keys of a map, `_name` (M4 step 6)

- **`&dyn Fn(&str)`** is a callback that only reads what it captured: `Shortcuts::register(app,
  &say)` gets "something that says a text" and does not know it is a balloon. `Fn` can be called
  many times and does not change its captures (`FnMut` may, `FnOnce` is called once). In C++ it is
  a `const std::function<void(std::string_view)>&`, in C# an `Action<string>`. `&dyn` because a
  closure has a type of its own that cannot be named.
- **`HashMap<u32, Bound>`:** Windows tells us a shortcut was pressed by a number, and `bound.get(&id)`
  gives the entry or `None`; a pressed key we did not register is skipped with `let Some(..) else
  { continue }`, with no exception and no `null` to forget to check.
- **`_manager: Option<GlobalHotKeyManager>`:** the manager gives the keys back when it is dropped, so
  the struct must keep it alive even though nobody reads it. A name that starts with `_` tells the
  compiler "unused on purpose"; it is a field that exists for its destructor, like a `lock_guard`
  kept in a member in C++ or an `IDisposable` held by a field in C#.
- **`.find(|&id| send(...))` over a range** (`1..=8`) tries ids in order and stops at the first that
  works: `std::find_if` over `std::views::iota` in C++, `Enumerable.Range(1, 8).FirstOrDefault(...)`
  in C#.

## A machine behind a trait, `impl Trait` arguments, struct update (M5 step 2)

- **`fn observe(system: &impl System, ..)`** is a generic function written short: the compiler makes
  one copy per concrete type (`FakeSystem` in tests, the real one later), like a C++ template
  constrained by a concept, with no virtual call. M4 used `Arc<dyn DeviceSource>` (a runtime
  interface, one copy of the code) because the object lived in a struct for a long time; here the
  machine is only passed down for one call, so `impl` is the lighter choice. `&impl System` reads
  only (a `const&`), `&mut impl System` may also write; the compiler guarantees that nobody reads
  the fake while a write is going on. In C# it would be a generic method `Observe<T>(T s) where
  T : ISystem`.
- **`Option` for "this value may not be there":** `SlotValues { clsid: Option<String>, .. }` says
  "no class ID in the slot" without a magic empty string or a `null`. The same type describes what
  Windows holds now, what we want and the original we saved, so `write_slot` with a `None` removes a
  value. Helpers: `is_some_and(|x| ..)` (true only if there is a value and it passes),
  `then_some(x)` (turns a `bool` into `Some(x)` or `None`), `unwrap_or_default()` (the type's
  default, here an empty `SlotValues`, without a panic).
- **`#[derive(Default)]` and `..Default::default()`:** a struct whose fields all have defaults gets
  a default for free, and `AddOptions { replace: true, ..AddOptions::default() }` means "this
  one field, the rest as usual" (C# object initialisers have nothing like it; C++ designated
  initialisers come closest).
- **`thiserror`, again, with `#[from]` and `#[error(transparent)]`:** `AddError::System(#[from]
  SystemError)` lets `?` turn a `SystemError` into an `AddError` by itself, and `transparent`
  shows the inner message unchanged. The result is a closed list of failures the CLI can `match`
  on, instead of exception types that are discovered when they are thrown.
- **Borrowing two fields of `self` at once:** in `Plan::limit` the loop holds `&mut self.devices`
  while `self.actions.retain(..)` runs. Rust allows it because the two fields are separate
  places; it would refuse the same thing through two method calls on `self`. That is why
  `limit` works on the fields directly.
- **`matches!(a, Action::SetSlot { id, .. } if *id == report.id)`** is a `match` that only
  answers true or false, with a guard (`if`): `std::holds_alternative` plus a check on the content
  in C++, an `is` pattern with `when` in C#.
- **`#![cfg_attr(test, allow(clippy::unwrap_used))]`** turns a lint off only while compiling the
  tests; the workspace asks for no `unwrap` in real code (D-03), but a test that panics is how it
  fails, so there it is fine.

## A real machine behind the trait, a closure that cleans up (M5 step 3)

- **One `impl` for the real thing, the root as a parameter:** `WindowsSystem::under(root, prefix,
  layout)` takes the registry root as an argument, so the production code passes `HKEY_LOCAL_MACHINE`
  and an empty prefix, and the tests pass `HKEY_CURRENT_USER` and a scratch key. The same code runs
  in both, which is the dependency injection you would do with a constructor argument in C#, but
  here it needs no mocking library and no interface for the registry itself.
- **`#[cfg(windows)]` on a module:** the line before `pub mod winsys;` removes the whole module
  on other systems, so the pure parts of the crate still compile and test anywhere. `#[cfg(test)]`
  is the same mechanism with "tests only"; C++ `#ifdef _WIN32`, but checked by the compiler as
  part of the language.
- **`while_stopped(|| { .. })`:** a function that takes a closure, runs it between "stop audio" and
  "start audio", and starts audio whatever the closure returned. It is `try { } finally { }`
  written as a function; the closure borrows `&mut system` from the caller for the call and gives
  it back, which a C++ lambda capturing by reference does too but without the compiler checking
  that nobody else touches it meanwhile.
- **`FnOnce` and `FnMut` in a signature:** `work: impl FnOnce() -> Result<T>` says "I call it once"
  and so it may move things out of what it captured; `wait_until` takes `impl FnMut() -> Result<bool>`
  because it calls the check many times and the check may change its own state.
- **`anyhow::Result` and `Context`:** in the binary every error is converted into one type that can
  carry a chain of messages. `.context("cannot copy the DLL")?` adds "what I was doing" on top of
  the original cause, and `{error:#}` prints the whole chain on one line; the library keeps its
  precise `thiserror` types (`AddError`), the binary does not need to match on them.
- **`clap` derive:** a struct with `#[derive(Parser)]` and an `enum` with `#[derive(Subcommand)]`
  become the command line, with `--help` and the checking of arguments written for you;
  `#[arg(long)] replace: bool` is `--replace`. `#[derive(ValueEnum)]` does the same for a fixed set
  of words (`efx`, `mfx`, `sfx`). It is `System.CommandLine` with the model as the only source.
- **`let ... else`, `?` on `Option` and `filter`:** `clsid.filter(|text| !text.trim().is_empty())`
  keeps the value only if the test passes, so an empty string in the registry becomes "no value"
  in one step.

## A Windows service and the small `unsafe` core (M5 step 4)

- **`unsafe` kept to one file:** `watcher.rs` is the only place that touches kernel objects: it makes
  an event, asks for a registry notification and waits. Everything it knows is given back as a
  `Wake` (`Stop`, `Registry`, `Timeout`), a plain enum, so the loop above it is safe code and the
  `unsafe` has one job per block, each with a `SAFETY:` comment saying why the call is sound. It
  is the same split as `com.rs` in the APO: the dangerous part is thin and tested alone (here
  against the real registry, in a scratch key).
- **A handle that cleans itself:** `Event` holds a `HANDLE` and calls `CloseHandle` in `Drop`, so every
  exit, including `?` and a panic, closes it. It is `std::unique_ptr` with a custom deleter in C++
  and `SafeHandle` in C#. `unsafe impl Send for Event {}` is the promise to the compiler that the
  handle may be used from another thread (the service control handler sets the stop event from a
  thread of its own); the compiler cannot know that about a raw pointer, so we say it.
- **`Arc<Event>` for a callback:** `service_control_handler::register(name, move |control| ..)` takes a
  closure that outlives the function, so it needs its own owner of the event: `Arc::clone` gives
  the closure one and the loop keeps the other, like a `shared_ptr` captured by value.
- **A macro that writes the C entry point:** `define_windows_service!(ffi_service_main, service_main)`
  generates the `extern "system"` function the service manager calls and hands the arguments to
  our safe `service_main`; the FFI shim is generated, not written by hand.
- **`if let ... && let ...` (let chains, edition 2024):** `else if let Some(watch) = &watch && let Err(e) =
  watch.arm()` unpacks two things in one condition; before 2024 it needed two nested `if let`.
- **A pure `check` returning log lines:** `Checker::check` does not log, it returns `Vec<LogLine>`; the
  loop writes them. The decision "what is worth saying" is therefore tested by reading a vector,
  with no logger to replace.
- **`ctrlc::set_handler(move || ..)`** is a Ctrl+C handler as a closure; it runs on its own thread,
  which is why it only sets the stop event and returns.

## Where an `impl` may live, comparing two states (M5 step 5)

- **The orphan rule:** `impl StatusFile { .. }` must be in the crate that defines `StatusFile`.
  (In C++ you can add a member function only in the class definition, but free functions can be
  anywhere; in C# `partial` only works inside one assembly. Rust is stricter: you cannot add inherent
  methods to a foreign type at all.) So when the tray and the service both needed the type, the
  type and its methods moved to `sfx-ipc`, the crate both already depend on, and what only the
  service needs stayed behind as a free function (`status::build`).
- **`Option` for "the state before":** `InstallWatch` keeps `last: Option<StatusFile>`. `None` is
  the first look, so one `match` separates "start: report what is wrong now" from "later: report
  what changed". In C# this would be a nullable field plus an `if (last == null)`; here the
  compiler makes you handle both cases.
- **`Mutex<InstallWatch>` inside `App`:** `App` is shared by reference between the pipe threads
  and the GUI loop, so the one piece of state that changes (`look` takes `&mut self`) sits in a
  `Mutex`, like `lock (_gate)` in C#, but the data is inside the lock and cannot be touched
  without taking it.
- **A pure function with a passed-in clock:** `look(status, now)` takes the time as an argument,
  so the "stale after 15 minutes" tests just pass bigger numbers; nothing sleeps.

## Matching with iterators, a message through a file (M5 step 6)

- **`..before.clone()` in a struct literal:** `Device { id: new, identity, ..before.clone() }` is
  "a copy of `before` with these two fields changed" (C# `with` on a record). The `..` source must
  be an owned value, hence the `clone()`; without it the fields would be *moved* out of `before`.
- **Chaining two kinds of `&mut` iterators:** `rules.iter_mut().map(|r| &mut r.device)` and the
  same for hotkeys give iterators of `&mut Option<String>`, which `.chain(..)` joins into one loop
  that edits both lists. In C# this would be two loops or a shared interface.
- **`let ... && let ...` chains in `if`:** `if x.is_none() && let Some(s) = map.remove(k) { .. }`
  tests and unpacks in one condition (edition 2024), instead of nested `if let`.
- **Every file has one writer:** the service writes `install.json` and the status file, the tray
  writes `tray.json`. When a fact must cross (the device has a new GUID), it travels as data in the
  writer's file (`moved`) and the other side acts on it in an idempotent way (a second run changes
  nothing). It is the same idea as an event log with a consumer that remembers what it applied.
- **Tests that share a folder name:** two tests that build their temp folder from the same name
  delete each other's files when they run in parallel (cargo runs tests on several threads). Give
  each fixture a unique name.
- **A policy as a small pure type (M5 step 6, `restart.rs`):** `AudioRestart` holds a flag and the
  times of past tries; `poll(now)` returns an `enum Decision` (`Nothing`, `Restart`, `Wait`,
  `Limited`) and the caller does the side effect. The clock is a parameter, so the tests walk through
  minutes without sleeping. In C# it would be a class with an injected `IClock`; here a `u64` is enough.
- **`Vec::retain` and `saturating_sub`:** `tried.retain(|&at| now.saturating_sub(at) < WINDOW)` drops
  the old entries in place (C# `RemoveAll` with the opposite condition); `saturating_sub` stops at 0
  instead of wrapping when the clock goes back, which an unsigned subtraction would otherwise do
  (panic in debug, a huge number in release).
- **`let Some(x) = opt else { return };`:** unpacks or leaves the function in one line, like a C#
  guard clause `if (opt is not { } x) return;`.

## A GUI that owns its state, pinning a pre-1.0 crate (M6 step 1)

- **`Entity<T>` and `Context<T>` (GPUI):** the view (`EqSpike`) is not a global object; GPUI keeps it
  in an `Entity` and hands a `&mut Context<Self>` to `render` and to every event handler. Changing
  a field and calling `cx.notify()` asks for a new frame, like `INotifyPropertyChanged` / `StateHasChanged`
  in C#, but explicit. `cx.listener(|this, event, window, cx| ...)` turns a closure into a handler that
  gets `&mut EqSpike` as `this`; it replaces a C# event handler that captures `this`.
- **`render` is cheap and runs often:** it builds a tree of `div()`s from the current state each frame
  (a description, not widgets that live on, as in WPF or Qt). The `canvas(prepaint, paint)` element is
  the escape hatch where we draw the curve ourselves with `PathBuilder` and `paint_quad`.
- **`move` closures:** `canvas(..., move |...| paint_plot(.., &bands, ..))` takes ownership of the
  `bands` clone made just before it, so the closure can outlive `render` (C++ `[=]` capture by value,
  C# captures by reference, which Rust does not allow here).
- **`"=0.3.0"` in `Cargo.toml`:** an exact version. A normal `"0.3.0"` means "compatible", which for
  `0.x` already allows `0.3.9` but never `0.4`; with `=` not even a patch release comes in, which is
  what we want for a library that may break between releases (D-74), like pinning a NuGet package.
- **`let Some(i) = self.dragging else { return };`** again, here to leave a handler early.

## A lock that guards nothing but an order of events, a hash with `fold` (M6 step 2)

- **`Mutex<()>`:** a mutex that holds no data, only the right to run a block alone (C++ `std::mutex` +
  `lock_guard`, C# `lock (obj)`). In Rust the guard returned by `.lock()` releases it when it goes out
  of scope, so `let _writing = self.config_writes.lock()...;` holds it to the end of the function. The name
  `_writing` (not `_`) matters: a bare `_` would drop the guard at once.
- **`PoisonError::into_inner`:** if a thread panicked while holding a mutex, Rust marks it "poisoned" and
  `lock()` returns an `Err`. Here the lock guards no data, so there is nothing to be left half-done and we
  just take the guard (`unwrap_or_else(PoisonError::into_inner)`) instead of failing every later call.
- **`serde_json::Value` as an opaque payload:** `sfx-ipc` carries the config and the catalogue as `Value`
  (like a C# `JsonElement` or `JObject`) without knowing their types, so it does not depend on
  `sfx-engine`; the two ends that do know the types convert with `from_value` / `to_value`.
- **`fold` for a hash:** `bytes().fold(start, |hash, byte| ...)` carries a running value through the
  bytes, like `Aggregate` in LINQ; `wrapping_mul` is a multiplication that wraps around on overflow instead
  of panicking, which is what FNV needs.

## Reusing a private mapping through a public method (M6 step 3)

- **`pub(crate)` as a bridge:** `Band::to_eq_band` is visible only inside `sfx-engine`; the public
  `Band::response_db` calls it and gives callers only the result (like a C# `internal` method behind a
  `public` one). Outside code never sees `EqBand`, so we can change it freely.
- **A test that compares two implementations:** `the_curve_is_the_gain_the_real_engine_gives` computes
  the same thing twice, by formula and by running a sine through the real graph, and fails if they drift
  apart. The closure `tail` and `flat_map(|n| [x, x])` build an interleaved stereo signal in two lines.
- **`let Node::Eq { bands, .. } = &config.chain[0] else { panic!(..) };`:** pattern-match an enum variant
  in a test and bind its fields, like `if (node is Eq eq)` in C#, but the block after `else` must leave.

## A library and a binary in one crate, a worker thread with channels (M6 step 4)

- **`src/lib.rs` + `src/main.rs`:** one package, two targets, found by name: the library `sfx_ui` (testable
  with no window) and the program `sfx-ui` that uses it as `use sfx_ui::...` (a C# class library plus a
  small exe that references it). Integration tests in `tests/` link against the library the same way.
- **`mpsc::channel` and a worker:** `Sender` / `Receiver` are a thread-safe queue (C# `Channel<T>` or a
  `BlockingCollection`). The window keeps the `Sender` of commands and the `Receiver` of events; the worker
  thread owns the other ends. When a `Sender` is dropped the `Receiver` learns it (`Disconnected`), which is
  how the worker stops if the window vanishes.
- **`Drop` to clean up a thread:** `impl Drop for Link` sends `Stop` and `join`s the thread, like a C#
  `IDisposable` but called by the compiler at the end of scope, so a test cannot forget to stop it.
- **`impl Fn() + Send + Sync + 'static`:** the `wake` callback crosses to another thread, so it must be
  `Send` (movable there) and `Sync` (callable from there) and own what it uses (`'static`); `Arc<dyn Fn()>`
  shares one such closure (a C# `Action` captured by a thread).
- **`and_then(&mut pick)`:** a closure that changes its captured state is `FnMut`; passing `&mut pick` lends
  it to one call without giving it away, so the loop can call it again.

## Building a window out of functions that return elements (M6 step 5)

- **`impl IntoElement`:** a method returns "something that can become an element" without naming its long
  type, like a C# method returning `IEnumerable<T>` or `var` for a lambda. Each piece of the window
  (`header`, `rail`, `effect_row`) is such a method, built with chained calls: `div().flex().gap(px(8.0))...`,
  a fluent builder; every call takes `self` and gives it back, so the whole chain is one expression.
- **`.when(condition, |d| d.child(..))`:** adds a piece only if the condition holds, in the middle of a
  chain (a conditional `if` in a C# builder). `.children(option)` takes an `Option`: `None` adds nothing.
- **Event handlers that touch the view:** `cx.listener(|this, event, window, cx| { ... })` makes a handler
  that gets `&mut` access to the view (`this`), like a lambda capturing `this` in C#, but the borrow checker
  makes sure nothing else uses the view at the same time. `Self::on(cx, move |this, _, _| ..)` in our code
  wraps it so that every click also asks for a new frame (`cx.notify()`), the way `INotifyPropertyChanged`
  would.
- **`move` closures in a loop:** each row clones what it needs (`let id = kind.kind.clone();`) before
  `move |..|`, so every closure owns its own copy; a C# closure captures the variable and shares it, which is
  the classic loop bug that Rust makes impossible.
- **A timer that updates the window:** `cx.spawn_in(window, async move |this, cx| loop { timer.await;
  this.update_in(cx, ..) })` is an async task tied to the window; `this` is a weak handle, and when the
  window is closed `update_in` returns an error and the loop ends (a C# `async` loop with a
  `CancellationToken`, but cancelled by the object going away).
- **`Entity<T>`:** a shared, reference-counted handle to a view or a state kept by the framework
  (`Entity<InputState>` is a text box), read with `.read(cx)` and changed with `.update(cx, |s, cx| ..)`.

## Rings, flags and a transform between threads (M6 step 7)

- **A lock-free ring (`rtrb`):** `rtrb::RingBuffer::new(n)` gives a `Producer` and a `Consumer`, one for each
  thread, like a C++ SPSC queue. `push` on a full ring returns an error instead of blocking or allocating, so
  the audio thread just drops the sample (`let _ = producer.push(x)`); the control thread drains it.
- **`Arc<AtomicBool>` as a switch:** an `AtomicBool` is a `std::atomic<bool>`; `Arc` shares one between the
  two ends (`shared_ptr`). `load(Ordering::Relaxed)` is enough when nothing else depends on seeing it at that
  exact moment, here "copy samples or not".
- **Floats in atomics:** shared memory holds `AtomicU32`; an `f32` is stored with `to_bits()` and read with
  `f32::from_bits()` (C++ `memcpy` or `bit_cast`), so a reader never sees half a number.
- **A circular history:** a fixed `Vec<f32>` plus a write position; `copy_windows` copies "oldest first" in two
  slices (`copy_from_slice`), so the FFT sees the last 4096 samples in order without shifting memory.
- **An in-place FFT:** the transform works on two buffers (`re`, `im`) made once in `new` and overwritten on every
  run (no allocation per run); the plan (window, twiddle factors, band edges) is computed in `new`, the way a C#
  class builds its tables in the constructor.
- **A clock you pass in again:** `tick(now: Instant)` and `Spectrum::update(.., now)` take the time as an
  argument, so a test moves it forward by hand instead of sleeping.

## Swapping values, actions and focus (M6 step 8)

- **`std::mem::swap(&mut a, &mut b)`:** exchanges two values in place without copying or cloning, like
  `std::swap` in C++ (C# has no direct equivalent: you would write a temporary). `Chain::swap_config` uses
  it to trade the chain being edited for the other A/B variant, so nothing is cloned on a switch.
- **`Option::take()`:** `self.compare.take()` gives the value out and leaves `None` behind, in one step. It
  is how "end A/B and tell me if it was on" is one expression: `if self.compare.take().is_some() { .. }`.
  `std::mem::take(&mut flag)` does the same for a `bool` (leaves `false`).
- **Actions:** `gpui::actions!(sfx, [UseA, UseB])` declares empty types that name a command, and
  `KeyBinding::new("ctrl-1", UseA, None)` ties a key to one (a WPF `RoutedCommand` with a `KeyGesture`).
  A view reacts with `.on_action(cx.listener(|this, _: &UseA, _, cx| ..))`; the `_: &UseA` in the closure
  parameter is a pattern that names the type and ignores the value.
- **Focus decides who hears an action:** an action travels from the focused element up through its parents,
  so a view that holds no focus never gets it. The root keeps a `FocusHandle` (`.track_focus(&handle)`,
  `window.focus(&handle, cx)`), and a click anywhere focuses it again.
- **`let mut closure`:** a closure that itself needs `&mut` access to something (here `cx`) is `FnMut`, and
  calling it twice needs `let mut name = |..| ..`.

## Timing with `Instant`, arrays of atomics, `unzip` (M6 step 9)

- **`Instant::now()` and `elapsed()`:** a monotonic clock (C++ `steady_clock`, C# `Stopwatch`). On
  Windows it reads the performance counter, the same one the APO uses; `elapsed().as_nanos()` is a
  `u128`, so it goes through `u64::try_from(..).unwrap_or(u64::MAX)` instead of a silent cast.
- **`bool::then`:** `timed.then(Instant::now)` is `Some(now)` when `timed` is true and `None` otherwise,
  a one-line `timed ? Some(now) : None`.
- **An array of atomics:** `[AtomicU32; 16]` cannot be written as `[AtomicU32::new(0); 16]` because
  atomics are not `Copy`; `std::array::from_fn(|_| AtomicU32::new(0))` builds each one. Many threads then
  share it through an `Arc` and call `fetch_add` / `swap` / `fetch_max` with no lock (C++ `std::atomic`
  members of a shared struct).
- **`swap(0)` to take a count:** reads the counter and zeroes it in one atomic step, so the control thread
  gets "what happened since last time" and the audio thread never waits.
- **`unzip`:** turns an iterator of pairs into two collections at once
  (`let (stages, nodes): (Vec<_>, Vec<_>) = pairs.unzip();`), the opposite of `zip`; C# has no one-call
  version (two `Select`s).
- **A default method on a trait as a hook:** `fn on_fault(&mut self) {}` in `Effect` does nothing unless
  an effect overrides it, like a C# default interface method or a virtual with an empty body; the
  `Processor` calls it inside `catch_unwind` so that the hook itself cannot take the audio down.

## Stacks of copies, `#[default]`, `mem::take` (M6 step 10)

- **`VecDeque`:** a ring-buffer deque (C++ `std::deque`, C# has no exact twin: `LinkedList` or a
  `List` with `RemoveAt(0)`). The history pushes at the back and drops the oldest from the front with
  `pop_front()` when it is full; undo takes from the back with `pop_back()`.
- **Undo by copies:** a step stores a whole clone of the `Config` (`.clone()` is a deep copy, as
  `ICloneable` / a C++ copy constructor would be). Going back is then one `mem::swap`, no inverse code per
  kind of edit. `Config` derives `PartialEq`, so "did the gesture change anything" is one `==`.
- **`#[derive(Default)]` on an enum with `#[default]`:** the variant marked is what `Default::default()`
  gives (`OnLoad::Reset`). C# `default(MyEnum)` is always the value 0; here you choose it.
- **`std::mem::take(&mut self.field)`:** replaces the field with its `Default` and gives you the old
  value in one step; it is how the window reads "what the next load means" and puts back "reset" so
  that it counts only once (like `var x = field; field = default;`).
- **`impl Into<String>` as a parameter:** `record(.., label: impl Into<String>, ..)` takes a `&str` or a
  `String` and converts once inside; the caller writes `"moved a band"` or `format!(..)` with no
  `.to_string()`. C# would have two overloads, or take `string` and let the literal be one.
- **A tuple in an `Option`:** `Option<(Mark, &'static str)>` is "nothing yet, or a pair"; `take()` gives
  the pair out and leaves `None`, which is how the end of a drag closes the step it opened.
- **Key contexts (GPUI, not Rust):** a binding can carry a condition such as `SfxWindow && !Input`; the
  window's root names its context and a focused text field adds `Input`, so the same keys mean "undo
  the chain" outside a field and "undo the text" inside it.

## Replacing the allocator in a test: `GlobalAlloc`, `thread_local!` (D-88)

- `#[global_allocator] static A: Counting = Counting;` replaces `malloc`/`free` for the whole
  binary, like overriding the global `operator new` / `delete` in C++. Each file in `tests/` is its
  own binary, so only the tests that declare it are affected.
- `GlobalAlloc` is an `unsafe trait`: the compiler cannot check what an allocator promises, so
  the `impl` is marked `unsafe` and we only forward to `System`.
- `thread_local!` with `const { ... }` is C++ `thread_local` / C# `[ThreadStatic]`. The constant
  initialiser matters here: reading it must not allocate, or the allocator would call itself.
- `mod alloc_counter;` in two test files compiles the same source into both, roughly a shared
  `.cpp` added to two projects. It sits in a folder so Cargo does not take it for a test of its own.

## Common surprises

- Variables are immutable by default: `let mut x`.
- No implicit numeric conversion: `x as f32`.
- Integer overflow panics in debug builds, wraps in release.
- Strings: `String` (owned, like `std::string`) vs `&str` (borrowed view, like `std::string_view`).
- Macros end in `!`: `println!`, `vec!`, `assert_eq!`.
- The last expression in a block, without `;`, is its value (no `return` needed).
