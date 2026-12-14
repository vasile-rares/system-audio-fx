//! Shared memory between the APO engine (in `audiodg.exe`) and the tray service (D-46, D-47).
//!
//! - `layout`: the `#[repr(C)]` block both sides agree on, made only of atomics so that either
//!   side can read and write it through `&` while the other does the same.
//! - `mapping`: opens the file `run\<endpoint>.bin` and maps it into memory.
//!
//! The pipe protocol joins this crate in M4 step 2.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod layout;
mod mapping;

pub use mapping::{IpcError, SharedFile};
