//! The tray service (M4): the pipe server and its commands (steps 2, 3a), and the icon with
//! its menu (step 3b).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod app;
pub mod apprules;
pub mod autostart;
pub mod devices;
pub mod files;
pub mod gui;
pub mod hotkeys;
pub mod installwatch;
pub mod instance;
pub mod log;
pub mod menu;
pub mod notify;
pub mod presets;
pub mod security;
pub mod server;
pub mod service;
pub mod sessions;
pub mod state;
