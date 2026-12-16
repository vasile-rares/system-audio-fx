//! The interface's logic, without any window: the chain being edited, the plot's geometry and
//! the thread that talks to the tray. The GPUI view in `main.rs` only draws it (D-75).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod catalog;
pub mod chain;
pub mod compare;
pub mod cost;
pub mod engine;
pub mod fmt;
pub mod history;
pub mod link;
pub mod meter;
pub mod plot;
pub mod spectrum;
