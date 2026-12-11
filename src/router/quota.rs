//! Per-account quota emulation: bounded counters, configurable windows.
//!
//! This module answers two questions before a request is dispatched:
//! "does this account still have budget?" ([`QuotaTracker::check`]) and
//! "charge one request against it" ([`QuotaTracker::acquire`] -> [`Permit`],
//! settled with `Permit::release`, which is where token usage lands).
//!
//! Layout mirrors the operator's contract:
//!
//! * [`LimitSet`] carries the ten contracted limits (RPS/TPS/RPM/TPM/RPH/TPH/
//!   RPW/TPW/RPMONTH/TPMONTH) plus RPD/TPD: the contract's fixed daily window
//!   test needs a day-sized limit, and no contracted field models one. Both
//!   extra fields are serde-defaulted, so the contracted document shape keeps
//!   parsing unchanged.
//!
//!   Every limit is optional; an empty set means the provider is
//!   unconfigured and therefore always allowed, which is the fail-open
//!   behaviour of `src/lib/quota/quotaScheduler.ts:50-54@v3.8.55`.
//! * [`LimitWindows`] picks a [`WindowMode`] per limit: `Rolling` (last N
//!   seconds) or `Fixed { anchor_minute, anchor_weekday }` (a calendar bucket
//!   offset by the anchor, the same "grid keyed by window start" model as
//!   `src/lib/quota/providerQuotaState.ts:11-12@v3.8.55`, computed the way
//!   `:64-66@v3.8.55` does). `anchor_weekday` pins the weekly grid to a real
//!   weekday ("resets Monday 09:00"); absent keeps the epoch-anchored grid, so
//!   documents written before it existed bucket exactly as they did.
//! * [`QuotaLimits`] holds provider defaults plus per-account overrides and is
//!   persisted atomically to `$DATA_DIR/quota-limits.json`.
//! * [`QuotaTracker`] keeps *bounded* counters per account: no event log, no
//!   per-request timestamp vector. Rings of 60 one-second, 60 one-minute,
//!   24 hourly and 7 daily buckets plus one monthly counter cover every
//!   configured limit, separately for requests and tokens (each limit owns its
//!   own ring, so request and token budgets cannot drift into each other).
//!
//! Time is always injected (`now_ms: u64`) — nothing in the accounting path
//! calls the clock itself, the same discipline as
//! `open-sse/services/combo/quotaShareInflight.ts:196-198@v3.8.55`.
//!
//! Chart of which storage backs which limit:
//!
//! ```text
//! limit       window    rolling storage            fixed storage
//! rps/tps     1s        1 one-second bucket        1 bucket of 1s, anchored
//! rpm/tpm     1m        60 one-second buckets      1 bucket of 60s
//! rph/tph     1h        60 one-minute buckets      1 bucket of 3600s
//! rpd/tpd     1d        24 hourly buckets          1 bucket of 1d
//! rpw/tpw     7d        7 daily buckets            1 bucket of 7d
//! rp/tp_month 1 month   1 monthly counter          1 month cycle, day anchored
//! ```
//!
//! Deliberate divergences from upstream, all documented in place:
//!
//! * A fixed window rolls over at `now >= window_end`; upstream compares
//!   `now > windowReset` (`src/lib/quota/providerQuotaState.ts:86@v3.8.55`),
//!   which keeps the first instant of a new bucket charged to the old one.
//! * Monthly limits are UTC calendar months (optionally day-anchored), not the
//!   fixed 30-day window upstream uses (`src/lib/quota/dimensions.ts:74@v3.8.55`).
//! * In-flight is capped at 1 whenever RPS or TPS exists, with no per-request
//!   lease vector; the bound comes from the cap rather than from an expiry
//!   queue (`open-sse/services/combo/quotaShareInflight.ts:233@v3.8.55`).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use serde::{Deserialize, Serialize};

/// File (under `$DATA_DIR`) holding the [`QuotaLimits`] document.
pub const FILE_NAME: &str = "quota-limits.json";

/// Wall clock in epoch milliseconds.
///
/// Only used by the conveniences that do not take an explicit `now_ms`
/// (`Permit::release`, `Permit::drop`); every accounting decision accepts an
/// injected timestamp so tests never depend on the clock.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// How a limit's window is measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowMode {
    /// Trailing window ending at "now".
    #[default]
    Rolling,
    /// Calendar bucket of the limit's natural size, offset by the anchor.
    ///
    /// For sub-monthly limits `anchor_minute` is minutes past UTC midnight
    /// (540 = 09:00 UTC, and the 09:00 boundary repeats for every window
    /// size). For monthly limits it is read as a day-of-month, clamped to
    /// 1..=28 so every month has that day.
    #[serde(rename_all = "camelCase")]
    Fixed {
        #[serde(alias = "anchor_minute")]
        anchor_minute: u32,
        /// Weekday a **weekly** bucket starts on (0 = Sunday, 6 = Saturday).
        ///
        /// Without it the 7-day grid is anchored at the epoch, which was a
        /// Thursday: "resets Monday 09:00" was not expressible. Absent keeps
        /// that epoch grid, so every document written before this field
        /// existed parses and buckets exactly as it did. Ignored by every
        /// window size other than [`Window::Week`].
        #[serde(default, alias = "anchor_weekday")]
        anchor_weekday: Option<u8>,
    },
}

/// Per-limit window selection, parallel to the fields of [`LimitSet`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitWindows {
    pub rps: WindowMode,
    pub tps: WindowMode,
    pub rpm: WindowMode,
    pub tpm: WindowMode,
    pub rph: WindowMode,
    pub tph: WindowMode,
    pub rpd: WindowMode,
    pub tpd: WindowMode,
    pub rpw: WindowMode,
    pub tpw: WindowMode,
    pub rp_month: WindowMode,
    pub tp_month: WindowMode,
}

/// Budgets for one provider default or one account override.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitSet {
    pub rps: Option<u64>,
    pub tps: Option<u64>,
    pub rpm: Option<u64>,
    pub tpm: Option<u64>,
    pub rph: Option<u64>,
    pub tph: Option<u64>,
    /// Daily budgets. The design contract enumerates the other ten limits; a
    /// fixed daily window anchored at 09:00 is only expressible with a day
    /// sized limit, so RPD/TPD exist as an additive extension (serde default,
    /// absent = unset).
    pub rpd: Option<u64>,
    pub tpd: Option<u64>,
    pub rpw: Option<u64>,
    pub tpw: Option<u64>,
    #[serde(alias = "rp_month")]
    pub rp_month: Option<u64>,
    #[serde(alias = "tp_month")]
    pub tp_month: Option<u64>,
    /// Window mode for each limit above; absent means [`WindowMode::Rolling`].
    pub windows: LimitWindows,
}

impl LimitSet {
    /// True when no budget is configured (everything allowed).
    pub fn is_empty(&self) -> bool {
        self.rps.is_none()
            && self.tps.is_none()
            && self.rpm.is_none()
            && self.tpm.is_none()
            && self.rph.is_none()
            && self.tph.is_none()
            && self.rpd.is_none()
            && self.tpd.is_none()
            && self.rpw.is_none()
            && self.tpw.is_none()
            && self.rp_month.is_none()
            && self.tp_month.is_none()
    }
}

/// The persisted quota document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuotaLimits {
    /// Provider-level defaults, keyed by provider id.
    pub provider_defaults: HashMap<String, LimitSet>,
    /// Per-account budgets, keyed by account connection id.
    pub accounts: HashMap<String, LimitSet>,
    /// Suggested wait for a caller that got [`Verdict::Busy`].
    pub queue_wait_ms: u64,
}

impl Default for QuotaLimits {
    fn default() -> Self {
        Self {
            provider_defaults: HashMap::new(),
            accounts: HashMap::new(),
            queue_wait_ms: 5_000,
        }
    }
}

impl QuotaLimits {
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join(FILE_NAME)
    }

    /// Load the document; a missing or unreadable file means "no limits".
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(Self::path_in(data_dir))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Persist atomically: write a sibling temp file, then rename over the
    /// target, so a crash never leaves a half-written document behind.
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let path = Self::path_in(data_dir);
        std::fs::create_dir_all(data_dir)?;
        let payload = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_file_name(format!("{FILE_NAME}.tmp"));
        {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(payload.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &path)
    }

    /// Resolve the budget for a request.
    ///
    /// An account entry **replaces** the provider default wholesale — it is
    /// not merged field-by-field. Rationale: an operator who overrides one
    /// account is describing that account's actual contract with the
    /// provider; inheriting the rest of the provider default would silently
    /// re-impose limits the override exists to escape. An empty `LimitSet` on
    /// an account therefore disables every limit for it, and only an absent
    /// account falls back to `provider_defaults`.
    pub fn resolve(&self, provider: &str, account_key: &str) -> Option<&LimitSet> {
        if !account_key.is_empty() {
            if let Some(set) = self.accounts.get(account_key) {
                return Some(set);
            }
        }
        self.provider_defaults.get(provider)
    }
}

// ---------------------------------------------------------------------------
// Verdicts and permits
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// A counter is at or over its limit; no request may start yet.
    Exhausted { retry_after_ms: u64, limit: &'static str },
    /// The in-flight cap is reached; a slot must free up first.
    Busy { retry_after_ms: u64 },
}

/// A charged request. Settle it with [`Permit::release`] so token usage is
/// recorded and the in-flight slot is returned. Dropping without releasing
/// still returns the slot (zero tokens), so a cancelled request cannot wedge
/// the account.
pub struct Permit<'a> {
    tracker: &'a QuotaTracker,
    key: Option<String>,
    token_limits: Vec<Limiter>,
    counted: bool,
    released: bool,
}

impl Permit<'_> {
    /// Record token usage and release the in-flight slot. Safe to call twice:
    /// only the first call has any effect.
    pub fn release(&mut self, tokens_in: u64, tokens_out: u64) {
        let now = now_ms();
        self.release_at(now, tokens_in, tokens_out);
    }

    /// [`Permit::release`] with an injected timestamp.
    pub fn release_at(&mut self, now_ms: u64, tokens_in: u64, tokens_out: u64) {
        if self.released {
            return;
        }
        self.released = true;
        let Some(key) = self.key.as_deref() else {
            return;
        };
        let total = tokens_in.saturating_add(tokens_out);
        let mut state = self.tracker.lock_state();
        let Some(entry) = state.get_mut(key) else {
            return;
        };
        if total > 0 {
            for limiter in &self.token_limits {
                let index = entry.ensure(limiter);
                let counter = &mut entry.counters[index].1;
                let bucket = counter.key(now_ms);
                counter.ring.add(bucket, total);
            }
        }
        if self.counted {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.released {
            let now = now_ms();
            self.release_at(now, 0, 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Tracker
// ---------------------------------------------------------------------------

pub struct QuotaTracker {
    limits: RwLock<QuotaLimits>,
    state: Mutex<HashMap<String, AccountState>>,
}

impl QuotaTracker {
    pub fn new(limits: QuotaLimits) -> Self {
        Self {
            limits: RwLock::new(limits),
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Load limits from `$DATA_DIR/quota-limits.json` (missing = no limits).
    pub fn load(data_dir: &Path) -> Self {
        Self::new(QuotaLimits::load(data_dir))
    }

    pub fn limits(&self) -> QuotaLimits {
        self.limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_limits(&self, limits: QuotaLimits) {
        *self.limits.write().unwrap_or_else(|e| e.into_inner()) = limits;
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        self.limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .save(data_dir)
    }

    /// Decide whether a request may start right now.
    pub fn check(&self, provider: &str, account_key: &str, now_ms: u64) -> Verdict {
        let limits = self.limits.read().unwrap_or_else(|e| e.into_inner());
        let Some(set) = limits.resolve(provider, account_key) else {
            return Verdict::Allowed;
        };
        let limiters = limiters_of(set);
        if limiters.is_empty() {
            return Verdict::Allowed;
        }
        let capped = is_capped(&limiters);
        let mut state = self.lock_state();
        let entry = state
            .entry(state_key(provider, account_key))
            .or_default();
        entry.prune_to(&limiters);
        if capped && entry.in_flight >= IN_FLIGHT_CAP {
            return Verdict::Busy {
                retry_after_ms: next_second_boundary(now_ms),
            };
        }
        for limiter in &limiters {
            let index = entry.ensure(limiter);
            let counter = &entry.counters[index].1;
            if counter.used(now_ms) >= limiter.limit {
                return Verdict::Exhausted {
                    retry_after_ms: counter.retry_after(limiter, now_ms),
                    limit: limiter.name,
                };
            }
        }
        Verdict::Allowed
    }

    /// Charge one request and hand back a [`Permit`] that must be released
    /// with the response's token usage. Callers are expected to have seen
    /// [`Verdict::Allowed`] first; `acquire` does not re-check.
    pub fn acquire<'a>(
        &'a self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
    ) -> Permit<'a> {
        let limits = self.limits.read().unwrap_or_else(|e| e.into_inner());
        let Some(set) = limits.resolve(provider, account_key) else {
            return Permit::untracked(self);
        };
        let limiters = limiters_of(set);
        if limiters.is_empty() {
            return Permit::untracked(self);
        }
        let capped = is_capped(&limiters);
        let key = state_key(provider, account_key);
        let mut state = self.lock_state();
        let entry = state.entry(key.clone()).or_default();
        entry.prune_to(&limiters);
        for limiter in &limiters {
            if limiter.metric == Metric::Requests {
                let index = entry.ensure(limiter);
                let counter = &mut entry.counters[index].1;
                let bucket = counter.key(now_ms);
                counter.ring.add(bucket, 1);
            }
        }
        if capped {
            entry.in_flight = entry.in_flight.saturating_add(1);
        }
        Permit {
            tracker: self,
            key: Some(key),
            token_limits: limiters
                .into_iter()
                .filter(|l| l.metric == Metric::Tokens)
                .collect(),
            counted: capped,
            released: false,
        }
    }

    /// Check and charge in one step.
    ///
    /// [`QuotaTracker::check`] followed by [`QuotaTracker::acquire`] reads the
    /// counters under one lock and charges under another, so between the two a
    /// concurrent request can take the last slot: the account then runs one over
    /// its budget, and for the RPS/TPS in-flight cap — a hard concurrency wall,
    /// not a soft budget — that is the wrong direction to fail in. This method
    /// keeps the whole decision and the charge under the same `state` guard and
    /// returns the refusal instead of a permit.
    ///
    /// Lock order is unchanged (`limits` read, then `state`), and no guard
    /// escapes: the returned [`Permit`] owns no lock.
    pub fn try_acquire<'a>(
        &'a self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
    ) -> Result<Permit<'a>, Verdict> {
        let limits = self.limits.read().unwrap_or_else(|e| e.into_inner());
        let Some(set) = limits.resolve(provider, account_key) else {
            return Ok(Permit::untracked(self));
        };
        let limiters = limiters_of(set);
        if limiters.is_empty() {
            return Ok(Permit::untracked(self));
        }
        let capped = is_capped(&limiters);
        let key = state_key(provider, account_key);
        let mut state = self.lock_state();
        let entry = state.entry(key.clone()).or_default();
        entry.prune_to(&limiters);
        if capped && entry.in_flight >= IN_FLIGHT_CAP {
            return Err(Verdict::Busy {
                retry_after_ms: next_second_boundary(now_ms),
            });
        }
        for limiter in &limiters {
            let index = entry.ensure(limiter);
            let counter = &entry.counters[index].1;
            if counter.used(now_ms) >= limiter.limit {
                return Err(Verdict::Exhausted {
                    retry_after_ms: counter.retry_after(limiter, now_ms),
                    limit: limiter.name,
                });
            }
        }
        // Charged with the same guard that decided: no other request can slip
        // into the slot this call just admitted to.
        for limiter in &limiters {
            if limiter.metric == Metric::Requests {
                let index = entry.ensure(limiter);
                let counter = &mut entry.counters[index].1;
                let bucket = counter.key(now_ms);
                counter.ring.add(bucket, 1);
            }
        }
        if capped {
            entry.in_flight = entry.in_flight.saturating_add(1);
        }
        Ok(Permit {
            tracker: self,
            key: Some(key),
            token_limits: limiters
                .into_iter()
                .filter(|l| l.metric == Metric::Tokens)
                .collect(),
            counted: capped,
            released: false,
        })
    }

    /// Requests currently in flight for an account (0 when untracked).
    pub fn in_flight(&self, provider: &str, account_key: &str) -> u64 {
        self.lock_state()
            .get(&state_key(provider, account_key))
            .map(|s| s.in_flight)
            .unwrap_or(0)
    }

    /// Drop recorded usage without touching the configuration.
    ///
    /// The operator escape hatch behind `POST /v1/quota/reset`: an account
    /// stuck behind a spent budget (or a counter that outlived a bug) can be
    /// zeroed without editing the limits file or restarting the gateway. Every
    /// counter the account had is discarded, so the next check starts from an
    /// empty budget. Returns how many accounts were cleared.
    pub fn reset(&self, provider: Option<&str>, account_key: Option<&str>) -> usize {
        let mut state = self.lock_state();
        let before = state.len();
        match provider {
            None => state.clear(),
            Some(provider) => match account_key {
                Some(account_key) => {
                    state.remove(&state_key(provider, account_key));
                }
                None => {
                    let prefix = format!("{provider}\u{1f}");
                    state.retain(|key, _| !key.starts_with(&prefix));
                }
            },
        }
        before - state.len()
    }

    /// Usage recorded against one limit right now, or `None` when that limit
    /// is not configured for the account. Observability and tests only.
    pub fn used(
        &self,
        provider: &str,
        account_key: &str,
        limit_name: &'static str,
        now_ms: u64,
    ) -> Option<u64> {
        let limits = self.limits.read().unwrap_or_else(|e| e.into_inner());
        let set = limits.resolve(provider, account_key)?;
        let limiters = limiters_of(set);
        let limiter = limiters.iter().find(|l| l.name == limit_name)?;
        let mut state = self.lock_state();
        let entry = state.entry(state_key(provider, account_key)).or_default();
        entry.prune_to(&limiters);
        let index = entry.ensure(limiter);
        Some(entry.counters[index].1.used(now_ms))
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, HashMap<String, AccountState>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<'a> Permit<'a> {
    fn untracked(tracker: &'a QuotaTracker) -> Permit<'a> {
        Permit {
            tracker,
            key: None,
            token_limits: Vec::new(),
            counted: false,
            released: false,
        }
    }
}

/// A request can only run alone while an RPS or TPS budget exists; otherwise
/// concurrency is left to the caller (`max_in_flight` is unlimited).
const IN_FLIGHT_CAP: u64 = 1;

fn is_capped(limiters: &[Limiter]) -> bool {
    limiters.iter().any(|l| l.window == Window::Second)
}

fn next_second_boundary(now_ms: u64) -> u64 {
    (1_000 - now_ms % 1_000).max(1)
}

fn state_key(provider: &str, account_key: &str) -> String {
    format!("{provider}\u{1f}{account_key}")
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metric {
    Requests,
    Tokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Window {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
}

impl Window {
    /// Full window width; the monthly window is handled by calendar math.
    fn width_ms(self) -> u64 {
        match self {
            Window::Second => 1_000,
            Window::Minute => 60_000,
            Window::Hour => 3_600_000,
            Window::Day => 86_400_000,
            Window::Week => 604_800_000,
            Window::Month => 0,
        }
    }
}

/// One configured limit, resolved from a [`LimitSet`] on every call so a
/// config change takes effect without restarting the tracker.
#[derive(Clone, Debug)]
struct Limiter {
    name: &'static str,
    limit: u64,
    metric: Metric,
    window: Window,
    fixed: bool,
    month_anchor_day: Option<u32>,
    /// Bucket width used for the counter key.
    basis_ms: u64,
    /// Offset of the bucket grid from the epoch.
    anchor_ms: u64,
    /// How many buckets make up the measured window.
    span: usize,
}

fn limiters_of(set: &LimitSet) -> Vec<Limiter> {
    let windows = set.windows;
    let mut out = Vec::with_capacity(12);
    let mut push = |name: &'static str,
                    window: Window,
                    metric: Metric,
                    value: Option<u64>,
                    mode: WindowMode| {
        let Some(limit) = value else { return };
        let (fixed, basis_ms, anchor_ms, span, month_anchor_day) = match (window, mode) {
            (Window::Month, WindowMode::Rolling) => (false, 0, 0, 1, None),
            (Window::Month, WindowMode::Fixed { anchor_minute, .. }) => {
                (true, 0, 0, 1, Some(anchor_minute.clamp(1, 28)))
            }
            // The weekly window is the only size that carries a weekday: the
            // grid starts on the chosen weekday at the chosen time, so
            // "resets Monday 09:00" lands on Monday 09:00 and not on whatever
            // weekday the epoch happened to be.
            (
                Window::Week,
                WindowMode::Fixed {
                    anchor_minute,
                    anchor_weekday: Some(weekday),
                },
            ) => (
                true,
                window.width_ms(),
                weekday_anchor_ms(weekday % 7, u64::from(anchor_minute % 1_440) * 60_000),
                1,
                None,
            ),
            (window, WindowMode::Fixed { anchor_minute, .. }) => (
                true,
                window.width_ms(),
                u64::from(anchor_minute % 1_440) * 60_000,
                1,
                None,
            ),
            (window, WindowMode::Rolling) => {
                let (basis_ms, span) = match window {
                    Window::Second => (1_000, 1),
                    Window::Minute => (1_000, 60),
                    Window::Hour => (60_000, 60),
                    Window::Day => (3_600_000, 24),
                    Window::Week => (86_400_000, 7),
                    Window::Month => unreachable!("monthly handled above"),
                };
                (false, basis_ms, 0, span, None)
            }
        };
        out.push(Limiter {
            name,
            limit,
            metric,
            window,
            fixed,
            month_anchor_day,
            basis_ms,
            anchor_ms,
            span,
        });
    };

    push("rps", Window::Second, Metric::Requests, set.rps, windows.rps);
    push("tps", Window::Second, Metric::Tokens, set.tps, windows.tps);
    push("rpm", Window::Minute, Metric::Requests, set.rpm, windows.rpm);
    push("tpm", Window::Minute, Metric::Tokens, set.tpm, windows.tpm);
    push("rph", Window::Hour, Metric::Requests, set.rph, windows.rph);
    push("tph", Window::Hour, Metric::Tokens, set.tph, windows.tph);
    push("rpd", Window::Day, Metric::Requests, set.rpd, windows.rpd);
    push("tpd", Window::Day, Metric::Tokens, set.tpd, windows.tpd);
    push("rpw", Window::Week, Metric::Requests, set.rpw, windows.rpw);
    push("tpw", Window::Week, Metric::Tokens, set.tpw, windows.tpw);
    push(
        "rp_month",
        Window::Month,
        Metric::Requests,
        set.rp_month,
        windows.rp_month,
    );
    push(
        "tp_month",
        Window::Month,
        Metric::Tokens,
        set.tp_month,
        windows.tp_month,
    );
    out
}

#[derive(Clone, Copy, Default, Debug)]
struct Bucket {
    key: i64,
    used: u64,
}

/// Fixed-capacity bucket ring. Capacity is chosen from the limit's window, so
/// memory per configured limit is constant and an account costs a few KiB no
/// matter how much traffic it sees — the bounded-counter requirement.
#[derive(Clone, Debug)]
enum Ring {
    One([Bucket; 1]),
    Seven([Bucket; 7]),
    TwentyFour([Bucket; 24]),
    Sixty([Bucket; 60]),
}

impl Ring {
    fn with_len(len: usize) -> Self {
        match len {
            1 => Ring::One([Bucket::default(); 1]),
            7 => Ring::Seven([Bucket::default(); 7]),
            24 => Ring::TwentyFour([Bucket::default(); 24]),
            60 => Ring::Sixty([Bucket::default(); 60]),
            _ => unreachable!("ring lengths are fixed by the limit windows"),
        }
    }

    fn as_slice(&self) -> &[Bucket] {
        match self {
            Ring::One(b) => b,
            Ring::Seven(b) => b,
            Ring::TwentyFour(b) => b,
            Ring::Sixty(b) => b,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [Bucket] {
        match self {
            Ring::One(b) => b,
            Ring::Seven(b) => b,
            Ring::TwentyFour(b) => b,
            Ring::Sixty(b) => b,
        }
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// Usage recorded in bucket `key`; 0 when the slot holds another era.
    fn get(&self, key: i64) -> u64 {
        let slice = self.as_slice();
        let slot = &slice[key.rem_euclid(slice.len() as i64) as usize];
        if slot.key == key {
            slot.used
        } else {
            0
        }
    }

    fn add(&mut self, key: i64, amount: u64) {
        let len = self.len() as i64;
        let index = key.rem_euclid(len) as usize;
        let slice = self.as_mut_slice();
        if slice[index].key != key {
            slice[index] = Bucket { key, used: 0 };
        }
        slice[index].used = slice[index].used.saturating_add(amount);
    }
}

/// Shape of a counter; when the resolved limiter no longer matches, the
/// counter is reset (a window-mode change invalidates old bucket keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    window: Window,
    basis_ms: u64,
    anchor_ms: u64,
    span: usize,
    month_anchor_day: Option<u32>,
}

impl Shape {
    fn of(limiter: &Limiter) -> Self {
        Self {
            window: limiter.window,
            basis_ms: limiter.basis_ms,
            anchor_ms: limiter.anchor_ms,
            span: limiter.span,
            month_anchor_day: limiter.month_anchor_day,
        }
    }
}

#[derive(Clone, Debug)]
struct Counter {
    shape: Shape,
    ring: Ring,
}

impl Counter {
    fn new(limiter: &Limiter) -> Self {
        Self {
            shape: Shape::of(limiter),
            ring: Ring::with_len(limiter.span),
        }
    }

    fn key(&self, now_ms: u64) -> i64 {
        if self.shape.window == Window::Month {
            month_key(now_ms, self.shape.month_anchor_day)
        } else {
            bucket_key(now_ms, self.shape.basis_ms, self.shape.anchor_ms)
        }
    }

    fn used(&self, now_ms: u64) -> u64 {
        let key = self.key(now_ms);
        (0..self.shape.span as i64)
            .map(|offset| self.ring.get(key - offset))
            .fold(0u64, u64::saturating_add)
    }

    /// Milliseconds until the counter would fall below `limit`, assuming no
    /// further usage. Advisory: callers sleep this long and re-check.
    fn retry_after(&self, limiter: &Limiter, now_ms: u64) -> u64 {
        if self.shape.window == Window::Month {
            return month_retry_after(self.shape.month_anchor_day, now_ms);
        }
        let key = self.key(now_ms);
        if limiter.fixed {
            return bucket_end(key, self.shape.basis_ms, self.shape.anchor_ms)
                .saturating_sub(now_ms)
                .max(1);
        }
        // Rolling: find the oldest bucket whose departure takes usage below the
        // limit. Bucket `k` stops counting when the trailing window has moved
        // past its end, i.e. at `anchor + (k + span) * basis`.
        let mut remaining = self.used(now_ms);
        for offset in 0..self.shape.span as i64 {
            remaining = remaining.saturating_sub(self.ring.get(key - offset));
            if remaining < limiter.limit {
                return rolling_exit_ms(
                    key - offset,
                    self.shape.span,
                    self.shape.basis_ms,
                    self.shape.anchor_ms,
                )
                .saturating_sub(now_ms)
                .max(1);
            }
        }
        // limit == 0 (always blocked) or a saturated sum: the whole window has
        // to drain.
        rolling_exit_ms(key, self.shape.span, self.shape.basis_ms, self.shape.anchor_ms)
            .saturating_sub(now_ms)
            .max(1)
    }
}

#[derive(Default)]
struct AccountState {
    counters: Vec<(&'static str, Counter)>,
    in_flight: u64,
}

impl AccountState {
    /// Drop counters for limits that are no longer configured.
    fn prune_to(&mut self, limiters: &[Limiter]) {
        self.counters
            .retain(|(name, _)| limiters.iter().any(|l| l.name == *name));
    }

    /// Index of the counter for `limiter`, creating or resetting it as needed.
    fn ensure(&mut self, limiter: &Limiter) -> usize {
        let shape = Shape::of(limiter);
        if let Some(index) = self.counters.iter().position(|(n, _)| *n == limiter.name) {
            if self.counters[index].1.shape != shape {
                self.counters[index].1 = Counter::new(limiter);
            }
            index
        } else {
            self.counters.push((limiter.name, Counter::new(limiter)));
            self.counters.len() - 1
        }
    }
}

// ---------------------------------------------------------------------------
// Time arithmetic
// ---------------------------------------------------------------------------

/// Bucket index on the grid `anchor, anchor + width, ...`, using Euclidean
/// division so timestamps before the anchor still land in the right bucket.
fn bucket_key(now_ms: u64, width_ms: u64, anchor_ms: u64) -> i64 {
    let elapsed = now_ms as i128 - anchor_ms as i128;
    (elapsed.div_euclid(width_ms as i128)) as i64
}

/// Epoch millis of the first instant with `weekday` (0 = Sunday) at
/// `time_of_day_ms`: the origin a weekday-anchored weekly grid counts from.
///
/// 1970-01-01 was a Thursday (weekday 4), so the grid starts up to six days
/// after the epoch instead of at it. `time_of_day_ms` stays inside the day, so
/// an instant one hour before "Monday 09:00" is in the previous week's bucket.
fn weekday_anchor_ms(weekday: u8, time_of_day_ms: u64) -> u64 {
    let shift_days = (i64::from(weekday % 7) - 4).rem_euclid(7) as u64;
    shift_days * 86_400_000 + time_of_day_ms
}

fn bucket_end(key: i64, width_ms: u64, anchor_ms: u64) -> u64 {
    let end = anchor_ms as i128 + (key as i128 + 1) * width_ms as i128;
    end.clamp(0, u64::MAX as i128) as u64
}

fn rolling_exit_ms(key: i64, span: usize, basis_ms: u64, anchor_ms: u64) -> u64 {
    let exit = anchor_ms as i128 + (key as i128 + span as i128) * basis_ms as i128;
    exit.clamp(0, u64::MAX as i128) as u64
}

fn utc_date(now_ms: u64) -> (i64, u32, u32) {
    let days = (now_ms / 86_400_000) as i64;
    let (year, month, day) = civil_from_days(days);
    (year, month, day)
}

fn month_key(now_ms: u64, anchor_day: Option<u32>) -> i64 {
    let (year, month, day) = utc_date(now_ms);
    let index = year * 12 + i64::from(month) - 1;
    match anchor_day {
        None => index,
        Some(anchor) => {
            if day >= anchor.clamp(1, 28) {
                index
            } else {
                index - 1
            }
        }
    }
}

fn month_retry_after(anchor_day: Option<u32>, now_ms: u64) -> u64 {
    let (year, month, day) = utc_date(now_ms);
    let boundary_days = match anchor_day {
        None => {
            let (next_year, next_month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            days_from_civil(next_year, next_month, 1)
        }
        Some(anchor) => {
            let anchor = anchor.clamp(1, 28);
            if day < anchor {
                days_from_civil(year, month, anchor)
            } else {
                let (next_year, next_month) = if month == 12 {
                    (year + 1, 1)
                } else {
                    (year, month + 1)
                };
                days_from_civil(next_year, next_month, anchor)
            }
        }
    };
    (boundary_days.max(0) as u64)
        .saturating_mul(86_400_000)
        .saturating_sub(now_ms)
        .max(1)
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (y, m, d).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "openai";

    /// Epoch millis for a UTC instant.
    fn ts(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u64 {
        let days = days_from_civil(year, month, day);
        ((days as u64) * 86_400 + u64::from(hour * 3_600 + minute * 60 + second)) * 1_000
    }

    fn tracker_for(set: LimitSet) -> QuotaTracker {
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), set);
        QuotaTracker::new(limits)
    }

    #[test]
    fn rolling_rpm_window_slides_by_the_second() {
        let mut set = LimitSet::default();
        set.rpm = Some(5);
        let tracker = tracker_for(set);
        let burst = ts(2026, 6, 15, 12, 0, 30);
        for _ in 0..5 {
            tracker.acquire(P, "acct", burst);
        }

        assert_eq!(
            tracker.check(P, "acct", burst),
            Verdict::Exhausted {
                retry_after_ms: 60_000,
                limit: "rpm"
            }
        );
        // Still inside the trailing minute one millisecond before it slides.
        assert!(matches!(
            tracker.check(P, "acct", burst + 59_999),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // The calendar-minute boundary does NOT clear a rolling window.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 15, 12, 1, 0)),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // Exactly 60s after the burst, the window has moved past it.
        assert_eq!(tracker.check(P, "acct", burst + 60_000), Verdict::Allowed);
    }

    fn anchored_daily_set() -> LimitSet {
        let mut set = LimitSet::default();
        set.rpd = Some(3);
        set.windows.rpd = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: None,
        };
        set
    }

    #[test]
    fn fixed_daily_window_anchored_at_nine_resets_at_nine() {
        let tracker = tracker_for(anchored_daily_set());
        let ten_am = ts(2026, 6, 15, 10, 0, 0);
        for _ in 0..3 {
            tracker.acquire(P, "acct", ten_am);
        }

        assert!(matches!(
            tracker.check(P, "acct", ten_am + 1_000),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        // Midnight on the 16th is still inside the 09:00-to-09:00 bucket.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 16, 0, 0, 0)),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 16, 8, 59, 59)),
            Verdict::Exhausted {
                retry_after_ms: 1_000,
                limit: "rpd"
            }
        );
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 16, 9, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn fixed_daily_window_put_before_the_anchor_stays_in_the_old_bucket() {
        let tracker = tracker_for(anchored_daily_set());
        let eight_am = ts(2026, 6, 15, 8, 0, 0);
        for _ in 0..3 {
            tracker.acquire(P, "acct", eight_am);
        }
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 15, 8, 30, 0)),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        // 09:00 opens a fresh day, so the pre-anchor burst no longer counts.
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 15, 9, 0, 0)),
            Verdict::Allowed
        );
    }

    /// "Weekly, resets Monday 09:00": two instants a week apart with the same
    /// weekday and time share a bucket, and the hour before the anchor is still
    /// the previous week. Without the weekday the grid stays epoch-anchored
    /// (Thursday), which is the mismatch this field exists to remove.
    #[test]
    fn weekly_fixed_window_honours_the_weekday_anchor() {
        let mut set = LimitSet::default();
        set.rpw = Some(2);
        set.windows.rpw = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: Some(1),
        };
        let tracker = tracker_for(set);
        // 2026-06-15 is a Monday.
        let monday_ten = ts(2026, 6, 15, 10, 0, 0);
        tracker.acquire(P, "acct", monday_ten);
        tracker.acquire(P, "acct", monday_ten);
        assert!(matches!(
            tracker.check(P, "acct", monday_ten),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // The reset lands on Monday 09:00 and not on the epoch's Thursday:
        // from 10:00 the remaining wait is 6d23h, not a whole week.
        assert_eq!(
            tracker.check(P, "acct", monday_ten),
            Verdict::Exhausted {
                retry_after_ms: 604_800_000 - 3_600_000,
                limit: "rpw"
            }
        );
        // Anywhere later inside the same week is the same bucket.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 17, 12, 0, 0)),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // Eight hours into the next Monday is still the old week...
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 22, 8, 0, 0)),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // ...and the anchor itself opens a fresh budget.
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 22, 10, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn reset_clears_counters_without_touching_the_limits() {
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        tracker.acquire(P, "acct-a", now);
        tracker.acquire(P, "acct-b", now);
        assert!(matches!(
            tracker.check(P, "acct-a", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));

        assert_eq!(tracker.reset(Some(P), Some("acct-a")), 1);
        assert_eq!(tracker.check(P, "acct-a", now), Verdict::Allowed);
        // The sibling account keeps its budget; only the named key was cleared.
        assert!(matches!(
            tracker.check(P, "acct-b", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // Two keys are live at this point: the earlier `check` calls re-created
        // acct-a's entry. `reset` reports the entries it dropped, not the
        // accounts that ever held usage.
        assert_eq!(tracker.reset(None, None), 2);
        assert_eq!(tracker.check(P, "acct-b", now), Verdict::Allowed);
        // The configuration is untouched by a reset.
        assert_eq!(tracker.limits().provider_defaults[P].rpm, Some(1));
    }

    #[test]
    fn monthly_counter_is_a_utc_calendar_month() {
        let mut set = LimitSet::default();
        set.rp_month = Some(2);
        let tracker = tracker_for(set);
        let burst = ts(2026, 1, 31, 23, 0, 0);
        tracker.acquire(P, "acct", burst);
        tracker.acquire(P, "acct", burst);

        assert_eq!(
            tracker.check(P, "acct", ts(2026, 1, 31, 23, 59, 59)),
            Verdict::Exhausted {
                retry_after_ms: 1_000,
                limit: "rp_month"
            }
        );
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 2, 1, 0, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn monthly_counter_can_anchor_on_a_day_of_month() {
        let mut set = LimitSet::default();
        set.rp_month = Some(1);
        set.windows.rp_month = WindowMode::Fixed {
            anchor_minute: 15,
            anchor_weekday: None,
        };
        let tracker = tracker_for(set);
        tracker.acquire(P, "acct", ts(2026, 1, 20, 12, 0, 0));

        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 2, 14, 23, 59, 59)),
            Verdict::Exhausted {
                limit: "rp_month",
                ..
            }
        ));
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 2, 15, 0, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn tokens_are_counted_only_on_release() {
        let mut set = LimitSet::default();
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let mut permit = tracker.acquire(P, "acct", now);

        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);

        permit.release_at(now, 600, 500);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(1_100));
        assert_eq!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted {
                retry_after_ms: 60_000,
                limit: "tpm"
            }
        );
    }

    #[test]
    fn in_flight_cap_yields_busy_only_when_rps_or_tps_is_set() {
        let mut rpm_only = LimitSet::default();
        rpm_only.rpm = Some(100);
        let tracker = tracker_for(rpm_only);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let first = tracker.acquire(P, "acct", now);
        let second = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
        drop((first, second));

        let mut with_rps = LimitSet::default();
        with_rps.rps = Some(10);
        let tracker = tracker_for(with_rps);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
        let permit = tracker.acquire(P, "acct", now);
        assert_eq!(
            tracker.check(P, "acct", now),
            Verdict::Busy {
                retry_after_ms: 1_000
            }
        );
        drop(permit);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
    }

    #[test]
    fn account_override_replaces_provider_default_wholesale() {
        let mut defaults = LimitSet::default();
        defaults.rpm = Some(1);
        defaults.rps = Some(5);
        let mut override_set = LimitSet::default();
        override_set.rpm = Some(100);

        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), defaults);
        limits.accounts.insert("acct-heavy".to_string(), override_set);
        let tracker = QuotaTracker::new(limits);
        let now = ts(2026, 6, 15, 12, 0, 0);

        tracker.acquire(P, "acct-default", now);
        assert!(matches!(
            tracker.check(P, "acct-default", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));

        // The override keeps RPM=100 and drops the default's RPS=5, so two
        // concurrent requests are fine and RPS is not tracked at all.
        let first = tracker.acquire(P, "acct-heavy", now);
        let second = tracker.acquire(P, "acct-heavy", now);
        assert_eq!(tracker.check(P, "acct-heavy", now), Verdict::Allowed);
        assert_eq!(tracker.used(P, "acct-heavy", "rps", now), None);
        drop((first, second));
    }

    #[test]
    fn unknown_provider_is_always_allowed() {
        let tracker = QuotaTracker::new(QuotaLimits::default());
        let now = ts(2026, 6, 15, 12, 0, 0);
        assert_eq!(tracker.check("nobody", "acct", now), Verdict::Allowed);
        let permit = tracker.acquire("nobody", "acct", now);
        assert_eq!(tracker.in_flight("nobody", "acct"), 0);
        drop(permit);
        assert_eq!(tracker.used("nobody", "acct", "rpm", now), None);
    }

    #[test]
    fn release_is_idempotent() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        let mut permit = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        permit.release_at(now, 500, 0);
        permit.release_at(now, 500, 0);
        permit.release(500, 0); // wall-clock path, already released: no-op
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(500));
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);

        // Dropping an already released permit must not decrement again.
        drop(permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
    }

    #[test]
    fn dropping_an_unreleased_permit_returns_the_slot() {
        let mut set = LimitSet::default();
        set.tps = Some(10);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let permit = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        drop(permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
    }

    #[test]
    fn limits_round_trip_through_an_atomic_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut limits = QuotaLimits::default();
        let mut account = LimitSet::default();
        account.tpm = Some(90_000);
        account.rpw = Some(3);
        account.windows.rpw = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: Some(1),
        };
        limits.accounts.insert("conn-1".to_string(), account);

        limits.save(dir.path()).unwrap();
        assert!(!dir.path().join("quota-limits.json.tmp").exists());

        let back = QuotaLimits::load(dir.path());
        assert_eq!(back.accounts["conn-1"].rpw, Some(3));
        assert_eq!(
            back.accounts["conn-1"].windows.rpw,
            WindowMode::Fixed {
                anchor_minute: 540,
                anchor_weekday: Some(1)
            }
        );
        assert_eq!(back.queue_wait_ms, 5_000);

        // Missing file and corrupt file both mean "no limits".
        assert!(QuotaLimits::load(&dir.path().join("missing"))
            .provider_defaults
            .is_empty());
        let corrupt = tempfile::tempdir().unwrap();
        std::fs::write(QuotaLimits::path_in(corrupt.path()), "{not json").unwrap();
        assert!(QuotaLimits::load(corrupt.path())
            .provider_defaults
            .is_empty());
    }

    #[test]
    fn window_modes_parse_from_json() {
        let json = r#"{
            "providerDefaults": {
                "p": { "rpm": 60, "windows": { "rpm": { "fixed": { "anchorMinute": 540 } } } }
            },
            "queueWaitMs": 250
        }"#;
        let limits: QuotaLimits = serde_json::from_str(json).unwrap();
        let set = &limits.provider_defaults["p"];
        assert_eq!(set.rpm, Some(60));
        assert_eq!(set.windows.rpm, WindowMode::Fixed { anchor_minute: 540, anchor_weekday: None });
        assert_eq!(limits.queue_wait_ms, 250);
    }

    #[test]
    fn calendar_helpers_agree_with_known_dates() {
        assert_eq!(ts(2026, 1, 1, 0, 0, 0), 20_454 * 86_400_000);
        assert_eq!(ts(2026, 6, 15, 0, 0, 0), 20_619 * 86_400_000);
        assert_eq!(civil_from_days(20_619), (2026, 6, 15));
        assert_eq!(days_from_civil(2026, 6, 15), 20_619);
        assert_eq!(month_key(ts(2026, 1, 1, 0, 0, 0), None), 2026 * 12);
        assert_eq!(
            month_key(ts(2025, 12, 31, 23, 59, 59), None),
            2026 * 12 - 1
        );
    }

    /// `try_acquire` is the atomic form of `check` + `acquire`: it charges on
    /// success and charges nothing on a refusal, so a concurrent request can
    /// never take the slot the decision just saw free.
    #[test]
    fn try_acquire_refuses_without_charging() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        let tracker = tracker_for(set);
        let t = ts(2026, 6, 15, 12, 0, 30);
        let held = tracker
            .try_acquire(P, "acct", t)
            .expect("the first request is admitted");
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        // The in-flight cap is a hard wall: the second call is refused before
        // it can charge the counter.
        assert!(matches!(
            tracker.try_acquire(P, "acct", t),
            Err(Verdict::Busy { .. })
        ));
        assert_eq!(
            tracker.used(P, "acct", "rps", t),
            Some(1),
            "a refused call must not spend budget"
        );
        drop(held);
        assert_eq!(tracker.in_flight(P, "acct"), 0);

        // An exhausted request budget is reported as exhaustion, with the
        // earliest reset, and likewise charges nothing.
        let mut rpm = LimitSet::default();
        rpm.rpm = Some(1);
        let tracker = tracker_for(rpm);
        drop(tracker.try_acquire(P, "acct", t).expect("first request"));
        match tracker.try_acquire(P, "acct", t) {
            Err(Verdict::Exhausted {
                retry_after_ms,
                limit,
            }) => {
                assert_eq!(limit, "rpm");
                assert!(retry_after_ms > 0);
            }
            _ => panic!("the spent minute budget must refuse the second request"),
        }
        assert_eq!(tracker.used(P, "acct", "rpm", t), Some(1));
    }
}
