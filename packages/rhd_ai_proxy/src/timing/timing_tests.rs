//! Unit tests for [`crate::timing`] — extracted from timing.rs to keep source
//! files under the line limit.

use super::*;
use std::time::Duration;

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn base() -> (Arc<ExchangeTimings>, Instant) {
    let timings = ExchangeTimings::start();
    let t0 = timings.request_received();
    (timings, t0)
}

fn mark_at(timings: &ExchangeTimings, phase: &'static str, at: Instant) {
    timings.mark(phase, at, |slots| match phase {
        "body_read" => &mut slots.body_read,
        "db_record" => &mut slots.db_record,
        "transform" => &mut slots.transform,
        "send_started" => &mut slots.send_started,
        "upload_done" => &mut slots.upload_done,
        "response_headers" => &mut slots.response_headers,
        "first_chunk" => &mut slots.first_chunk,
        "stream_done" => &mut slots.stream_done,
        "db_persist" => &mut slots.db_persist,
        _ => unreachable!("unknown phase in test"),
    });
}

#[test]
fn first_mark_wins_and_repeats_are_ignored() {
    let (timings, t0) = base();
    mark_at(&timings, "body_read", t0 + ms(10));
    mark_at(&timings, "body_read", t0 + ms(50));
    let durations = timings.summary_durations();
    assert_eq!(durations.client_body_ms, Some(10.0));
}

#[test]
fn computes_sequential_phase_durations() {
    let (timings, t0) = base();
    mark_at(&timings, "body_read", t0 + ms(10));
    mark_at(&timings, "db_record", t0 + ms(60));
    mark_at(&timings, "transform", t0 + ms(70));
    mark_at(&timings, "send_started", t0 + ms(70));
    mark_at(&timings, "upload_done", t0 + ms(250));
    mark_at(&timings, "response_headers", t0 + ms(2_500));
    mark_at(&timings, "first_chunk", t0 + ms(3_000));
    mark_at(&timings, "stream_done", t0 + ms(20_000));
    mark_at(&timings, "db_persist", t0 + ms(20_050));

    let durations = timings.summary_durations();
    assert_eq!(durations.client_body_ms, Some(10.0));
    assert_eq!(durations.db_record_ms, Some(50.0));
    assert_eq!(durations.transform_ms, Some(10.0));
    assert_eq!(durations.concurrency_wait_ms, None);
    assert_eq!(durations.rate_limit_wait_ms, None);
    assert_eq!(durations.retry_wasted_ms, None);
    assert_eq!(durations.upstream_upload_ms, Some(180.0));
    // TTFB is measured from the request being fully uploaded, not send().
    assert_eq!(durations.provider_ttfb_ms, Some(2_250.0));
    assert_eq!(durations.first_chunk_ms, Some(500.0));
    assert_eq!(durations.stream_ms, Some(17_500.0));
    assert_eq!(durations.db_persist_ms, Some(50.0));
    assert_eq!(durations.total_ms, Some(20_050.0));
}

#[test]
fn ttfb_falls_back_to_send_start_without_upload() {
    // Empty-bodied requests never mark upload_done; TTFB falls back to
    // the send() start (and therefore includes connect on a pool miss).
    let (timings, t0) = base();
    assert_eq!(timings.ttfb_elapsed(), None);
    mark_at(&timings, "send_started", t0 + ms(100));
    assert_eq!(timings.ttfb_elapsed(), None);
    mark_at(&timings, "response_headers", t0 + ms(600));
    assert_eq!(timings.ttfb_elapsed(), Some(500.0));
}

#[test]
fn ttfb_prefers_upload_done_over_send_start() {
    let (timings, t0) = base();
    mark_at(&timings, "send_started", t0 + ms(100));
    mark_at(&timings, "upload_done", t0 + ms(250));
    mark_at(&timings, "response_headers", t0 + ms(600));
    assert_eq!(timings.ttfb_elapsed(), Some(350.0));
    let durations = timings.summary_durations();
    assert_eq!(durations.provider_ttfb_ms, Some(350.0));
}

#[test]
fn send_and_upload_marks_are_last_wins_for_retries() {
    // Attempt 1: send 70, upload 250 (connect + TLS), times out at 20 000.
    // Attempt 2: send 20 050, upload 20 350, responds at 29 600.
    // The summary must describe attempt 2; attempt 1's time is retry waste.
    let (timings, t0) = base();
    mark_at(&timings, "transform", t0 + ms(70));
    timings.remark("send_started", t0 + ms(70), |s| &mut s.send_started);
    timings.remark("upload_done", t0 + ms(250), |s| &mut s.upload_done);
    timings.add_retry_wasted(ms(20_000) - ms(70));
    timings.remark("send_started", t0 + ms(20_050), |s| &mut s.send_started);
    timings.remark("upload_done", t0 + ms(20_350), |s| &mut s.upload_done);
    mark_at(&timings, "response_headers", t0 + ms(29_600));
    timings.set_attempts(2);

    let durations = timings.summary_durations();
    assert_eq!(
        durations.upstream_upload_ms,
        Some(300.0),
        "final attempt upload"
    );
    assert_eq!(
        durations.provider_ttfb_ms,
        Some(9_250.0),
        "final attempt TTFB"
    );
    assert_eq!(durations.retry_wasted_ms, Some(19_930.0));
    assert_eq!(timings.attempts(), Some(2));
}

#[test]
fn retry_wasted_accumulates_across_attempts() {
    let (timings, _) = base();
    timings.add_retry_wasted(ms(300));
    timings.add_retry_wasted(ms(150));
    let durations = timings.summary_durations();
    assert_eq!(durations.retry_wasted_ms, Some(450.0));
    timings.emit_summary();
}

#[test]
fn queue_waits_accumulate_per_queue_and_stay_separate_from_retry_waste() {
    // A queued retried exchange: attempt 1 waits for a concurrency slot and a
    // rate-limit slot, attempt 2 (after a 429 backoff) only for a rate-limit slot.
    let (timings, t0) = base();
    mark_at(&timings, "transform", t0 + ms(10));
    timings.add_concurrency_wait(ms(40));
    timings.add_rate_limit_wait(ms(120));
    timings.add_retry_wasted(ms(1_000));
    timings.add_rate_limit_wait(ms(900));

    let durations = timings.summary_durations();
    assert_eq!(durations.concurrency_wait_ms, Some(40.0));
    assert_eq!(durations.rate_limit_wait_ms, Some(1_020.0));
    assert_eq!(durations.retry_wasted_ms, Some(1_000.0));
    timings.emit_summary();
}

#[test]
fn partial_slots_summarize_without_panic() {
    // Upstream connect failure: only body/db/transform/send filled.
    let (timings, t0) = base();
    mark_at(&timings, "body_read", t0 + ms(5));
    mark_at(&timings, "db_record", t0 + ms(25));
    mark_at(&timings, "send_started", t0 + ms(30));
    timings.set_ids(7, 42);

    let durations = timings.summary_durations();
    assert_eq!(durations.client_body_ms, Some(5.0));
    assert_eq!(durations.db_record_ms, Some(20.0));
    assert_eq!(durations.provider_ttfb_ms, None);
    assert_eq!(durations.stream_ms, None);
    assert_eq!(durations.total_ms, Some(30.0));
    timings.emit_summary();
    let slots = timings.slots.lock().unwrap();
    assert_eq!(slots.request_id, Some(7));
    assert_eq!(slots.chat_id, Some(42));
}

#[test]
fn set_ids_first_write_wins() {
    let (timings, _) = base();
    timings.set_ids(1, 2);
    timings.set_ids(9, 9);
    let slots = timings.slots.lock().unwrap();
    assert_eq!((slots.request_id, slots.chat_id), (Some(1), Some(2)));
}

#[test]
fn set_attempts_first_write_wins() {
    let (timings, _) = base();
    assert_eq!(timings.attempts(), None);
    timings.set_attempts(2);
    timings.set_attempts(7);
    assert_eq!(timings.attempts(), Some(2));
    timings.emit_summary();
}

#[test]
fn overwrite_attempts_is_last_wins() {
    // A decisions request sends once per provider. Each send loop calls
    // set_attempts (first write wins), so the first loop's count would stick;
    // the chain then overwrites it with the number of providers tried.
    let (timings, _) = base();
    timings.set_attempts(1);
    timings.set_attempts(1);
    assert_eq!(timings.attempts(), Some(1));
    timings.overwrite_attempts(2);
    assert_eq!(timings.attempts(), Some(2), "the chain's count replaces the loop's");
    timings.set_attempts(1);
    assert_eq!(timings.attempts(), Some(2), "a loop cannot undo the overwrite");
    timings.overwrite_attempts(3);
    assert_eq!(timings.attempts(), Some(3), "and a later overwrite wins too");
    timings.emit_summary();
}

#[test]
fn overwrite_attempts_records_zero_before_any_send() {
    // A request rejected before a provider is tried reports zero attempts.
    let (timings, _) = base();
    timings.overwrite_attempts(0);
    assert_eq!(timings.attempts(), Some(0));
    timings.emit_summary();
}
