//! Client-side rate limiting for upstream sends: a sliding-window limit
//! (`requests` per `perSeconds`) with a FIFO queue, plus a reactive cooldown
//! that slows the proxy down after an upstream `429`.
//!
//! Every upstream send — retries included — takes a slot through
//! [`RateLimiter::acquire`], which returns once the send is allowed and has been
//! recorded in the window. A request that would exceed the limit is queued
//! instead of proxied right away, and goes out as soon as the limit allows.
//!
//! An upstream `429` is reported through [`RateLimiter::penalize`]: the limiter
//! pauses for a cooldown that grows with every consecutive `429` (any other
//! response ends the streak), so queued and retried requests are held back —
//! the proxy's rate drops until the provider stops throttling.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

/// Cooldown after the first consecutive upstream `429`; doubles per further one.
const BACKOFF_BASE: Duration = Duration::from_secs(1);
/// Upper bound for the cooldown, an honoured `retry-after` hint included.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// `429` responses retried per client request before the next `429` is passed
/// through to the client.
pub const MAX_RATE_LIMIT_RETRIES: u32 = 2;

#[derive(Default)]
struct State {
    /// Send times of the requests inside the current window, oldest first.
    sent: VecDeque<Instant>,
    /// While set, no send is allowed before this instant (`429` cooldown).
    paused_until: Option<Instant>,
    /// Consecutive `429`s with no other upstream response in between.
    consecutive_throttles: u32,
}

/// Sliding-window rate limiter with a FIFO wait queue and a `429` cooldown.
pub struct RateLimiter {
    max_requests: usize,
    window: Duration,
    /// Guarded by a std mutex; never held across an `.await`.
    state: Mutex<State>,
    /// FIFO turnstile: only the head-of-line waiter polls the window, everyone
    /// else queues here. tokio's mutex grants the turn in arrival order, so
    /// slots are handed out fairly and late arrivals cannot jump the queue.
    turn: tokio::sync::Mutex<()>,
}

impl RateLimiter {
    /// Allows at most `max_requests` sends within any window of `window`.
    pub fn new(max_requests: usize, window: Duration) -> Self {
        Self {
            max_requests,
            window,
            state: Mutex::new(State::default()),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// Waits until an upstream send is allowed, records it in the window, and
    /// returns how long the caller was queued (zero when it could go out at once).
    pub async fn acquire(&self) -> Duration {
        let queued_at = Instant::now();
        // The turn is deliberately held across the awaits below: its holder is
        // the only task polling the window, so every waiter gets the next free
        // slot in arrival order. This cannot deadlock — `state` is the only
        // lock taken while holding the turn, and it is never held across an await.
        let _turn = self.turn.lock().await;
        while let Some(wait) = self.delay_until_allowed() {
            tokio::time::sleep(wait).await;
        }
        queued_at.elapsed()
    }

    /// How long the caller must still wait, or `None` when the send is allowed
    /// right now (and has been recorded in the window).
    fn delay_until_allowed(&self) -> Option<Duration> {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        while state
            .sent
            .front()
            .is_some_and(|sent_at| now.duration_since(*sent_at) >= self.window)
        {
            state.sent.pop_front();
        }
        if let Some(until) = state.paused_until {
            if until > now {
                return Some(until - now);
            }
            state.paused_until = None;
        }
        if state.sent.len() < self.max_requests {
            state.sent.push_back(now);
            return None;
        }
        // Window full: the next slot frees when its oldest send leaves it.
        let oldest = state
            .sent
            .front()
            .expect("a full window has an oldest send");
        Some(self.window - now.duration_since(*oldest))
    }

    /// Records an upstream `429` and pauses the limiter. The cooldown starts at
    /// 1 s and doubles per consecutive `429` (capped at 30 s); `retry_after` —
    /// the provider's `retry-after` hint, if any — is a lower bound. Returns the
    /// applied cooldown.
    pub fn penalize(&self, retry_after: Option<Duration>) -> Duration {
        let mut state = self.state.lock().unwrap();
        state.consecutive_throttles = state.consecutive_throttles.saturating_add(1);
        let grown =
            BACKOFF_BASE.saturating_mul(2u32.saturating_pow(state.consecutive_throttles - 1));
        let backoff = grown.max(retry_after.unwrap_or_default()).min(BACKOFF_MAX);
        let until = Instant::now() + backoff;
        state.paused_until = Some(
            state
                .paused_until
                .map_or(until, |current| current.max(until)),
        );
        backoff
    }

    /// Records a non-`429` upstream response: the next `429` starts over from
    /// the base cooldown.
    pub fn reset(&self) {
        self.state.lock().unwrap().consecutive_throttles = 0;
    }
}

/// Parses a `retry-after` header value into a duration. Accepts delta-seconds
/// (`3`), optionally with a unit suffix (`1.5s`, `1500ms`); HTTP-date values
/// and anything else unparsable yield `None`.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    let (number, millis) = if let Some(rest) = value.strip_suffix("ms") {
        (rest, true)
    } else if let Some(rest) = value.strip_suffix('s') {
        (rest, false)
    } else {
        (value, false)
    };
    let seconds: f64 = number.trim().parse().ok()?;
    let seconds = if millis { seconds / 1000.0 } else { seconds };
    Duration::try_from_secs_f64(seconds).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    fn millis(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    /// Runs `acquire` on its own task, so the test stays free to act (and
    /// advance time) while the send is queued.
    fn spawn_acquire(limiter: &Arc<RateLimiter>) -> tokio::task::JoinHandle<Duration> {
        let limiter = Arc::clone(limiter);
        tokio::spawn(async move { limiter.acquire().await })
    }

    /// Lets every spawned waiter run until it is parked on its wait.
    async fn let_waiters_park() {
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn burst_up_to_the_limit_goes_out_immediately() {
        let limiter = RateLimiter::new(3, secs(1));
        for _ in 0..3 {
            assert_eq!(limiter.acquire().await, Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn window_slides_with_each_send_and_waiters_keep_arrival_order() {
        // 2 per second: the sends at t=0 and t=0.5 free their slots at t=1 and
        // t=1.5 — a fixed 1 s window would release both at t=1.
        let limiter = Arc::new(RateLimiter::new(2, secs(1)));
        assert_eq!(limiter.acquire().await, Duration::ZERO);
        tokio::time::advance(millis(500)).await;
        assert_eq!(limiter.acquire().await, Duration::ZERO);
        let third = spawn_acquire(&limiter);
        let fourth = spawn_acquire(&limiter);
        let_waiters_park().await;
        assert_eq!(
            third.await.unwrap(),
            secs(1) - millis(500),
            "the first waiter takes the slot freed at t=1"
        );
        assert_eq!(
            fourth.await.unwrap(),
            secs(1),
            "the second waiter takes the slot freed at t=1.5"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn window_refills_after_it_slides() {
        // 1 per second: a third consecutive send is again immediate at t=2.
        let limiter = Arc::new(RateLimiter::new(1, secs(1)));
        assert_eq!(limiter.acquire().await, Duration::ZERO);
        assert_eq!(spawn_acquire(&limiter).await.unwrap(), secs(1));
        tokio::time::advance(secs(1)).await;
        assert_eq!(limiter.acquire().await, Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn consecutive_429s_grow_the_cooldown_up_to_the_cap() {
        let limiter = RateLimiter::new(10, secs(1));
        assert_eq!(limiter.penalize(None), secs(1));
        assert_eq!(limiter.penalize(None), secs(2));
        assert_eq!(limiter.penalize(None), secs(4));
        assert_eq!(limiter.penalize(None), secs(8));
        assert_eq!(limiter.penalize(None), secs(16));
        assert_eq!(limiter.penalize(None), secs(30), "32 s is capped");
        assert_eq!(limiter.penalize(None), secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_pauses_sends_even_when_the_window_has_room() {
        let limiter = RateLimiter::new(10, secs(1));
        limiter.penalize(None);
        assert_eq!(limiter.acquire().await, secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_extends_the_wait_of_a_send_already_queued() {
        let limiter = Arc::new(RateLimiter::new(1, secs(1)));
        assert_eq!(limiter.acquire().await, Duration::ZERO);
        let queued = spawn_acquire(&limiter); // waiting for its slot at t=1
        let_waiters_park().await;
        tokio::time::advance(millis(500)).await;
        limiter.penalize(None); // t=0.5: paused until t=1.5
        assert_eq!(
            queued.await.unwrap(),
            secs(1) + millis(500),
            "the queued send re-checks the cooldown when its window slot frees"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn other_response_resets_the_cooldown_streak() {
        let limiter = RateLimiter::new(10, secs(1));
        limiter.penalize(None);
        assert_eq!(limiter.penalize(None), secs(2));
        limiter.reset();
        assert_eq!(limiter.penalize(None), secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_is_a_lower_bound_and_is_capped() {
        let limiter = RateLimiter::new(10, secs(1));
        assert_eq!(
            limiter.penalize(Some(secs(5))),
            secs(5),
            "a longer hint beats the base cooldown"
        );
        assert_eq!(
            limiter.penalize(Some(secs(1))),
            secs(2),
            "a longer streak cooldown beats the hint"
        );
        assert_eq!(
            limiter.penalize(Some(secs(600))),
            secs(30),
            "the hint is capped"
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_unit_suffixes() {
        assert_eq!(parse_retry_after("3"), Some(secs(3)));
        assert_eq!(parse_retry_after("1.5s"), Some(millis(1500)));
        assert_eq!(parse_retry_after("1500ms"), Some(millis(1500)));
        assert_eq!(parse_retry_after(" 2 "), Some(secs(2)));
    }

    #[test]
    fn retry_after_rejects_dates_negatives_and_garbage() {
        for value in [
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "-1",
            "soon",
            "",
            "1e300",
            "inf",
        ] {
            assert_eq!(parse_retry_after(value), None, "{value:?}");
        }
    }
}
