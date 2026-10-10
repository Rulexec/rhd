//! Shared, dependency-free parser for RHD slash-commands.
//!
//! Single source of truth for the slash-command grammar, consumed by BOTH
//! the commands plugin (`rhd_plugin_commands` re-exports this crate as its
//! `parser` module) and the frontend autocomplete (this crate compiled to
//! WASM via the `wasm` cargo feature — see the README for the regeneration
//! rule that keeps the committed artifact in sync).
//!
//! - [`parser`] extracts the leading run of `/name` command invocations from
//!   a message (the plugin's executor runs on top of it).
//! - [`partial`] finds the slash token under the caret for autocomplete
//!   triggering, built on `parser::parse` so there is no second grammar.

pub mod parser;
pub mod partial;

#[cfg(feature = "wasm")]
pub mod wasm;
