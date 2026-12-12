//! The Audio Processing Object (APO): the DLL that `audiodg.exe` loads.
//!
//! `processor` holds everything that can be written without `unsafe` and tested without
//! Windows. The COM glue and the DLL exports (`com`, `dll`) come in the next M2 steps.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod processor;
