//! Shared memory between the APO engine (in `audiodg.exe`) and the tray service (D-46, D-47).
//!
//! - `layout`: the `#[repr(C)]` block both sides agree on, made only of atomics so that either
//!   side can read and write it through `&` while the other does the same.
//! - `mapping`: opens the file `run\<endpoint>.bin` and maps it into memory.
//!
//! - `protocol`: the JSON lines spoken on the pipe `\\.\pipe\system-audio-fx` (D-48, D-55).
//! - `client`: a blocking pipe client, used by `sfx-ctl` and by the tests.
//! - `paths`: where the files and the pipe live.
//! - `files`: atomic file writes, shared by the tray and the install service.
//! - `own_config`: the config file every managed device owns (D-87).
//! - `install_status`: the status file the install service writes and the tray reads.
//! - `log`: a log file with levels and rotation, shared by the same two.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod client;
pub mod files;
pub mod install_status;
pub mod layout;
pub mod log;
mod mapping;
pub mod own_config;
pub mod paths;
pub mod protocol;

pub use mapping::{IpcError, SharedFile};
