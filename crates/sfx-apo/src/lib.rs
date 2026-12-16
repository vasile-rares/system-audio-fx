//! The Audio Processing Object (APO): the DLL that `audiodg.exe` loads.
//!
//! - `processor`: safe logic (format check, effect, panic to bypass), tested without Windows.
//! - `engine`: the config file, the thread that watches it and the `Runner` (D-35, D-38).
//! - `com`: the COM interfaces Windows calls; the only place with real `unsafe`.
//! - `dll`: the exported entry points (`DllGetClassObject`, `DllCanUnloadNow`).
//! - `endpoint`: spike of M4 step 4: logs what `Initialize` receives, to find the endpoint ID.
//! - `live`: the shared-memory file with the tray: status out, live values in (D-46, D-47).
//! - `fpu`: flush-to-zero for denormals around each block (a tiny `unsafe` function).
//! - `timing`: how long the blocks take, summarised in the log.
//! - `log`: leveled lines to the debugger and to `apo.log`.
//! - `paths`: where the config file and the log live.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
// MSVC says the two exported entry points "should be PRIVATE" (LNK4104). They are meant for
// GetProcAddress, not for an import library, so the warning is only noise.
#![allow(linker_messages)]

mod aggregate;
pub mod com;
mod cost;
pub mod dll;
pub mod endpoint;
pub mod engine;
mod fpu;
mod live;
mod log;
pub mod paths;
pub mod processor;
mod spectrum;
mod timing;
