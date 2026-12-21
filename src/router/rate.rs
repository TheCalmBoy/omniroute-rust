//! Per-provider rate limiting (parity: DEFAULT_API_LIMITS 60 RPM /
//! 350ms min interval / 6 concurrent in `open-sse/config/constants.ts`).

use dashmap::DashMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Window {
    hits: VecDeque<Instant>,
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
        let mut w = self.windows.entry(provider.to_string()).or_insert_with(|| Window { hits: VecDeque::new() });
        // drop hits older than 60s
        while let Some(front) = w.hits.front() {
            if now.duration_since(*front) > Duration::from_secs(60) {
                w.hits.pop_front();
            } else {
                break;
            }
        }
        if w.hits.len() >= rpm as usize {
            return false;
        }
        if let Some(last) = w.hits.back() {
            if now.duration_since(*last) < min_interval {
                return false;
            }
        }
        w.hits.push_back(now);
        true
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
        let Some(w) = self.windows.get(provider) else {
            return 0;
        };
        let mut wait_ms: u64 = 0;
        if w.hits.len() >= self.rpm() as usize {
            if let Some(oldest) = w.hits.front() {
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

impl RateLimiter {
    /// Queue-like wait for a rate slot (parity: the original's request queue
    /// waits up to `maxWaitMs` before failing the dispatch). Returns true and
    /// records the hit when a slot was acquired.
    pub async fn wait_permit(&self, provider: &str, max_wait: Duration) -> bool {
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            if self.allow(provider) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            // Sleep until the next release point instead of polling every
            // 15ms: a 30s wait used to burn ~1666 wakeups per candidate, and
            // a multi-candidate fallback stacks those serially.
            //
            // The sleep is capped by the *remaining budget*, not by a fixed
            // 1s: a hard cap made a 250ms wait run a full second (four times
            // the budget) and then wake ~30 times before giving up.
            let wait_ms = self.next_slot_ms(provider);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let sleep = Duration::from_millis(wait_ms.max(1)).min(remaining);
            if sleep.is_zero() {
                return false;
            }
            tokio::time::sleep(sleep).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_under_rpm() {
        let rl = RateLimiter::new();
        // min-interval 350ms means at most 2 quick hits are rejected after 1
        assert!(rl.allow("fast"));
        assert!(!rl.allow("fast"));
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
