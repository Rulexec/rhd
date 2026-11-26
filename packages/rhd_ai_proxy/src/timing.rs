//! Per-request exchange timing: phase boundary capture, DEBUG milestone lines,
//! and a one-line INFO summary per proxied request.
//!
//! One [`ExchangeTimings`] instance is created per request in the proxy handler
//! and shared (via `Arc`) with the request-body upload hook and the response
//! relay task. Phase boundaries are recorded as `Instant`s; the summary computes
//! sequential per-phase durations (each phase measured from the previous
//! boundary) plus the provider time-to-first-byte. Missing boundaries render as
//! `None` so failure paths (e.g. upstream connect error) still summarize.
//!
//! Most slots are first-mark-wins; `send_started`/`upload_done` are last-wins
//! so a retried exchange describes the attempt that produced the response,
//! with the abandoned attempts' time accumulated in `retry_wasted`. Time spent
//! queued before a send (concurrency cap, rate limit) accumulates separately
//! in `concurrency_wait` / `rate_limit_wait`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Phase boundary slots filled during one proxied request exchange.
/// Most slots are first-mark-wins; `send_started`/`upload_done` are last-wins
/// (retried attempts overwrite them). The `Duration` slots are accumulators.
#[derive(Default)]
struct TimingSlots {
    body_read: Option<Instant>,
    db_record: Option<Instant>,
    transform: Option<Instant>,
    send_started: Option<Instant>,
    upload_done: Option<Instant>,
    response_headers: Option<Instant>,
    first_chunk: Option<Instant>,
    stream_done: Option<Instant>,
    db_persist: Option<Instant>,
    /// Total time queued for a free in-flight slot (`proxy.maxConcurrentRequests`).
    concurrency_wait: Option<Duration>,
    /// Total time queued for a rate-limit slot (`proxy.rateLimit`).
    rate_limit_wait: Option<Duration>,
    /// Total time burned on aborted retry attempts (timeouts + transport errors).
    retry_wasted: Option<Duration>,
    attempts: Option<u32>,
    request_id: Option<i64>,
    chat_id: Option<i64>,
}

/// Shared timing state for one proxied request exchange.
pub struct ExchangeTimings {
    request_received: Instant,
    slots: Mutex<TimingSlots>,
}

/// Per-phase durations in milliseconds, computed from consecutive boundaries.
/// `None` when a boundary was never reached (request failed earlier).
#[derive(Debug, Default, PartialEq)]
pub struct SummaryDurations {
    pub client_body_ms: Option<f64>,
    pub db_record_ms: Option<f64>,
    pub transform_ms: Option<f64>,
    /// Total time queued for a free in-flight slot, all attempts added up.
    pub concurrency_wait_ms: Option<f64>,
    /// Total time queued for a rate-limit slot (window full or 429 cooldown),
    /// all attempts added up.
    pub rate_limit_wait_ms: Option<f64>,
    /// Time burned on aborted retry attempts (each attempt's full duration,
    /// including its connect/TLS/upload).
    pub retry_wasted_ms: Option<f64>,
    /// Final attempt's `send()` → request body handed to the upstream socket
    /// (includes connect/TLS on a pool miss).
    pub upstream_upload_ms: Option<f64>,
    /// Final attempt's request fully uploaded → first response byte (headers).
    /// Falls back to `send()` start for empty-bodied requests. The pure
    /// "provider has my request, when does it answer?" number.
    pub provider_ttfb_ms: Option<f64>,
    pub first_chunk_ms: Option<f64>,
    pub stream_ms: Option<f64>,
    pub db_persist_ms: Option<f64>,
    /// t0 to the latest reached boundary.
    pub total_ms: Option<f64>,
}

fn elapsed_ms(from: Instant, to: Instant) -> f64 {
    to.duration_since(from).as_secs_f64() * 1000.0
}

impl ExchangeTimings {
    /// Creates the shared timing state, recording t0 (request received).
    pub fn start() -> Arc<Self> {
        Arc::new(Self {
            request_received: Instant::now(),
            slots: Mutex::new(TimingSlots::default()),
        })
    }

    /// t0 of the exchange, as passed to [`LoggingContext::started`].
    pub(crate) fn request_received(&self) -> Instant {
        self.request_received
    }

    /// Marks the request body as fully read from the client.
    pub fn mark_body_read(&self) {
        self.mark("body_read", Instant::now(), |s| &mut s.body_read);
    }

    /// Marks the inline pre-forward logging (`start_logging`) as done.
    pub fn mark_db_record(&self) {
        self.mark("db_record", Instant::now(), |s| &mut s.db_record);
    }

    /// Marks the request transform (`inject_extra_body`) as done.
    pub fn mark_transform(&self) {
        self.mark("transform", Instant::now(), |s| &mut s.transform);
    }

    /// Marks the moment the upstream request is handed to `send()`.
    /// Last-wins: retried attempts overwrite, so downstream durations describe
    /// the attempt that produced the response.
    pub fn mark_send_started(&self) {
        self.remark("send_started", Instant::now(), |s| &mut s.send_started);
    }

    /// Marks the request body as handed to the upstream connection. Called from
    /// the wrapped body stream when reqwest first polls it; the single-chunk
    /// body makes yield time approximate write-to-socket time. Includes
    /// connection establishment (connect + TLS) when the pool had no live
    /// connection. Last-wins: retried attempts overwrite.
    pub fn mark_upload_done(&self) {
        self.remark("upload_done", Instant::now(), |s| &mut s.upload_done);
    }

    /// Marks response headers received (`send()` resolved).
    pub fn mark_response_headers(&self) {
        self.mark(
            "response_headers",
            Instant::now(),
            |s| &mut s.response_headers,
        );
    }

    /// Marks the first response body chunk received.
    pub fn mark_first_chunk(&self) {
        self.mark("first_chunk", Instant::now(), |s| &mut s.first_chunk);
    }

    /// Marks the response stream end.
    pub fn mark_stream_done(&self) {
        self.mark("stream_done", Instant::now(), |s| &mut s.stream_done);
    }

    /// Marks the response persistence (`complete_request`) as done.
    pub fn mark_db_persist(&self) {
        self.mark("db_persist", Instant::now(), |s| &mut s.db_persist);
    }

    /// Records the logging outcome ids for summary context.
    pub fn set_ids(&self, request_id: i64, chat_id: i64) {
        let mut slots = self.slots.lock().unwrap();
        slots.request_id.get_or_insert(request_id);
        slots.chat_id.get_or_insert(chat_id);
    }

    /// Records how many upstream attempts the exchange needed (1 = no retry).
    /// First write wins, like every timing slot.
    ///
    /// `send_started`/`upload_done` are last-wins, so a retried exchange
    /// reports `provider_ttfb_ms`/`upstream_upload_ms` for the attempt that
    /// produced the response; the abandoned attempts' time accumulates in
    /// `retry_wasted_ms`.
    pub fn set_attempts(&self, attempts: u32) {
        let mut slots = self.slots.lock().unwrap();
        slots.attempts.get_or_insert(attempts);
    }

    /// Overwrites the attempt count (last-wins). Used once a request that ran
    /// several upstream send loops finishes — the decisions chain sends once
    /// per provider — so the summary reports the attempts of the whole request
    /// rather than those of the first loop.
    pub fn overwrite_attempts(&self, attempts: u32) {
        self.slots.lock().unwrap().attempts = Some(attempts);
    }

    /// Number of upstream attempts recorded for this exchange.
    pub fn attempts(&self) -> Option<u32> {
        self.slots.lock().unwrap().attempts
    }

    /// Time from the request being fully sent (upload done; falls back to the
    /// `send()` start for empty-bodied requests) to the first response byte
    /// (headers), in ms — measured on the attempt that produced the response.
    pub fn ttfb_elapsed(&self) -> Option<f64> {
        let slots = self.slots.lock().unwrap();
        let start = slots.upload_done.or(slots.send_started)?;
        Some(elapsed_ms(start, slots.response_headers?))
    }

    /// Accumulates time burned on an aborted retry attempt (the attempt's full
    /// duration, from its `send()` call to the abort).
    pub fn add_retry_wasted(&self, wasted: Duration) {
        self.accumulate("retry_wasted", wasted, |s| &mut s.retry_wasted);
    }

    /// Accumulates time spent queued for a free in-flight slot.
    pub fn add_concurrency_wait(&self, wait: Duration) {
        self.accumulate("concurrency_wait", wait, |s| &mut s.concurrency_wait);
    }

    /// Accumulates time spent queued for a rate-limit slot.
    pub fn add_rate_limit_wait(&self, wait: Duration) {
        self.accumulate("rate_limit_wait", wait, |s| &mut s.rate_limit_wait);
    }

    /// Adds `duration` to one accumulator slot and emits the DEBUG milestone
    /// line with the time since t0.
    fn accumulate(
        &self,
        phase: &'static str,
        duration: Duration,
        get: impl FnOnce(&mut TimingSlots) -> &mut Option<Duration>,
    ) {
        let since_start = {
            let mut slots = self.slots.lock().unwrap();
            let total = get(&mut slots).get_or_insert(Duration::ZERO);
            *total += duration;
            elapsed_ms(self.request_received, Instant::now())
        };
        tracing::debug!(
            phase,
            added_ms = duration.as_secs_f64() * 1000.0,
            since_start_ms = since_start,
            "exchange phase"
        );
    }

    /// Records one boundary slot (first mark wins) and emits the DEBUG
    /// milestone line with the elapsed time since t0.
    fn mark(
        &self,
        phase: &'static str,
        now: Instant,
        get: impl FnOnce(&mut TimingSlots) -> &mut Option<Instant>,
    ) {
        let since_start = {
            let mut slots = self.slots.lock().unwrap();
            let slot = get(&mut slots);
            if slot.is_some() {
                return;
            }
            *slot = Some(now);
            elapsed_ms(self.request_received, now)
        };
        tracing::debug!(phase, since_start_ms = since_start, "exchange phase");
    }

    /// Records one boundary slot, overwriting any previous mark (last-wins)
    /// and emitting the DEBUG milestone line. Used by the per-attempt
    /// `send_started`/`upload_done` marks so retried exchanges describe the
    /// attempt that produced the response.
    fn remark(
        &self,
        phase: &'static str,
        now: Instant,
        get: impl FnOnce(&mut TimingSlots) -> &mut Option<Instant>,
    ) {
        let since_start = {
            let mut slots = self.slots.lock().unwrap();
            *get(&mut slots) = Some(now);
            elapsed_ms(self.request_received, now)
        };
        tracing::debug!(phase, since_start_ms = since_start, "exchange phase");
    }

    /// Computes the per-phase durations from consecutive boundaries.
    pub fn summary_durations(&self) -> SummaryDurations {
        let slots = self.slots.lock().unwrap();
        let phase = |from: Option<Instant>, to: Option<Instant>| -> Option<f64> {
            Some(elapsed_ms(from?, to?))
        };
        let boundaries = [
            slots.body_read,
            slots.db_record,
            slots.transform,
            slots.send_started,
            slots.upload_done,
            slots.response_headers,
            slots.first_chunk,
            slots.stream_done,
            slots.db_persist,
        ];
        let latest = boundaries.iter().flatten().max();
        SummaryDurations {
            client_body_ms: phase(Some(self.request_received), slots.body_read),
            db_record_ms: phase(slots.body_read, slots.db_record),
            transform_ms: phase(slots.db_record, slots.transform),
            concurrency_wait_ms: slots.concurrency_wait.map(|d| d.as_secs_f64() * 1000.0),
            rate_limit_wait_ms: slots.rate_limit_wait.map(|d| d.as_secs_f64() * 1000.0),
            retry_wasted_ms: slots.retry_wasted.map(|d| d.as_secs_f64() * 1000.0),
            // send_started/upload_done are last-wins: these describe the final
            // attempt; the abandoned attempts' time lives in retry_wasted_ms.
            upstream_upload_ms: phase(slots.send_started, slots.upload_done),
            provider_ttfb_ms: phase(
                slots.upload_done.or(slots.send_started),
                slots.response_headers,
            ),
            first_chunk_ms: phase(slots.response_headers, slots.first_chunk),
            stream_ms: phase(slots.response_headers, slots.stream_done),
            db_persist_ms: phase(slots.stream_done, slots.db_persist),
            total_ms: latest.map(|end| elapsed_ms(self.request_received, *end)),
        }
    }

    /// Emits the one-line INFO summary for the exchange. Safe to call with any
    /// subset of boundaries filled; unreached phases render as `None`.
    pub fn emit_summary(&self) {
        let durations = self.summary_durations();
        let (request_id, chat_id, attempts) = {
            let slots = self.slots.lock().unwrap();
            (slots.request_id, slots.chat_id, slots.attempts)
        };
        tracing::info!(
            request_id,
            chat_id,
            attempts,
            client_body_ms = durations.client_body_ms,
            db_record_ms = durations.db_record_ms,
            transform_ms = durations.transform_ms,
            concurrency_wait_ms = durations.concurrency_wait_ms,
            rate_limit_wait_ms = durations.rate_limit_wait_ms,
            retry_wasted_ms = durations.retry_wasted_ms,
            upstream_upload_ms = durations.upstream_upload_ms,
            provider_ttfb_ms = durations.provider_ttfb_ms,
            first_chunk_ms = durations.first_chunk_ms,
            stream_ms = durations.stream_ms,
            db_persist_ms = durations.db_persist_ms,
            total_ms = durations.total_ms,
            "exchange timing"
        );
    }
}

#[cfg(test)]
mod timing_tests;
