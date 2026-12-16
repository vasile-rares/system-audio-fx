//! Platform-independent DSP building blocks.
//!
//! This crate knows nothing about Windows, COM or the APO host (design principle 5),
//! so it can be tested anywhere. Filled in during milestone M1 (see `docs/ROADMAP.md`).

mod biquad;
mod smoothing;
pub mod spectrum;

pub use biquad::{Biquad, Coefficients, FilterKind};
pub use smoothing::SmoothedValue;
