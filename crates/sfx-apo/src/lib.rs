//! The Audio Processing Object (APO): the DLL that `audiodg.exe` loads.
//!
//! - `processor`: safe logic (format check, effect, panic to bypass), tested without Windows.
//! - `com`: the COM interfaces Windows calls; the only place with real `unsafe`.
//! - `dll`: the exported entry points (`DllGetClassObject`, `DllCanUnloadNow`).
//! - `log`: debugger output for lifecycle events.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
// MSVC says the two exported entry points "should be PRIVATE" (LNK4104). They are meant for
// GetProcAddress, not for an import library, so the warning is only noise.
#![allow(linker_messages)]

mod aggregate;
pub mod com;
pub mod dll;
mod log;
pub mod processor;
