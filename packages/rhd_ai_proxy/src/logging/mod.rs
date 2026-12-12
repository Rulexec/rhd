//! Optional logging (schema v5): record every completions request and every
//! Decisions request passing through the proxy into a standalone SQLite
//! database for later inspection.
//!
//! Large request/decision/message payloads are deduplicated by `blake3` into a
//! shared `blobs` table with optional zstd compression, and raw request bodies
//! are stored as byte-exact span templates. Streaming SSE response bodies are
//! pruned per-request after 24 hours on a 5-hour background sweep while all
//! extracted metadata (`response_model`, `usage`, `response_meta`, assembled
//! replies including reasoning) is preserved.

pub mod blobs;
pub mod capture;
pub mod chat_match;
pub mod classify;
pub mod db;
pub mod decisions;
pub mod messages;
pub mod migrate;
mod migrate_copy;
mod migrate_decisions;
pub mod prune;
pub mod response_meta;
pub mod schema;
pub mod spans;
pub mod sse;
pub mod template;

pub use blobs::{get_blob, CODEC_RAW, CODEC_ZSTD};
pub use capture::{capture_body, fail_logging, start_logging, LoggingContext};
pub use chat_match::{chat_title, extract_candidate, prefix_hashes, ChatCandidate};
pub use classify::Classification;
pub use db::{
    read_raw_request_body, read_raw_response_body, read_response_assembled, LoggingDb,
    LoggingError, NewRequest, RecordOutcome, RequestCompletion, DB_FILE_NAME,
};
pub use decisions::{
    finish_decision_logging, read_decision_request_body, read_decision_response_body,
    read_optional_blob_text, start_decision_logging, DecisionCompletion, DecisionLog, NewDecision,
};
pub use migrate::{migrate_database, migrate_database_at, MigrateError, MigrateOutcome, MigrateReport};
pub use prune::{spawn_sse_prune_task, PruneStats, SSE_PRUNE_INTERVAL, SSE_RETENTION_HOURS};
pub use schema::SCHEMA_VERSION;
