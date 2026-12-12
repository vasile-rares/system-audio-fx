//! Platform-independent DSP building blocks.
//!
//! This crate knows nothing about Windows, COM or the APO host (design principle 5),
//! so it can be tested anywhere. Filled in during milestone M1 (see `docs/ROADMAP.md`).

mod biquad;

pub use biquad::{Biquad, Coefficients, FilterKind};
