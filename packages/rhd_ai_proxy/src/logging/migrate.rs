//! Offline migration of pre-v5 logging databases (v2–v4) to schema v5.
//!
//! Invoked via `rhd_ai_proxy migrate <path>`. Streams the source database
//! sequentially into a sibling temporary file (`<db>.migrating`) with
//! `auto_vacuum = INCREMENTAL`, deduplicating request/decision/message payloads
//! into `blobs`, backfilling `response_model`/`usage`/`response_meta` and
//! reasoning deltas before dropping streaming SSE bodies older than 24 hours,
//! verifying row counts, and atomically replacing the original file in place.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::{Connection, ErrorCode};

use crate::logging::db::{LoggingError, DB_FILE_NAME};
use crate::logging::migrate_copy::{
    copy_chats, copy_messages, copy_prefix_hashes, copy_requests_and_raw, count_rows, has_table,
};
use crate::logging::migrate_decisions::copy_decisions;
use crate::logging::prune::sse_cutoff_rfc3339;
use crate::logging::schema::{SCHEMA, SCHEMA_VERSION};

/// Errors from [`migrate_database`].
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("logging database not found at {path}")]
    NotFound { path: String },
    #[error(
        "logging database {path} is open in another process (a running rhd_ai_proxy, the \
         frontend-proxy dev server, or a SQLite browser); close them before migrating — `lsof \
         {path}` lists the holders"
    )]
    DatabaseLocked { path: String },
    #[error(
        "logging database {path} has schema version {found}, which cannot be migrated to version \
         {SCHEMA_VERSION}"
    )]
    UnsupportedVersion { path: String, found: i64 },
    #[error("migration verification failed: {detail}")]
    VerificationFailed { detail: String },
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("logging error: {0}")]
    Logging(#[from] LoggingError),
    #[error("io error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Summary of a completed migration.
#[derive(Debug, Clone)]
pub struct MigrateReport {
    pub path: PathBuf,
    pub old_version: i64,
    pub old_bytes: u64,
    pub new_bytes: u64,
    pub chats: i64,
    pub prefix_hashes: i64,
    pub requests: i64,
    pub messages: i64,
    pub decisions: i64,
    pub blobs: i64,
    pub pruned_sse: usize,
    pub elapsed: Duration,
}

/// Result of [`migrate_database`].
#[derive(Debug, Clone)]
pub enum MigrateOutcome {
    AlreadyCurrent { path: PathBuf },
    Migrated(MigrateReport),
}

/// Resolves a CLI `<path>` argument: a directory maps to `<path>/chats.sqlite3`,
/// otherwise the path is used as-is.
pub fn resolve_db_path(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join(DB_FILE_NAME)
    } else {
        path.to_path_buf()
    }
}

/// Migrates a v2/v3/v4 logging database at `path` (directory or file) to
/// schema v5 in place under the same filename.
pub fn migrate_database(path: &Path) -> Result<MigrateOutcome, MigrateError> {
    let cutoff = sse_cutoff_rfc3339(Utc::now());
    migrate_database_at(path, &cutoff)
}

/// Same as [`migrate_database`] with an explicit RFC3339 cutoff for 24-hour SSE
/// pruning (used by tests for determinism).
pub fn migrate_database_at(path: &Path, cutoff_ts: &str) -> Result<MigrateOutcome, MigrateError> {
    let started = Instant::now();
    let db_path = resolve_db_path(path);
    if !db_path.exists() {
        return Err(MigrateError::NotFound {
            path: db_path.display().to_string(),
        });
    }

    let src = Connection::open(&db_path)?;
    src.busy_timeout(Duration::ZERO)?;
    let old_version: i64 = src
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|err| map_busy(err, &db_path))?;
    if old_version == SCHEMA_VERSION {
        return Ok(MigrateOutcome::AlreadyCurrent { path: db_path });
    }
    if !(2..SCHEMA_VERSION).contains(&old_version) {
        return Err(MigrateError::UnsupportedVersion {
            path: db_path.display().to_string(),
            found: old_version,
        });
    }

    src.execute_batch("PRAGMA locking_mode = EXCLUSIVE;")
        .map_err(|err| map_busy(err, &db_path))?;
    src.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|err| map_busy(err, &db_path))?;
    src.execute_batch("BEGIN EXCLUSIVE;")
        .map_err(|err| map_busy(err, &db_path))?;

    let old_bytes = file_len(&db_path);
    let temp_path = sibling_temp_path(&db_path);
    remove_sqlite_bundle(&temp_path);

    let stats = match build_v5_target(&src, &temp_path, cutoff_ts) {
        Ok(stats) => stats,
        Err(err) => {
            remove_sqlite_bundle(&temp_path);
            return Err(err);
        }
    };

    let _ = src.execute_batch("ROLLBACK;");
    drop(src);
    remove_sidecars(&temp_path);
    remove_sidecars(&db_path);
    std::fs::rename(&temp_path, &db_path).map_err(|source| MigrateError::Io {
        path: db_path.display().to_string(),
        source,
    })?;
    let new_bytes = file_len(&db_path);

    Ok(MigrateOutcome::Migrated(MigrateReport {
        path: db_path,
        old_version,
        old_bytes,
        new_bytes,
        chats: stats.chats,
        prefix_hashes: stats.prefix_hashes,
        requests: stats.requests,
        messages: stats.messages,
        decisions: stats.decisions,
        blobs: stats.blobs,
        pruned_sse: stats.pruned_sse,
        elapsed: started.elapsed(),
    }))
}

struct CopyStats {
    chats: i64,
    prefix_hashes: i64,
    requests: i64,
    messages: i64,
    decisions: i64,
    blobs: i64,
    pruned_sse: usize,
}

fn build_v5_target(
    src: &Connection,
    temp_path: &Path,
    cutoff_ts: &str,
) -> Result<CopyStats, MigrateError> {
    let mut dst = Connection::open(temp_path)?;
    dst.execute_batch(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -65536;
         PRAGMA foreign_keys = OFF;",
    )?;
    dst.execute_batch(SCHEMA)?;
    dst.pragma_update(None, "user_version", SCHEMA_VERSION)?;

    let mut blob_cache: HashMap<[u8; 32], i64> = HashMap::new();
    let mut canonical_to_blob: HashMap<[u8; 32], i64> = HashMap::new();

    let chats = copy_chats(src, &mut dst)?;
    let prefix_hashes = copy_prefix_hashes(src, &mut dst)?;
    let (requests, pruned_sse) = copy_requests_and_raw(
        src,
        &mut dst,
        cutoff_ts,
        &mut blob_cache,
        &mut canonical_to_blob,
    )?;
    let messages = copy_messages(src, &mut dst, &mut blob_cache, &canonical_to_blob)?;
    let has_decisions = has_table(src, "decision_requests")?;
    let decisions = if has_decisions {
        copy_decisions(src, &mut dst, &mut blob_cache)?
    } else {
        0
    };

    verify_counts(src, &dst, has_decisions)?;
    let blobs = count_rows(&dst, "blobs")?;

    dst.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA journal_mode = WAL;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )?;
    drop(dst);

    Ok(CopyStats {
        chats,
        prefix_hashes,
        requests,
        messages,
        decisions,
        blobs,
        pruned_sse,
    })
}

fn verify_counts(
    src: &Connection,
    dst: &Connection,
    has_decisions: bool,
) -> Result<(), MigrateError> {
    for table in ["chats", "prefix_hashes", "requests", "raw", "messages"] {
        let s = count_rows(src, table)?;
        let d = count_rows(dst, table)?;
        if s != d {
            return Err(MigrateError::VerificationFailed {
                detail: format!("{table}: source had {s} rows, migrated has {d}"),
            });
        }
    }
    if has_decisions {
        let s = count_rows(src, "decision_requests")?;
        let d = count_rows(dst, "decision_requests")?;
        let dr = count_rows(dst, "decision_raw")?;
        if s != d || s != dr {
            return Err(MigrateError::VerificationFailed {
                detail: format!(
                    "decision_requests: source had {s}, migrated has {d} (decision_raw={dr})"
                ),
            });
        }
    }
    Ok(())
}

fn map_busy(err: rusqlite::Error, db_path: &Path) -> MigrateError {
    if let rusqlite::Error::SqliteFailure(sqlite_err, _) = &err {
        if matches!(
            sqlite_err.code,
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
        ) {
            return MigrateError::DatabaseLocked {
                path: db_path.display().to_string(),
            };
        }
    }
    MigrateError::Sqlite(err)
}

fn sibling_temp_path(db_path: &Path) -> PathBuf {
    let name = db_path
        .file_name()
        .map(|n| format!("{}.migrating", n.to_string_lossy()))
        .unwrap_or_else(|| "chats.sqlite3.migrating".to_string());
    db_path.with_file_name(name)
}

fn remove_sidecars(db_path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn remove_sqlite_bundle(db_path: &Path) {
    let _ = std::fs::remove_file(db_path);
    remove_sidecars(db_path);
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
