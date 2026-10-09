//! RHD CLI library.
//!
//! Exposes the CLI definition and command implementations as a library so
//! integration tests can drive them directly (see
//! `tests/start_fail_fast_test.rs`); the `rhd` binary is a thin wrapper.

pub mod cli;
pub mod commands;
