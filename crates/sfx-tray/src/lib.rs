//! The tray service (M4). Steps 2 and 3a: the pipe server, the commands it answers and the
//! presets; the icon and the menu come in step 3b.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod files;
pub mod presets;
pub mod security;
pub mod server;
pub mod service;
pub mod state;
