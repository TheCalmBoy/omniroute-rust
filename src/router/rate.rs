//! Per-provider rate limiting (DEFAULT_API_LIMITS shape: 60 RPM / 6
//! concurrent; min interval defaults to 200ms by Pedro's 2026-12-22
//! call, not upstream's 350ms — see `config::DEFAULT_RATE_MIN_INTERVAL_MS`).

use dashmap::DashMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Window {
    hits: VecDeque<Instant>,
    /// FIFO ticket queue for `wait_permit`: only the head ticket may
    /// claim a slot, so waiters cannot thundering-herd/starve.
    queue: VecDeque<u64>,
    next_ticket: u64,
}

/// Hard cap on tracked provider windows. Keys are provider ids, but
/// they arrive via caller-influenced model strings on some paths, so
/// the map must not grow with distinct names forever.
const MAX_WINDOWS: usize = 4096;

pub struct RateLimiter {
    windows: DashMap<String, Window>,
    rpm: AtomicU64,
    min_interval_ms: AtomicU64,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::with_limits(crate::config::DEFAULT_RATE_RPM, crate::config::DEFAULT_RATE_MIN_INTERVAL_MS)
    }

    pub fn with_limits(rpm: u64, min_interval_ms: u64) -> Self {
        Self {
            windows: DashMap::new(),
            rpm: AtomicU64::new(rpm),
            min_interval_ms: AtomicU64::new(min_interval_ms),
        }
    }

    pub fn set_limits(&self, rpm: u64, min_interval_ms: u64) {
        self.rpm.store(rpm, Ordering::Relaxed);
        self.min_interval_ms.store(min_interval_ms, Ordering::Relaxed);
    }
    fn rpm(&self) -> u64 { self.rpm.load(Ordering::Relaxed) }
    fn min_interval(&self) -> Duration { Duration::from_millis(self.min_interval_ms.load(Ordering::Relaxed)) }

    /// True when the provider is below its requests-per-minute budget.
    pub fn allow(&self, provider: &str) -> bool {
        self.allow_hit(provider).is_some()
    }

    fn allow_hit(&self, provider: &str) -> Option<Instant> {
        let rpm = self.rpm();
        let min_interval = self.min_interval();
        let now = Instant::now();
        if !self.windows.contains_key(provider) && self.windows.len() >= MAX_WINDOWS {
            // Evict windows whose hits have all aged out first; if
            // every window is live, drop the stalest one. A dropped
            // window only resets that provider's pacing, it never
            // admits past the RPM of a retained window.
            self.windows.retain(|_, w| {
                w.hits
                    .back()
                    .is_some_and(|last| now.duration_since(*last) <= Duration::from_secs(60))
            });
            if self.windows.len() >= MAX_WINDOWS {
                if let Some(stalest) = self
                    .windows
                    .iter()
                    .min_by_key(|entry| entry.value().hits.back().copied())
                    .map(|entry| entry.key().clone())
                {
                    self.windows.remove(&stalest);
                }
            }
        }
        let mut w = self.windows.entry(provider.to_string()).or_insert_with(|| Window { hits: VecDeque::new(), queue: VecDeque::new(), next_ticket: 0 });
        // drop hits older than 60s
        while let Some(front) = w.hits.front() {
            if now.duration_since(*front) > Duration::from_secs(60) {
                w.hits.pop_front();
            } else {
                break;
            }
        }
        if rpm > 0 && w.hits.len() >= rpm as usize {
            return None;
        }
        if let Some(last) = w.hits.back() {
            if now.duration_since(*last) < min_interval {
                return None;
            }
        }
        w.hits.push_back(now);
        Some(now)
    }

    pub fn hit_count(&self, provider: &str) -> usize {
        // Prune on read: the dashboard's rpmWindowHits otherwise
        // reported hits from hours ago as current-window load.
        let now = Instant::now();
        match self.windows.get_mut(provider) {
            Some(mut w) => {
                while let Some(front) = w.hits.front() {
                    if now.duration_since(*front) > Duration::from_secs(60) {
                        w.hits.pop_front();
                    } else {
                        break;
                    }
                }
                w.hits.len()
            }
            None => 0,
        }
    }

    /// Milliseconds until this provider admits its next request (0 = now).
    ///
    /// The two blocking conditions are the RPM budget (the oldest hit must
    /// age out of the 60s window) and the min interval (the last hit must
    /// fall out of it). Waiting on the later of the two lets the caller sleep
    /// once instead of polling.
    pub fn next_slot_ms(&self, provider: &str) -> u64 {
        let now = Instant::now();
        let Some(mut w) = self.windows.get_mut(provider) else {
            return 0;
        };
        while w
            .hits
            .front()
            .is_some_and(|front| now.duration_since(*front) > Duration::from_secs(60))
        {
            w.hits.pop_front();
        }
        let mut wait_ms: u64 = 0;
        if self.rpm() > 0 && w.hits.len() >= self.rpm() as usize {
            // After an RPM cut, enough hits must age out to get below
            // the new cap, not just the oldest one.
            let excess = w.hits.len() - self.rpm() as usize;
            if let Some(oldest) = w.hits.get(excess) {
                let age = now.saturating_duration_since(*oldest);
                let release = Duration::from_secs(60).saturating_sub(age);
                wait_ms = wait_ms.max(release.as_millis() as u64);
            }
        }
        if let Some(last) = w.hits.back() {
            let since = now.saturating_duration_since(*last);
            if since < self.min_interval() {
                let release = self.min_interval() - since;
                wait_ms = wait_ms.max(release.as_millis() as u64);
            }
        }
        wait_ms
    }
}

/// One recorded rate hit. Refund removes exactly this hit —
/// the old `refund_last_hit` popped whichever request landed
/// last, erasing a sibling's spacing.
pub struct RatePermit {
    provider: String,
    hit: Instant,
}

impl RatePermit {
    /// The candidate took a rate slot but was then refused
    /// locally and never dispatched: give the slot back.
    pub fn refund(self, limiter: &RateLimiter) {
        if let Some(mut w) = limiter.windows.get_mut(&self.provider) {
            if let Some(pos) = w.hits.iter().position(|hit| *hit == self.hit) {
                w.hits.remove(pos);
            }
        }
    }
}

struct TicketGuard<'a> {
    windows: &'a DashMap<String, Window>,
    provider: String,
    ticket: u64,
}

impl Drop for TicketGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut w) = self.windows.get_mut(&self.provider) {
            w.queue.retain(|t| *t != self.ticket);
        }
    }
}

impl RateLimiter {
    /// Estimated wait for a *new* arrival to be admitted: the next
    /// slot release plus every waiter already queued ahead of it.
    /// `next_slot_ms` alone told lane truth a provider with ten
    /// queued waiters freed in one min-interval, so ordering/skip/
    /// Retry-After promised a slot ten requests away. Each queued
    /// waiter consumes one admission, spaced by the min interval
    /// and by the RPM window when that binds harder.
    pub fn queue_wait_ms(&self, provider: &str) -> u64 {
        let next = self.next_slot_ms(provider);
        let queued = self
            .windows
            .get(provider)
            .map(|w| w.queue.len() as u64)
            .unwrap_or(0);
        if queued == 0 {
            return next;
        }
        let interval = self.min_interval_ms.load(Ordering::Relaxed);
        let rpm = self.rpm();
        // Admissions ahead of a new arrival: the queued waiters.
        // They release at least `interval` apart, and at most `rpm`
        // per 60s window, so the last of them frees no sooner than
        // both spacings allow; the new arrival is one spacing later.
        let by_interval = queued.saturating_mul(interval);
        let by_rpm = queued.checked_div(rpm).unwrap_or(0).saturating_mul(60_000);
        next.saturating_add(by_interval.max(by_rpm))
    }

    /// Queue-like wait for a rate slot (parity: the original's request queue
    /// waits up to `maxWaitMs` before failing the dispatch). Returns true and
    /// records the hit when a slot was acquired.
    pub async fn wait_permit(&self, provider: &str, max_wait: Duration) -> Option<RatePermit> {
        // Fast path only when nobody is queued: a newcomer must not
        // steal the slot a waiter is about to claim.
        let queued = self
            .windows
            .get(provider)
            .is_some_and(|w| !w.queue.is_empty());
        if !queued {
            if let Some(hit) = self.allow_hit(provider) {
                return Some(RatePermit { provider: provider.to_string(), hit });
            }
        }
        let deadline = std::time::Instant::now() + max_wait;
        let ticket = {
            let mut w = self.windows.entry(provider.to_string()).or_insert_with(|| Window {
                hits: VecDeque::new(),
                queue: VecDeque::new(),
                next_ticket: 0,
            });
            w.next_ticket = w.next_ticket.wrapping_add(1);
            let ticket = w.next_ticket;
            w.queue.push_back(ticket);
            ticket
        };
        // RAII: cancelling this future (client disconnect) drops
        // the guard and removes the ticket; a leaked head ticket
        // wedged every later waiter behind a dead queue.
        let _ticket_guard = TicketGuard {
            windows: &self.windows,
            provider: provider.to_string(),
            ticket,
        };
        loop {
            let is_head = self
                .windows
                .get(provider)
                .is_some_and(|w| w.queue.front() == Some(&ticket));
            if is_head {
                if let Some(hit) = self.allow_hit(provider) {
                    return Some(RatePermit { provider: provider.to_string(), hit });
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            let wait_ms = if is_head {
                self.next_slot_ms(provider).max(1)
            } else {
                10
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            let sleep = Duration::from_millis(wait_ms).min(remaining);
            if sleep.is_zero() {
                return None;
            }
            tokio::time::sleep(sleep).await;
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_default_is_200ms() {
        // Pedro's call 2026-12-22: 350ms -> 200ms. Every default
        // surface (config, settings, egress, circuit constant)
        // reads this one constant.
        assert_eq!(crate::config::DEFAULT_RATE_MIN_INTERVAL_MS, 200);
        assert_eq!(RateLimiter::new().min_interval(), Duration::from_millis(200));
    }

    #[test]
    fn allows_under_rpm() {
        let rl = RateLimiter::new();
        // The default min interval rejects an immediate second hit.
        assert!(rl.allow("fast"));
        assert!(!rl.allow("fast"));
    }

    #[test]
    fn queue_wait_counts_waiters_ahead_of_a_new_arrival() {
        let rl = RateLimiter::with_limits(60, 200);
        assert!(rl.allow("p"));
        // One interval until the next slot, nobody queued.
        assert!(rl.queue_wait_ms("p") > 0 && rl.queue_wait_ms("p") <= 200);
        // Queue two waiters behind the interval; a new arrival
        // frees after theirs, not at the next slot.
        {
            let mut w = rl.windows.get_mut("p").unwrap();
            w.queue.push_back(1);
            w.queue.push_back(2);
        }
        assert!(
            rl.queue_wait_ms("p") > 400,
            "queued waiters must push the new arrival out: {}",
            rl.queue_wait_ms("p")
        );
        assert_eq!(rl.queue_wait_ms("other"), 0);
    }

    #[test]
    fn windows_are_bounded() {
        let rl = RateLimiter::with_limits(60, 0);
        for i in 0..(MAX_WINDOWS + 100) {
            rl.allow(&format!("provider-{i}"));
        }
        assert!(rl.windows.len() <= MAX_WINDOWS, "{}", rl.windows.len());
    }

    #[test]
    fn counts_hits() {
        let rl = RateLimiter::new();
        rl.allow("p");
        assert_eq!(rl.hit_count("p"), 1);
        assert_eq!(rl.hit_count("other"), 0);
    }
}

#[cfg(test)]
mod roxy3_tests {
    use super::*;
    #[test]
    fn rpm_zero_is_unlimited_not_permanent_refusal() {
        let limiter = RateLimiter::with_limits(0, 0);
        assert!(limiter.allow("p"));
        assert!(limiter.allow("p"));
        assert_eq!(limiter.next_slot_ms("p"), 0);
    }
    #[tokio::test]
    async fn refund_removes_exact_hit_not_last() {
        let limiter = RateLimiter::with_limits(60, 40);
        let first = limiter.wait_permit("p", Duration::ZERO).await.expect("first");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _second = limiter.wait_permit("p", Duration::ZERO).await.expect("second");
        // Refunding the first (local refusal) must not erase the
        // second request's hit or its min-interval spacing.
        first.refund(&limiter);
        assert_eq!(limiter.hit_count("p"), 1);
        assert!(limiter.wait_permit("p", Duration::ZERO).await.is_none(),
            "second hit still spaces the next arrival");
    }

    #[tokio::test]
    async fn cancelled_waiter_ticket_does_not_wedge_queue() {
        let limiter = std::sync::Arc::new(RateLimiter::with_limits(60, 60));
        assert!(limiter.wait_permit("p", Duration::ZERO).await.is_some());
        let waiter = {
            let limiter = limiter.clone();
            tokio::spawn(async move { limiter.wait_permit("p", Duration::from_secs(30)).await })
        };
        tokio::time::sleep(Duration::from_millis(15)).await;
        waiter.abort();
        let _ = waiter.await;
        // Ticket gone: queue wait is one interval, not a leaked
        // head ticket plus spacing, and a later waiter is admitted.
        assert!(limiter.queue_wait_ms("p") <= 60, "{}", limiter.queue_wait_ms("p"));
        assert!(limiter.wait_permit("p", Duration::from_secs(2)).await.is_some());
    }
}
