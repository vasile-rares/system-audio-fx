//! The audio engine: the `Effect` trait, the effect graph and its configuration.
//!
//! Like `sfx-dsp`, it is independent of the APO host so it can run in tests,
//! in an offline WAV tool, or later in a virtual-device host. Filled in from M1 onwards.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod buffer;
mod catalog;
mod compile;
mod config;
mod control;
mod cost;
mod effect;
mod effects;
mod graph;
mod runner;
mod spectrum;
mod stream;

pub use buffer::{AudioBuffer, BufferError};
pub use catalog::{BandType, EffectType, ParamSpec, effect_types};
pub use compile::Compiled;
pub use config::{Band, CONFIG_FORMAT, CONFIG_VERSION, Config, ConfigError, Headroom, Node};
pub use control::{Controller, Update};
pub use cost::{CostReader, CostSample, CostWriter, MAX_STAGES, StageCost, cost_tap};
pub use effect::{Change, Effect, ParamChange, ParamInfo};
pub use effects::{Balance, BandKind, EqBand, ParametricEq, Preamp};
pub use graph::Graph;
pub use runner::{GraphSender, Levels, METERED_CHANNELS, Runner, RunnerStats};
pub use spectrum::{TapReader, TapWriter, spectrum_tap};
pub use stream::StreamConfig;
