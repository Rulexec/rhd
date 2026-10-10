//! wasm-bindgen surface for the frontend autocomplete adapter.
//!
//! Enabled only with the `wasm` cargo feature (the native/plugin build never
//! enables it). Exports [`active_token`] under its snake_case Rust name
//! (wasm-bindgen 0.2.125+ no longer camelCases exports) and its result type
//! with `start`/`end`/`query` getters; see `partial.rs` for the semantics
//! and the code-point index contract — JS callers must convert their UTF-16
//! selection indices before calling.

use std::collections::HashSet;

use wasm_bindgen::prelude::*;

use crate::partial::{self, ActiveToken};

/// JS-facing mirror of [`partial::ActiveToken`].
///
/// `start`/`end` are char (code point) indices into the input text; `end`
/// is one past the `[A-Za-z0-9_]` run and may extend past the caret.
#[wasm_bindgen]
pub struct ActiveTokenJs {
    start: usize,
    end: usize,
    query: String,
}

#[wasm_bindgen]
impl ActiveTokenJs {
    /// Char (code point) index of the token's `/`.
    #[wasm_bindgen(getter)]
    pub fn start(&self) -> usize {
        self.start
    }

    /// Char index one past the token's word run (may extend past the caret).
    #[wasm_bindgen(getter)]
    pub fn end(&self) -> usize {
        self.end
    }

    /// The typed span between the `/` and the caret.
    #[wasm_bindgen(getter)]
    pub fn query(&self) -> String {
        self.query.clone()
    }
}

/// JS binding for [`partial::active_token`] (JS name: `active_token`).
///
/// `caret` is a char (code point) index into `text`; returns `undefined`
/// for dead positions. The typed token is never checked against `names` —
/// it is what the user is completing.
#[wasm_bindgen]
pub fn active_token(text: String, caret: usize, names: Vec<String>) -> Option<ActiveTokenJs> {
    let registry: HashSet<String> = names.into_iter().collect();
    partial::active_token(&text, caret, &registry).map(
        |ActiveToken { start, end, query }| ActiveTokenJs { start, end, query },
    )
}
