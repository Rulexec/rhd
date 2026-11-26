//! OpenAI-compatible reverse proxy that injects per-model `extraBody` fields into
//! completion requests and pipes streaming responses back to the client. An optional
//! Decisions endpoint ([`proxy`]) answers Decisions-shaped requests from a prioritized
//! list of providers.

pub mod config;
pub mod logging;
pub mod proxy;
pub mod rate_limit;
pub mod timing;
pub mod transform;
