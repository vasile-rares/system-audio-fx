//! The tray service (M4). Step 2: the pipe server and the commands it answers; the icon and
//! the menu come in step 3.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod security;
pub mod server;
pub mod service;
