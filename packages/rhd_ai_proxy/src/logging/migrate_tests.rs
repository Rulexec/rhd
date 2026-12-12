//! Unit tests for [`crate::logging::migrate`].

use std::path::PathBuf;

use rusqlite::{params, Connection};
use serde_json::Value;

use super::*;
use crate::logging::blobs::get_blob;
use crate::logging::db::{
    read_raw_request_body, read_raw_response_body, read_response_assembled, LoggingDb,
};
use crate::logging::decisions::{
    read_decision_request_body, read_decision_response_body, read_optional_blob_text,
};

const V4_SCHEMA: &str = "
CREATE TABLE chats (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, model TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE prefix_hashes (
    hash BLOB PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id), len INTEGER NOT NULL
);
CREATE TABLE requests (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id),
    ts TEXT NOT NULL, method TEXT NOT NULL, path TEXT NOT NULL, model TEXT,
    stream INTEGER NOT NULL DEFAULT 0, status INTEGER, duration_ms INTEGER,
    error TEXT, response_assembled TEXT, response_model TEXT, usage TEXT
);
CREATE TABLE raw (
    request_id INTEGER PRIMARY KEY REFERENCES requests(id),
    request_body BLOB NOT NULL, response_body BLOB
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY, chat_id INTEGER NOT NULL REFERENCES chats(id),
    seq INTEGER NOT NULL, role TEXT NOT NULL, message_json TEXT NOT NULL,
    content TEXT, tool_calls TEXT, tool_call_id TEXT, name TEXT,
    source TEXT NOT NULL CHECK (source IN ('history', 'response')),
    request_id INTEGER NOT NULL REFERENCES requests(id), UNIQUE (chat_id, seq)
);
CREATE TABLE decision_requests (
    id INTEGER PRIMARY KEY, ts TEXT NOT NULL, path TEXT NOT NULL, model TEXT,
    status INTEGER, duration_ms INTEGER, error TEXT, provider TEXT, attempts INTEGER,
    state TEXT, questions TEXT, answers TEXT, response_model TEXT, usage TEXT,
    request_body BLOB NOT NULL, response_body BLOB
);
";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_migrate_test_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn migrates_v4_database_with_backfill_dedup_sse_pruning_and_exact_roundtrip() {
    let dir = temp_dir("v4_full");
    let db_path = dir.join(DB_FILE_NAME);
    let old_ts = "2026-12-10T10:00:00+00:00";
    let fresh_ts = "2026-12-12T10:00:00+00:00";
    let cutoff = "2026-12-11T12:00:00+00:00";

    // Use custom non-sorted key order in raw request to verify 100% byte-exact reproduction.
    let req1_raw = br#"{"model": "glm-5.4", "stream": true, "tools": [{"type":"function","function":{"name":"read"}}], "messages": [{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}"#;
    let req2_raw = br#"{"model": "glm-5.4", "stream": true, "tools": [{"type":"function","function":{"name":"read"}}], "messages": [{"role":"system","content":"be brief"},{"role":"user","content":"hi"},{"role":"assistant","content":"hello","reasoning_content":"think"},{"role":"user","content":"next"}]}"#;
    let old_sse = concat!(
        "data: {\"id\":\"gen-old\",\"created\":100,\"provider\":\"CoreWeave\",\"model\":\"glm-5.4-dated\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"think\"}}]}\n\n",
        "data: {\"id\":\"gen-old\",\"created\":100,\"provider\":\"CoreWeave\",\"model\":\"glm-5.4-dated\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\",\"native_finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"gen-old\",\"created\":100,\"model\":\"glm-5.4-dated\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"total_tokens\":120,\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n\n",
        "data: [DONE]\n\n",
    );
    let fresh_sse = concat!(
        "data: {\"id\":\"gen-fresh\",\"model\":\"glm-5.4\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );

    let dec_questions = r#"{"q1":{"type":"noul","instructions":"ok?"}}"#;
    let dec1_raw = format!(r#"{{"model":"any","state":"s1","questions":{dec_questions}}}"#);
    let dec2_raw = format!(r#"{{"model":"any","state":"s2","questions":{dec_questions}}}"#);
    let dec1_reply = br#"{"id":"d1","model":"jev-1.14","answers":{"q1":{"noul":0.9}},"usage":{"input_tokens":50,"output_tokens":5,"cost":0.0001}}"#;
    let dec_bad_raw = b"not valid json \xff";

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(V4_SCHEMA).unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute(
            "INSERT INTO chats (id, title, model, created_at, updated_at)
             VALUES (1, 'hi', 'glm-5.4', ?1, ?2)",
            params![old_ts, fresh_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO prefix_hashes (hash, chat_id, len) VALUES (?1, 1, 1)",
            params![vec![1u8; 32]],
        )
        .unwrap();
        // Request 1: old streaming request with NULL usage/response_model (pre-v4 row!).
        conn.execute(
            "INSERT INTO requests (id, chat_id, ts, method, path, model, stream, status, duration_ms, response_assembled)
             VALUES (1, 1, ?1, 'POST', '/v1/chat/completions', 'glm-5.4', 1, 200, 50, '{\"role\":\"assistant\",\"content\":\"hello\"}')",
            params![old_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO raw (request_id, request_body, response_body) VALUES (1, ?1, ?2)",
            params![req1_raw.as_slice(), old_sse.as_bytes()],
        )
        .unwrap();
        // Request 2: fresh streaming request.
        conn.execute(
            "INSERT INTO requests (id, chat_id, ts, method, path, model, stream, status, duration_ms, response_assembled, response_model)
             VALUES (2, 1, ?1, 'POST', '/v1/chat/completions', 'glm-5.4', 1, 200, 20, '{\"role\":\"assistant\",\"content\":\"world\"}', 'glm-5.4')",
            params![fresh_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO raw (request_id, request_body, response_body) VALUES (2, ?1, ?2)",
            params![req2_raw.as_slice(), fresh_sse.as_bytes()],
        )
        .unwrap();
        // Messages (sorted canonical message_json as v4 wrote them).
        for (id, seq, role, json_str, source, req_id) in [
            (1, 0, "system", r#"{"content":"be brief","role":"system"}"#, "history", 1),
            (2, 1, "user", r#"{"content":"hi","role":"user"}"#, "history", 1),
            (3, 2, "assistant", r#"{"content":"hello","reasoning_content":"think","role":"assistant"}"#, "history", 2),
            (4, 3, "user", r#"{"content":"next","role":"user"}"#, "history", 2),
        ] {
            conn.execute(
                "INSERT INTO messages (id, chat_id, seq, role, message_json, source, request_id)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)",
                params![id, seq, role, json_str, source, req_id],
            )
            .unwrap();
        }
        // Decisions: two sharing identical questions (first has NULL usage/response_model to backfill), plus malformed 400.
        conn.execute(
            "INSERT INTO decision_requests (id, ts, path, model, status, duration_ms, provider, attempts, state, questions, answers, request_body, response_body)
             VALUES (1, ?1, '/decisions', 'any', 200, 12, 'alpha', 1, '\"s1\"', ?2, '{\"q1\":{\"noul\":0.9}}', ?3, ?4)",
            params![old_ts, dec_questions, dec1_raw.as_bytes(), dec1_reply.as_slice()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO decision_requests (id, ts, path, model, status, duration_ms, provider, attempts, state, questions, answers, request_body, response_body)
             VALUES (2, ?1, '/decisions', 'any', 200, 9, 'alpha', 1, '\"s2\"', ?2, NULL, ?3, NULL)",
            params![fresh_ts, dec_questions, dec2_raw.as_bytes()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO decision_requests (id, ts, path, status, attempts, request_body, response_body)
             VALUES (3, ?1, '/decisions', 400, 0, ?2, ?3)",
            params![fresh_ts, dec_bad_raw.as_slice(), b"{\"error\":{\"message\":\"bad\"}}".as_slice()],
        )
        .unwrap();
    }

    let outcome = migrate_database_at(&dir, cutoff).unwrap();
    let MigrateOutcome::Migrated(report) = outcome else {
        panic!("expected Migrated outcome");
    };
    assert_eq!(report.old_version, 4);
    assert_eq!(report.requests, 2);
    assert_eq!(report.messages, 4);
    assert_eq!(report.decisions, 3);
    assert_eq!(report.pruned_sse, 1);
    // No leftover temp/backup files.
    assert!(!dir.join("chats.sqlite3.migrating").exists());
    assert!(!dir.join("chats.sqlite3.bak").exists());

    // Opening with LoggingDb::open succeeds (v5 valid).
    let _db = LoggingDb::open(&dir).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let auto_vac: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
    assert_eq!(auto_vac, 2);

    // Byte-exact request round-trip for every completions and decisions row.
    assert_eq!(read_raw_request_body(&conn, 1).unwrap(), req1_raw);
    assert_eq!(read_raw_request_body(&conn, 2).unwrap(), req2_raw);
    assert_eq!(read_decision_request_body(&conn, 1).unwrap(), dec1_raw.as_bytes());
    assert_eq!(read_decision_request_body(&conn, 2).unwrap(), dec2_raw.as_bytes());
    assert_eq!(read_decision_request_body(&conn, 3).unwrap(), dec_bad_raw);
    assert_eq!(read_decision_response_body(&conn, 1).unwrap(), Some(dec1_reply.to_vec()));

    // Old SSE was pruned, fresh SSE was preserved.
    assert_eq!(read_raw_response_body(&conn, 1).unwrap(), None);
    let pruned1: i64 = conn
        .query_row("SELECT response_pruned FROM raw WHERE request_id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pruned1, 1);
    assert_eq!(read_raw_response_body(&conn, 2).unwrap(), Some(fresh_sse.as_bytes().to_vec()));

    // Pre-v4 request #1 had response_model, usage (with cached_tokens!), response_meta, and reasoning_content backfilled!
    let (rm, usage, meta): (Option<String>, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT response_model, usage, response_meta FROM requests WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(rm.as_deref(), Some("glm-5.4-dated"));
    let usage_val: Value = serde_json::from_str(&usage.unwrap()).unwrap();
    assert_eq!(usage_val["prompt_tokens_details"]["cached_tokens"], 80);
    let meta_val: Value = serde_json::from_str(&meta.unwrap()).unwrap();
    assert_eq!(meta_val["provider"], "CoreWeave");
    assert_eq!(meta_val["choice"]["native_finish_reason"], "stop");
    let asm1: Value = serde_json::from_str(&read_response_assembled(&conn, 1).unwrap().unwrap()).unwrap();
    assert_eq!(asm1["reasoning_content"], "think");

    // Pre-v4 decision #1 had response_model & usage backfilled, and decision #1 & #2 share one questions blob.
    let (drm, dusage, q1, q2, s1): (Option<String>, Option<String>, Option<i64>, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT d1.response_model, d1.usage, d1.questions_blob_id, d2.questions_blob_id, d1.state_blob_id
             FROM decision_requests d1, decision_requests d2 WHERE d1.id = 1 AND d2.id = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(drm.as_deref(), Some("jev-1.14"));
    assert!(dusage.unwrap().contains("0.0001"));
    assert_eq!(q1, q2);
    assert_eq!(read_optional_blob_text(&conn, s1).unwrap().as_deref(), Some("\"s1\""));

    // Messages share blobs with raw request spans (not duplicated into separate blobs).
    let msg0_blob: i64 = conn
        .query_row("SELECT blob_id FROM messages WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let msg0_bytes = get_blob(&conn, msg0_blob).unwrap();
    assert_eq!(msg0_bytes, br#"{"role":"system","content":"be brief"}"#);

    drop(conn);
    drop(_db);
    // Re-running migrate on an already-v5 DB is a clean no-op.
    assert!(matches!(
        migrate_database_at(&dir, cutoff).unwrap(),
        MigrateOutcome::AlreadyCurrent { .. }
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_missing_file_v1_and_locked_database() {
    let dir = temp_dir("errors");
    assert!(matches!(
        migrate_database(&dir.join("nope.sqlite3")),
        Err(MigrateError::NotFound { .. })
    ));

    let v1_path = dir.join("v1.sqlite3");
    {
        let conn = Connection::open(&v1_path).unwrap();
        conn.execute_batch("CREATE TABLE chats (id INTEGER PRIMARY KEY);")
            .unwrap();
    }
    assert!(matches!(
        migrate_database(&v1_path),
        Err(MigrateError::UnsupportedVersion { found: 0, .. })
    ));

    // Locked database fails fast with DatabaseLocked.
    let locked_path = dir.join("locked.sqlite3");
    {
        let conn = Connection::open(&locked_path).unwrap();
        conn.execute_batch(V4_SCHEMA).unwrap();
        conn.pragma_update(None, "user_version", 4).unwrap();
    }
    let holder = Connection::open(&locked_path).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    assert!(matches!(
        migrate_database(&locked_path),
        Err(MigrateError::DatabaseLocked { .. })
    ));
    drop(holder);

    let _ = std::fs::remove_dir_all(&dir);
}
