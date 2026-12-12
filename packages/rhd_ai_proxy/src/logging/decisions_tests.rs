//! Unit tests for [`crate::logging::decisions`] — extracted from
//! decisions.rs to keep source files under the 400-line limit.

use super::*;
use serde_json::json;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rhd_ai_proxy_decisions_test_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn bytes(value: &Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

// ─── request_fields ───

#[test]
fn request_fields_reads_a_string_state_and_the_questions() {
    let body = json!({
        "model": "any",
        "state": "charged twice",
        "questions": {"refund": {"type": "noul", "instructions": "money back?"}}
    });
    let fields = request_fields(&bytes(&body));
    assert_eq!(fields.model.as_deref(), Some("any"));
    assert_eq!(fields.state, Some(body["state"].to_string()));
    assert_eq!(fields.questions, Some(body["questions"].to_string()));
    assert_eq!(fields.state.as_deref(), Some("\"charged twice\""));
}

#[test]
fn request_fields_keeps_an_array_state_with_media_parts() {
    let body = json!({
        "model": "typesafe/jev-1.14",
        "state": [
            "Photo from vehicle inspection:",
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}}
        ],
        "questions": {"has_logo": {"type": "noul", "instructions": "A logo?"}}
    });
    let fields = request_fields(&bytes(&body));
    assert_eq!(fields.model.as_deref(), Some("typesafe/jev-1.14"));
    assert_eq!(fields.state, Some(body["state"].to_string()));
    assert_eq!(fields.questions, Some(body["questions"].to_string()));
}

#[test]
fn request_fields_treats_missing_null_and_off_shape_fields_as_absent() {
    for body in [
        json!({"model": "any"}),
        json!({"model": "any", "state": null, "questions": null}),
    ] {
        let fields = request_fields(&bytes(&body));
        assert_eq!(fields.model.as_deref(), Some("any"), "{body}");
        assert_eq!(fields.state, None, "{body}");
        assert_eq!(fields.questions, None, "{body}");
    }
    let fields = request_fields(&bytes(&json!({"model": 7, "state": "s"})));
    assert_eq!(fields.model, None);
    assert_eq!(fields.state.as_deref(), Some("\"s\""));
}

#[test]
fn request_fields_reads_nothing_from_a_non_object_or_non_json_body() {
    for raw in [
        json!(["not", "an object"]).to_string(),
        json!("text").to_string(),
        "not json".to_string(),
        String::new(),
    ] {
        let fields = request_fields(raw.as_bytes());
        assert_eq!(fields.model, None, "{raw:?}");
        assert_eq!(fields.state, None, "{raw:?}");
        assert_eq!(fields.questions, None, "{raw:?}");
    }
}

// ─── reply_fields ───

#[test]
fn reply_fields_reads_the_answers_of_a_success() {
    let reply = json!({
        "id": "dec-1-0",
        "provider": "alpha",
        "answers": {"refund": {"type": "noul", "noul": 0.8}}
    });
    let (answers, error) = reply_fields(&bytes(&reply));
    assert_eq!(answers, Some(reply["answers"].to_string()));
    assert_eq!(error, None);
}

#[test]
fn reply_fields_reads_the_error_message_of_a_failed_reply() {
    let reply = json!({"error": {"code": 503, "message": "upstream unavailable"}});
    let (answers, error) = reply_fields(&bytes(&reply));
    assert_eq!(answers, None);
    assert_eq!(error.as_deref(), Some("upstream unavailable"));
}

#[test]
fn reply_fields_reads_no_error_from_an_error_without_a_message() {
    for reply in [
        json!({"error": {"code": 503}}),
        json!({"error": "plain text"}),
        json!({"detail": "bad question"}),
    ] {
        assert_eq!(reply_fields(&bytes(&reply)), (None, None), "{reply}");
    }
}

#[test]
fn reply_fields_reads_nothing_from_a_non_json_reply() {
    for raw in ["not json", "", "[1,2]"] {
        assert_eq!(reply_fields(raw.as_bytes()), (None, None), "{raw:?}");
    }
    assert_eq!(reply_fields(&bytes(&json!({"answers": null}))), (None, None));
}

// ─── record_decision / complete_decision ───

#[derive(Debug, PartialEq)]
struct Stored {
    ts: String,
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

fn stored(db: &LoggingDb, request_id: i64) -> Stored {
    let conn = db.conn_for_tests();
    let (
        ts,
        path,
        model,
        status,
        duration_ms,
        error,
        provider,
        attempts,
        state_blob_id,
        questions_blob_id,
        answers,
        response_model,
        usage,
    ): (
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT ts, path, model, status, duration_ms, error, provider, attempts,
                    state_blob_id, questions_blob_id, answers, response_model, usage
             FROM decision_requests WHERE id = ?1",
            params![request_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                ))
            },
        )
        .unwrap();
    Stored {
        ts,
        path,
        model,
        status,
        duration_ms,
        error,
        provider,
        attempts,
        state: read_optional_blob_text(&conn, state_blob_id).unwrap(),
        questions: read_optional_blob_text(&conn, questions_blob_id).unwrap(),
        answers,
        response_model,
        usage,
        request_body: read_decision_request_body(&conn, request_id).unwrap(),
        response_body: read_decision_response_body(&conn, request_id).unwrap(),
    }
}

#[test]
fn record_then_complete_decision_round_trips_and_deduplicates_questions() {
    let dir = temp_dir("round_trip");
    let db = LoggingDb::open(&dir).unwrap();
    let body = json!({
        "model": "any",
        "state": "charged twice",
        "questions": {"refund": {"type": "noul", "instructions": "money back?"}}
    });
    let raw = body.to_string();
    let fields = request_fields(raw.as_bytes());
    let ts = "2026-11-27T00:00:00+00:00".to_string();

    let request_id = db
        .record_decision(&NewDecision {
            ts: ts.clone(),
            path: "/decisions".to_string(),
            model: fields.model,
            state: fields.state,
            questions: fields.questions,
            request_body: raw.as_bytes().to_vec(),
        })
        .unwrap();
    assert_eq!(request_id, 1);

    assert_eq!(
        stored(&db, request_id),
        Stored {
            ts,
            path: "/decisions".to_string(),
            model: Some("any".to_string()),
            status: None,
            duration_ms: None,
            error: None,
            provider: None,
            attempts: None,
            state: Some(body["state"].to_string()),
            questions: Some(body["questions"].to_string()),
            answers: None,
            response_model: None,
            usage: None,
            request_body: raw.as_bytes().to_vec(),
            response_body: None,
        }
    );

    let reply = json!({
        "id": "dec-1-0",
        "provider": "alpha",
        "model": "typesafe/jev-1.14",
        "answers": {"refund": {"noul": 0.8}},
        "usage": {"input_tokens": 475, "output_tokens": 74, "cost": 0.00001995}
    });
    db.complete_decision(
        request_id,
        &DecisionCompletion {
            status: 200,
            duration_ms: 42,
            error: None,
            provider: Some("alpha".to_string()),
            attempts: 1,
            response_model: text_field(reply.get("model")),
            usage: json_field(reply.get("usage")),
            answers: Some(reply["answers"].to_string()),
            response_body: reply.to_string().into_bytes(),
        },
    )
    .unwrap();

    assert_eq!(
        stored(&db, request_id),
        Stored {
            ts: "2026-11-27T00:00:00+00:00".to_string(),
            path: "/decisions".to_string(),
            model: Some("any".to_string()),
            status: Some(200),
            duration_ms: Some(42),
            error: None,
            provider: Some("alpha".to_string()),
            attempts: Some(1),
            state: Some(body["state"].to_string()),
            questions: Some(body["questions"].to_string()),
            answers: Some(reply["answers"].to_string()),
            response_model: Some("typesafe/jev-1.14".to_string()),
            usage: Some(reply["usage"].to_string()),
            request_body: raw.as_bytes().to_vec(),
            response_body: Some(reply.to_string().into_bytes()),
        }
    );

    // A second request with different state but identical questions reuses the questions blob.
    let second = json!({
        "model": "any",
        "state": "other state",
        "questions": body["questions"]
    });
    let raw2 = second.to_string();
    let f2 = request_fields(raw2.as_bytes());
    let id2 = db
        .record_decision(&NewDecision {
            ts: "2026-11-27T00:00:01+00:00".to_string(),
            path: "/decisions".to_string(),
            model: f2.model,
            state: f2.state,
            questions: f2.questions,
            request_body: raw2.into_bytes(),
        })
        .unwrap();
    let conn = db.conn_for_tests();
    let q1: i64 = conn
        .query_row(
            "SELECT questions_blob_id FROM decision_requests WHERE id = ?1",
            params![request_id],
            |r| r.get(0),
        )
        .unwrap();
    let q2: i64 = conn
        .query_row(
            "SELECT questions_blob_id FROM decision_requests WHERE id = ?1",
            params![id2],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(q1, q2);

    drop(conn);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn complete_decision_stores_no_reply_metadata_for_a_failed_reply() {
    let dir = temp_dir("failed_reply");
    let db = LoggingDb::open(&dir).unwrap();
    let request_id = db
        .record_decision(&NewDecision {
            ts: "2026-11-27T00:00:00+00:00".to_string(),
            path: "/decisions".to_string(),
            model: Some("any".to_string()),
            state: None,
            questions: None,
            request_body: b"{}".to_vec(),
        })
        .unwrap();
    let reply = json!({"error": {"code": 503, "message": "upstream unavailable"}});
    let (answers, error) = reply_fields(&bytes(&reply));
    let meta = response_meta_json(&bytes(&reply));
    db.complete_decision(
        request_id,
        &DecisionCompletion {
            status: 503,
            duration_ms: 7,
            error,
            provider: None,
            attempts: 2,
            response_model: meta.model,
            usage: meta.usage,
            answers,
            response_body: bytes(&reply),
        },
    )
    .unwrap();
    let row = stored(&db, request_id);
    assert_eq!(row.response_model, None);
    assert_eq!(row.usage, None);
    assert_eq!(row.error.as_deref(), Some("upstream unavailable"));

    let _ = std::fs::remove_dir_all(&dir);
}
