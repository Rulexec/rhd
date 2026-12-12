//! End-to-end tests for Decisions request logging: with `proxy.logging` on,
//! every request served by the Decisions endpoint leaves one row, and the
//! completions and decisions logs stay out of each other's tables
//! (see plans/proxy-decisions-logging-and-viewer-tab.md).

mod decisions_support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{json, Value};

use rhd_ai_proxy::logging::{
    migrate_database, read_decision_request_body, read_decision_response_body,
    read_optional_blob_text, LoggingDb, LoggingError, MigrateOutcome, SCHEMA_VERSION,
};

use decisions_support::*;

/// Timeout of every attempt: short, so the hang test stays fast.
const TIMEOUT_SECS: u64 = 1;

// ─── Helpers ───

fn temp_logging_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_decisions_logging_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Polls the database until `cond` holds, returning the connection it held on.
async fn wait_for(db_path: &Path, cond: impl Fn(&Connection) -> bool) -> Connection {
    for _ in 0..200 {
        if let Ok(conn) = Connection::open(db_path) {
            if cond(&conn) {
                return conn;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition on {db_path:?} was never met");
}

fn scalar(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// Proxy whose providers are `providers`, in that order, in front of the
/// scripted upstream, logging into a fresh folder. Returns its port, the
/// logging database path and the folder.
async fn logging_proxy(
    name: &str,
    providers: Vec<DecisionProvider>,
) -> (u16, PathBuf, PathBuf) {
    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream).await;
    let dir = temp_logging_dir(name);
    let config = decisions(TIMEOUT_SECS, providers);
    let (port, db_path) =
        spawn_proxy_with_logging(target_base(addr), None, config, Some(dir.clone())).await;
    (port, db_path, dir)
}

/// One `decision_requests` row: the columns the tests look at.
struct Row {
    path: String,
    model: Option<String>,
    status: Option<i64>,
    duration_ms: Option<i64>,
    error: Option<String>,
    provider: Option<String>,
    attempts: Option<i64>,
    state: Option<String>,
    questions: Option<String>,
    answers: Option<String>,
    response_model: Option<String>,
    usage: Option<String>,
    request_body: Vec<u8>,
    response_body: Option<Vec<u8>>,
}

/// Every `decision_requests` row, oldest first.
fn rows(conn: &Connection) -> Vec<Row> {
    conn.prepare(
        "SELECT id, path, model, status, duration_ms, error, provider, attempts,
                state_blob_id, questions_blob_id, answers, response_model, usage
         FROM decision_requests ORDER BY id",
    )
    .unwrap()
    .query_map([], |row| {
        let id: i64 = row.get(0)?;
        let state_id: Option<i64> = row.get(8)?;
        let questions_id: Option<i64> = row.get(9)?;
        Ok(Row {
            path: row.get(1)?,
            model: row.get(2)?,
            status: row.get(3)?,
            duration_ms: row.get(4)?,
            error: row.get(5)?,
            provider: row.get(6)?,
            attempts: row.get(7)?,
            state: read_optional_blob_text(conn, state_id).unwrap(),
            questions: read_optional_blob_text(conn, questions_id).unwrap(),
            answers: row.get(10)?,
            response_model: row.get(11)?,
            usage: row.get(12)?,
            request_body: read_decision_request_body(conn, id).unwrap(),
            response_body: read_decision_response_body(conn, id).unwrap(),
        })
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

// ─── Tests ───

#[tokio::test]
async fn logs_a_successful_request_with_its_fields_and_both_bodies() {
    let (port, db_path, dir) =
        logging_proxy("success", vec![provider("alpha", "model-a", "/ok")]).await;

    let sent = serde_json::to_vec(&request_body("any")).unwrap();
    let response = reqwest::Client::new()
        .post(url(port, "/decisions"))
        .header("content-type", "application/json")
        .body(sent.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let received = response.bytes().await.unwrap().to_vec();
    let sent: Value = serde_json::from_slice(&sent).unwrap();
    let reply: Value = serde_json::from_slice(&received).unwrap();

    // The reply write is awaited before the response: no polling needed.
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM decision_requests"), 1);
    let row = &rows(&conn)[0];
    assert_eq!(row.path, "/decisions");
    assert_eq!(row.model.as_deref(), Some("any"));
    assert_eq!(row.status, Some(200));
    assert_eq!(row.provider.as_deref(), Some("alpha"));
    assert_eq!(row.attempts, Some(1));
    assert_eq!(row.error, None);
    assert_eq!(row.state, Some(sent["state"].to_string()));
    assert_eq!(row.questions, Some(sent["questions"].to_string()));
    assert_eq!(row.answers, Some(reply["answers"].to_string()));
    assert_eq!(row.request_body, serde_json::to_vec(&sent).unwrap());
    assert_eq!(row.response_body, Some(received));
    // `any` requested: the row names the model that actually answered, and
    // the reply's usage (its cost included).
    assert_eq!(row.response_model.as_deref(), reply["model"].as_str());
    assert_eq!(row.response_model.as_deref(), Some("model-a"));
    assert_eq!(row.usage, Some(reply["usage"].to_string()));
    assert!(row.duration_ms.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn logs_the_answering_provider_and_every_attempt_of_a_fallback() {
    let (port, db_path, dir) = logging_proxy(
        "fallback",
        vec![
            provider("alpha", "model-a", "/fail503"),
            provider("beta", "model-b", "/ok"),
        ],
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);

    let row = &rows(&Connection::open(&db_path).unwrap())[0];
    assert_eq!(row.status, Some(200));
    assert_eq!(row.provider.as_deref(), Some("beta"), "the second provider answered");
    assert_eq!(row.attempts, Some(2));
    assert_eq!(row.error, None);
    // The model that answered is the fallback's, not the first provider's.
    assert_eq!(row.response_model.as_deref(), Some("model-b"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn logs_an_exhausted_chain_with_the_upstream_error() {
    let (port, db_path, dir) = logging_proxy(
        "exhausted",
        vec![
            provider("alpha", "model-a", "/fail503"),
            provider("beta", "model-b", "/fail503"),
        ],
    )
    .await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let row = &rows(&Connection::open(&db_path).unwrap())[0];
    assert_eq!(row.status, Some(503));
    assert_eq!(row.provider, None);
    assert_eq!(row.attempts, Some(2));
    assert_eq!(row.answers, None);
    assert_eq!(row.error.as_deref(), Some("upstream unavailable"));
    assert_eq!((row.response_model.clone(), row.usage.clone()), (None, None));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn logs_rejected_requests_with_zero_attempts() {
    let (port, db_path, dir) =
        logging_proxy("rejected", vec![provider("alpha", "model-a", "/ok")]).await;

    let response = post_decisions(port, &request_body("no-such-model")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = post_raw(port, "not json").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let logged = rows(&Connection::open(&db_path).unwrap());
    assert_eq!(logged.len(), 2);

    let unknown_model = &logged[0];
    assert_eq!(unknown_model.status, Some(404));
    assert_eq!(unknown_model.attempts, Some(0));
    assert_eq!(unknown_model.model.as_deref(), Some("no-such-model"));

    let not_json = &logged[1];
    assert_eq!(not_json.status, Some(400));
    assert_eq!(not_json.attempts, Some(0));
    assert_eq!(not_json.model, None);
    assert_eq!(not_json.state, None);
    assert_eq!(not_json.questions, None);
    assert_eq!(not_json.request_body, b"not json", "the bytes are preserved");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_in_flight_request_is_visible_before_its_reply() {
    let (port, db_path, dir) =
        logging_proxy("in_flight", vec![provider("alpha", "model-a", "/hang")]).await;

    let request = tokio::spawn(async move { post_decisions(port, &request_body("any")).await });
    let conn = wait_for(&db_path, |conn| {
        scalar(conn, "SELECT COUNT(*) FROM decision_requests") == 1
    })
    .await;
    let row = &rows(&conn)[0];
    assert_eq!(row.status, None, "still in flight");
    assert_eq!(row.response_body, None);
    assert_eq!(row.attempts, None);

    let response = request.await.unwrap();
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);

    let conn = Connection::open(&db_path).unwrap();
    let logged = rows(&conn);
    assert_eq!(logged.len(), 1, "the same row, completed");
    assert_eq!(logged[0].status, Some(504));
    assert!(logged[0].response_body.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn completions_and_decisions_requests_stay_in_their_own_tables() {
    let (port, db_path, dir) =
        logging_proxy("isolation", vec![provider("alpha", "model-a", "/ok")]).await;

    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM decision_requests"), 1);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM chats"), 0);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM requests"), 0);

    // A completions request goes through the catch-all and is logged as a chat.
    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "Hello"}]});
    let response = reqwest::Client::new()
        .post(url(port, "/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.text().await.unwrap().contains("echo"));
    let conn = wait_for(&db_path, |conn| {
        scalar(conn, "SELECT COUNT(*) FROM requests WHERE status IS NOT NULL") == 1
    })
    .await;
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM chats"), 1);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM requests"), 1);
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM decision_requests"),
        1,
        "still only the decisions request"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_v2_logging_database_requires_offline_migrate_and_a_newer_one_is_rejected() {
    let dir = temp_logging_dir("upgrade");
    let db_path = dir.join("chats.sqlite3");
    std::fs::create_dir_all(&dir).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(V2_SCHEMA).unwrap();
        conn.execute_batch(
            "INSERT INTO chats (title, model, created_at, updated_at)
             VALUES ('kept chat', 'gpt-4o', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
    }

    // Opening a pre-v5 database directly fails fast with the migrate command hint.
    match LoggingDb::open(&dir) {
        Err(err @ LoggingError::IncompatibleSchema { found: 2, .. }) => {
            assert!(err.to_string().contains("rhd_ai_proxy migrate"));
        }
        Err(other) => panic!("expected IncompatibleSchema, got {other:?}"),
        Ok(_) => panic!("expected IncompatibleSchema, open succeeded"),
    }

    // Offline migration upgrades it in place to v5.
    assert!(matches!(
        migrate_database(&dir).unwrap(),
        MigrateOutcome::Migrated(_)
    ));

    let upstream = Upstream::default();
    let addr = spawn_upstream(upstream).await;
    let config = decisions(TIMEOUT_SECS, vec![provider("alpha", "model-a", "/ok")]);
    let (port, _) =
        spawn_proxy_with_logging(target_base(addr), None, config, Some(dir.clone())).await;
    let conn = Connection::open(&db_path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let kept: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chats WHERE title = 'kept chat' AND model = 'gpt-4o'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1, "the chat row survives the migration");

    // And the migrated database accepts a decisions row next to the chat.
    let response = post_decisions(port, &request_body("any")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM decision_requests"), 1);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM chats"), 1);
    let _ = std::fs::remove_dir_all(&dir);

    // A database written by a newer build is still rejected.
    let newer = temp_logging_dir("newer");
    LoggingDb::open(&newer).unwrap();
    Connection::open(newer.join("chats.sqlite3"))
        .unwrap()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    match LoggingDb::open(&newer) {
        Err(LoggingError::IncompatibleSchema { .. }) => {}
        Err(other) => panic!("expected IncompatibleSchema, got {other:?}"),
        Ok(_) => panic!("expected IncompatibleSchema, open succeeded"),
    }
    let _ = std::fs::remove_dir_all(&newer);
}
