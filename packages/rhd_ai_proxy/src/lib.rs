//! OpenAI-compatible reverse proxy that injects per-model `extraBody` fields into
//! completion requests and pipes streaming responses back to the client.

pub mod config;
pub mod logging;
pub mod proxy;
pub mod rate_limit;
pub mod timing;
pub mod transform;
