//! The audio engine: the `Effect` trait, the effect graph and its configuration.
//!
//! Like `sfx-dsp`, it is independent of the APO host so it can run in tests,
//! in an offline WAV tool, or later in a virtual-device host. Filled in from M1 onwards.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod buffer;
mod compile;
mod config;
mod effect;
mod effects;
mod graph;
mod runner;
mod stream;

pub use buffer::{AudioBuffer, BufferError};
pub use compile::Compiled;
pub use config::{Band, CONFIG_VERSION, Config, ConfigError, Headroom, Node};
pub use effect::{Effect, ParamInfo};
pub use effects::{Balance, BandKind, EqBand, ParametricEq, Preamp};
pub use graph::Graph;
pub use runner::{GraphSender, Runner, RunnerStats};
pub use stream::StreamConfig;
