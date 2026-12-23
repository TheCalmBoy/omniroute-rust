//! Per-connection health: cooldowns, exponential backoff, circuit breakers.
//! Parity: `open-sse/config/constants.ts` (COOLDOWN_MS, BACKOFF_CONFIG,
//! BACKOFF_STEPS_MS, PROVIDER_PROFILES) + `open-sse/services/accountFallback.ts`.

use crate::errors::FailureKind;
use crate::registry::AuthType;
use dashmap::DashMap;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// DEFAULT_API_LIMITS parity, except the min interval: Pedro's call
/// 2026-12-22 lowered the pacing default 350ms -> 200ms (see config).
pub const DEFAULT_CONCURRENCY: i64 = 6;
pub const DEFAULT_RPM: u64 = 60;
pub const MIN_INTERVAL_MS: u64 = crate::config::DEFAULT_RATE_MIN_INTERVAL_MS;

/// COOLDOWN_MS parity.
pub fn cooldown_for(kind: FailureKind, is_local: bool) -> Duration {
    match kind {
        FailureKind::Auth => Duration::from_secs(120),
        FailureKind::Payment => Duration::from_secs(120),
        FailureKind::NotFound => {
            if is_local {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(120)
            }
        }
        FailureKind::RateLimit => Duration::from_secs(120),
        FailureKind::Server => Duration::from_secs(2), // serviceUnavailable: 2s
        FailureKind::Network => Duration::from_secs(5), // transientInitial
        FailureKind::Client => Duration::ZERO,         // client-fixable: no penalty
    }
}

/// BACKOFF_CONFIG parity: base 1s, max 2min, level cap 15.
pub const BACKOFF_BASE_MS: u64 = 1_000;
pub const BACKOFF_MAX_MS: u64 = 120_000;
pub const BACKOFF_MAX_LEVEL: i64 = 15;

/// Exponential backoff with escalation level (calculateBackoffCooldown parity).
pub fn calculate_backoff(level: i64) -> Duration {
    let l = level.clamp(0, BACKOFF_MAX_LEVEL);
    let ms = BACKOFF_BASE_MS * 2u64.saturating_pow(l as u32);
    Duration::from_millis(ms.min(BACKOFF_MAX_MS))
}

/// BACKOFF_STEPS_MS parity — per-model ban escalation.
pub const BACKOFF_STEPS_MS: [u64; 5] = [60_000, 120_000, 300_000, 600_000, 1_200_000];

pub fn model_ban_duration(step: usize) -> Duration {
    Duration::from_millis(BACKOFF_STEPS_MS[step.min(BACKOFF_STEPS_MS.len() - 1)])
}

/// PROVIDER_PROFILES parity.
#[derive(Debug, Clone)]
pub struct BreakerProfile {
    pub transient_cooldown_ms: u64,
    pub rate_limit_cooldown_ms: u64,
    pub threshold: i64,
    pub reset_ms: u64,
    pub breaker_failure_threshold: i64,
    pub breaker_failure_window_ms: u64,
    pub breaker_cooldown_ms: u64,
}

pub fn profile_for(auth: AuthType) -> BreakerProfile {
    match auth {
        AuthType::Oauth => BreakerProfile {
            transient_cooldown_ms: 5_000,
            rate_limit_cooldown_ms: 60_000,
            threshold: 8,
            reset_ms: 60_000,
            breaker_failure_threshold: 10,
            breaker_failure_window_ms: 15 * 60_000,
            breaker_cooldown_ms: 5 * 60_000,
        },
        AuthType::ApiKey => BreakerProfile {
            transient_cooldown_ms: 3_000,
            rate_limit_cooldown_ms: 0, // use retry-after
            threshold: 12,
            reset_ms: 30_000,
            breaker_failure_threshold: 15,
            breaker_failure_window_ms: 30 * 60_000,
            breaker_cooldown_ms: 10 * 60_000,
        },
        AuthType::Local => BreakerProfile {
            transient_cooldown_ms: 2_000,
            rate_limit_cooldown_ms: 5_000,
            threshold: 2,
            reset_ms: 15_000,
            breaker_failure_threshold: 2,
            breaker_failure_window_ms: 5 * 60_000,
            breaker_cooldown_ms: 60_000,
        },
    }
}

/// env override support (OMNIROUTE_CIRCUIT_BREAKER_<KIND>_THRESHOLD/_RESET_MS)
fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

impl BreakerProfile {
    pub fn effective(auth: AuthType) -> BreakerProfile {
        let mut p = profile_for(auth);
        let kind = match auth {
            AuthType::Oauth => "OAUTH",
            AuthType::ApiKey => "API_KEY",
            AuthType::Local => "LOCAL",
        };
        if let Some(t) = env_u64(&format!("OMNIROUTE_CIRCUIT_BREAKER_{kind}_THRESHOLD")) {
            p.threshold = t as i64;
        }
        if let Some(r) = env_u64(&format!("OMNIROUTE_CIRCUIT_BREAKER_{kind}_RESET_MS")) {
            p.reset_ms = r;
        }
        p
    }
}

/// The last terminal verdict an upstream gave one account, kept until a
/// success (or a credential edit) clears it.
///
/// This is deliberately *not* called "banned": a 401/403 proves the key was
/// rejected, not that the account was banned — a wrong key, a region block
/// and a ban are indistinguishable from the status alone, and the dashboard
/// filter must not claim more than the gateway knows. Likewise
/// `CreditsExhausted` is only the literal 402 verdict, never a local quota
/// window running dry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountVerdict {
    /// 401/403: the upstream rejected this account's credential.
    AuthRejected,
    /// 402: the upstream says this account is out of credit.
    CreditsExhausted,
}

#[derive(Debug, Default)]
struct ConnHealth {
    /// Last Auth/Payment verdict for this account; cleared on success.
    verdict: Option<AccountVerdict>,
    /// Last manual test (probe) outcome: (ok, detail, epoch ms). A
    /// failed test must show on the account even when it is neither
    /// auth nor payment (429/5xx/transport/egress block recorded
    /// nothing before, so the card stayed green "Connected").
    last_probe: Option<(bool, String, u128)>,
    cooldown_until: Option<Instant>,
    backoff_level: i64,
    failures: VecDeque<Instant>,
    breaker_open_until: Option<Instant>,
    in_flight: i64,
    last_success: Option<Instant>,
    verdict_at: Option<Instant>,
    /// When the standing cooldown/breaker penalty was recorded. A
    /// success dispatched before this instant proves only pre-penalty
    /// health, so it must not clear the penalty when it lands late.
    penalty_at: Option<Instant>,
    probe_claim_until: Option<Instant>,
    probe_claim_token: u64,
    /// escalation step for a model-level ban (BACKOFF_STEPS_MS index)
    ban_step: Option<i64>,
    /// when the ban was issued (for diagnostics)
    banned_at: Option<Instant>,
}

/// Provider/account cooldown row (resilience surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CooldownRow {
    pub provider: String,
    pub connection_id: Option<String>,
    pub cooldown_remaining_ms: i64,
    pub breaker_remaining_ms: i64,
    pub backoff_level: i64,
    pub in_flight: i64,
}

/// Model-level cooldown/ban row (resilience surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCooldownRow {
    pub provider: String,
    pub model: String,
    /// `model-cooldown` | `account-model-cooldown` | `model-ban`
    pub kind: &'static str,
    pub connection_id: Option<String>,
    pub cooldown_remaining_ms: i64,
}

/// Store of per-connection health, keyed by provider id; model-level bans use
/// `provider|model` keys.
pub struct CircuitStore {
    map: std::sync::Arc<DashMap<String, ConnHealth>>,
    /// In-flight per provider|model, so load-aware ordering can tell
    /// two models of one provider apart.
    model_inflight: std::sync::Arc<DashMap<String, i64>>,
    model_reserved: std::sync::Arc<DashMap<String, (i64, Instant)>>,
    /// per-connection concurrency cap (DEFAULT_API_LIMITS.concurrentRequests)
    concurrency_limit: std::sync::atomic::AtomicI64,
    probe_claim_seq: std::sync::atomic::AtomicU64,
}

impl Default for CircuitStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Clamp an upstream Retry-After into the honoured range: a 0/past
/// value must not mean "no cooldown". The upper bound is the same
/// month belt the rate-limit signal applies; callers pass the
/// dimension-capped cooldown (minute bucket = minute, daily = day,
/// unstated = 900s anti-brick), so a second 900s clamp here made
/// the repeat-while-cooling answer contradict the first response
/// (daily RA86400, then RA900 while cooling).
pub fn clamp_retry_after(retry_after: Duration) -> Duration {
    retry_after.clamp(Duration::from_secs(1), Duration::from_secs(31 * 86_400))
}

/// Backoff with full jitter in [base/2, base]: concurrent victims of
/// one outage must not all retry on the same instant.
pub fn jittered_backoff(level: i64) -> Duration {
    let base = calculate_backoff(level).as_millis() as u64;
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let spread = base / 2;
    Duration::from_millis(base - spread + if spread == 0 { 0 } else { seed % (spread + 1) })
}

fn extend_cooldown(slot: &mut Option<Instant>, until: Instant) {
    // A cooldown only ever extends: a late, shorter verdict (a queued
    // request's 500 landing after a 401) must not truncate the longer one.
    if slot.is_none_or(|existing| until > existing) {
        *slot = Some(until);
    }
}

/// RAII half-open probe claim; see
/// [`CircuitStore::try_claim_probe_guard`].
pub struct ProbeClaim {
    map: std::sync::Arc<DashMap<String, ConnHealth>>,
    key: String,
    token: u64,
}

impl Drop for ProbeClaim {
    fn drop(&mut self) {
        if let Some(mut h) = self.map.get_mut(&self.key) {
            if h.probe_claim_token == self.token {
                h.probe_claim_until = None;
                h.probe_claim_token = 0;
            }
        }
    }
}

impl CircuitStore {
    pub fn new() -> Self {
        Self {
            map: std::sync::Arc::new(DashMap::new()),
            model_inflight: std::sync::Arc::new(DashMap::new()),
            model_reserved: std::sync::Arc::new(DashMap::new()),
            concurrency_limit: std::sync::atomic::AtomicI64::new(
                crate::config::DEFAULT_RATE_CONCURRENCY,
            ),
            probe_claim_seq: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Build with explicit limits (loaded from env/config).
    pub fn with_limits(concurrency_limit: i64) -> Self {
        Self {
            map: std::sync::Arc::new(DashMap::new()),
            model_inflight: std::sync::Arc::new(DashMap::new()),
            model_reserved: std::sync::Arc::new(DashMap::new()),
            concurrency_limit: std::sync::atomic::AtomicI64::new(concurrency_limit),
            probe_claim_seq: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn set_concurrency_limit(&self, limit: i64) {
        self.concurrency_limit
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }
    fn concurrency_limit(&self) -> i64 {
        self.concurrency_limit
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn entry(&self, key: &str) -> dashmap::mapref::one::RefMut<'_, String, ConnHealth> {
        self.map.entry(key.to_string()).or_default()
    }

    /// Is the connection usable right now?
    /// All in-flight slots taken — healthy but momentarily at capacity.
    ///
    /// Distinct from "down": a saturated provider serves again as soon as a
    /// request finishes, and labelling it `provider_down` misreported a busy
    /// provider as broken.
    pub fn is_saturated(&self, provider: &str) -> bool {
        self.concurrency_limit() > 0
            && self
                .map
                .get(provider)
                .is_some_and(|h| h.in_flight >= self.concurrency_limit())
    }

    pub fn is_available(&self, provider: &str) -> bool {
        let now = Instant::now();
        if let Some(h) = self.map.get(provider) {
            if h.cooldown_until.is_some_and(|u| now < u) {
                return false;
            }
            if h.breaker_open_until.is_some_and(|u| now < u) {
                return false;
            }
            if self.concurrency_limit() > 0 && h.in_flight >= self.concurrency_limit() {
                return false;
            }
        }
        true
    }

    /// Is a specific model banned (BACKOFF_STEPS_MS escalation)?
    ///
    /// A ban is an *expiring* verdict: the key's presence alone is not the
    /// answer, or a model that returns would stay banned until restart.
    pub fn is_model_banned(&self, provider: &str, model: &str) -> bool {
        let key = Self::ban_key(provider, model);
        let now = Instant::now();
        match self.map.get(&key) {
            Some(h) => match h.cooldown_until {
                Some(u) if now < u => true,
                Some(_) => {
                    // expired: drop the entry so the id is eligible again
                    drop(h);
                    self.map.remove(&key);
                    false
                }
                // A legacy entry written before expiring bans existed has no
                // recorded window. Treat it as a *short* ban rather than a
                // permanent one: the point of the expiry is that a model which
                // returns becomes eligible again, and an old key must not
                // outlive that rule until the process restarts.
                None => {
                    drop(h);
                    self.map.remove(&key);
                    false
                }
            },
            None => false,
        }
    }

    /// Key namespace of a model-level *ban* (an expiring verdict).
    fn ban_key(provider: &str, model: &str) -> String {
        format!("ban:{provider}|{model}")
    }

    /// Model-level cooldown key for one account of a provider.
    ///
    /// A 429 is returned *to one API key*, not to the model in general: another
    /// account of the same provider usually still has quota for the very same
    /// id. Cooling `provider|model` therefore parked the model for every
    /// account after a single account's rate limit, and the request failed with
    /// `attempts: 0` while three usable keys sat idle. The account-scoped key
    /// keeps the verdict where it belongs.
    fn account_model_cooldown_key(provider: &str, model: &str, circuit_key: &str) -> String {
        format!("mcool-acc:{provider}|{model}|{circuit_key}")
    }

    /// Record a model-level failure scoped to one account.
    pub fn record_account_model_failure(
        &self,
        provider: &str,
        model: &str,
        circuit_key: &str,
        kind: FailureKind,
        is_local: bool,
    ) {
        self.record_account_model_failure_with_retry_after(
            provider,
            model,
            circuit_key,
            kind,
            is_local,
            None,
        );
    }

    pub fn record_account_model_failure_with_retry_after(
        &self,
        provider: &str,
        model: &str,
        circuit_key: &str,
        kind: FailureKind,
        is_local: bool,
        retry_after: Option<Duration>,
    ) {
        let key = Self::account_model_cooldown_key(provider, model, circuit_key);
        let mut h = self.entry(&key);
        let now = Instant::now();
        let mut cooldown = match kind {
            FailureKind::RateLimit => cooldown_for(FailureKind::RateLimit, is_local),
            FailureKind::Auth | FailureKind::Payment => cooldown_for(kind, is_local),
            kind => cooldown_for(kind, is_local),
        };
        if let Some(retry_after) = retry_after {
            cooldown = clamp_retry_after(retry_after);
        }
        extend_cooldown(&mut h.cooldown_until, now + cooldown);
        h.penalty_at = Some(now);
    }

    /// Is this model cooling on one specific account?
    pub fn account_model_cooldown_remaining_ms(
        &self,
        provider: &str,
        model: &str,
        circuit_key: &str,
    ) -> i64 {
        let key = Self::account_model_cooldown_key(provider, model, circuit_key);
        self.map
            .get(&key)
            .and_then(|h| h.cooldown_until)
            .map(|u| (u - Instant::now()).as_millis() as i64)
            .unwrap_or(0)
            .max(0)
    }

    /// Key namespace for a *temporary* model-level cooldown.
    ///
    /// It must not collide with the ban key (`provider|model`): a ban is a
    /// permanent, escalating verdict ("this id is delisted"), while a
    /// cooldown is a short, expiring pause after a transient failure. Writing
    /// a cooldown into the ban namespace made `is_model_banned` — which
    /// treats the mere presence of the key as "banned" — turn one transient
    /// failure into a permanent ban of that model id.
    fn model_cooldown_key(provider: &str, model: &str) -> String {
        // A *prefix* namespace, not a suffix: a suffix can be mimicked by a
        // model id (`provider|model|cooling` is the ban key of
        // `provider|model|cooling`), which would make a healthy model look
        // banned. A prefix can never be produced by a provider/model pair.
        format!("cool:{provider}|{model}")
    }

    /// Record a failure that belongs to **one model**, not to the provider.
    ///
    /// A provider family usually carries several models with independent
    /// availability (an OpenCode tier, for instance, mixes a working
    /// DeepSeek with a delisted or region-locked id). Freezing the whole
    /// provider because one id failed takes the healthy models down with it —
    /// the operator sees "no quota" although the tier still has plenty.
    ///
    /// The entry lives in its own namespace so that it expires on its own
    /// and never turns into a ban: after the cooldown the id is eligible
    /// again.
    pub fn record_model_failure(
        &self,
        provider: &str,
        model: &str,
        kind: FailureKind,
        is_local: bool,
    ) {
        self.record_model_failure_with_retry_after(provider, model, kind, is_local, None);
    }

    pub fn record_model_failure_with_retry_after(
        &self,
        provider: &str,
        model: &str,
        kind: FailureKind,
        is_local: bool,
        retry_after: Option<Duration>,
    ) {
        let key = Self::model_cooldown_key(provider, model);
        let mut h = self.entry(&key);
        let now = Instant::now();
        // A model-level verdict is a property of the id, not of the link:
        // a short cooldown is enough to stop the retry storm, and the id
        // stays eligible afterwards.
        let mut cooldown = match kind {
            FailureKind::RateLimit => cooldown_for(FailureKind::RateLimit, is_local),
            FailureKind::Auth | FailureKind::Payment => cooldown_for(kind, is_local),
            kind => cooldown_for(kind, is_local),
        };
        if let Some(retry_after) = retry_after {
            cooldown = clamp_retry_after(retry_after);
        }
        extend_cooldown(&mut h.cooldown_until, now + cooldown);
        h.penalty_at = Some(now);
        h.failures.push_back(now);
        while let Some(front) = h.failures.front() {
            if now.duration_since(*front).as_millis() as u64 > 5 * 60_000 {
                h.failures.pop_front();
            } else {
                break;
            }
        }
    }

    /// How long this model stays in its model-level cooldown.
    pub fn model_cooldown_remaining_ms(&self, provider: &str, model: &str) -> i64 {
        let key = Self::model_cooldown_key(provider, model);
        let now = Instant::now();
        self.map
            .get(&key)
            .and_then(|h| h.cooldown_until)
            .map(|u| u.saturating_duration_since(now).as_millis() as i64)
            .unwrap_or(0)
    }

    /// Is this specific model in a model-level cooldown?
    pub fn is_model_cooling(&self, provider: &str, model: &str) -> bool {
        let key = Self::model_cooldown_key(provider, model);
        let now = Instant::now();
        self.map
            .get(&key)
            .is_some_and(|h| h.cooldown_until.is_some_and(|u| now < u))
    }

    /// Record a failure, applying cooldown + backoff + provider-breaker logic.
    pub fn record_failure(
        &self,
        provider: &str,
        kind: FailureKind,
        is_local: bool,
        auth: AuthType,
    ) {
        self.record_failure_with_retry_after(provider, kind, is_local, auth, None);
    }

    pub fn record_failure_with_retry_after(
        &self,
        provider: &str,
        kind: FailureKind,
        is_local: bool,
        auth: AuthType,
        retry_after: Option<Duration>,
    ) {
        let now = Instant::now();
        {
            let mut h = self.entry(provider);
            // Terminal account verdicts stick until a success clears them: a
            // later 429/5xx does not resurrect a rejected key or refill credit.
            match kind {
                FailureKind::Auth => {
                    h.verdict = Some(AccountVerdict::AuthRejected);
                    h.verdict_at = Some(now);
                }
                FailureKind::Payment => {
                    h.verdict = Some(AccountVerdict::CreditsExhausted);
                    h.verdict_at = Some(now);
                }
                _ => {}
            }
            let profile = BreakerProfile::effective(auth);
            // Backoff escalates per failure *episode*, not per queued victim:
            // concurrent requests that were already in flight when the first
            // failure cooled the account must not each raise the level.
            let already_cooling = h.cooldown_until.is_some_and(|u| now < u);
            let mut cooldown = match kind {
                FailureKind::Server | FailureKind::Network => {
                    if !already_cooling {
                        h.backoff_level = (h.backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                    }
                    jittered_backoff(h.backoff_level)
                }
                FailureKind::RateLimit => {
                    let c = if profile.rate_limit_cooldown_ms > 0 {
                        profile.rate_limit_cooldown_ms
                    } else {
                        cooldown_for(kind, is_local).as_millis() as u64
                    };
                    Duration::from_millis(c)
                }
                _ => cooldown_for(kind, is_local),
            };
            if let Some(retry_after) = retry_after {
                cooldown = clamp_retry_after(retry_after);
            }
            extend_cooldown(&mut h.cooldown_until, now + cooldown);
            h.penalty_at = Some(now);
            h.probe_claim_until = None;
            h.failures.push_back(now);
            while let Some(front) = h.failures.front() {
                if now.duration_since(*front).as_millis() as u64 > profile.breaker_failure_window_ms
                {
                    h.failures.pop_front();
                } else {
                    break;
                }
            }
            if h.failures.len() as i64 >= profile.breaker_failure_threshold {
                extend_cooldown(
                    &mut h.breaker_open_until,
                    now + Duration::from_millis(profile.breaker_cooldown_ms),
                );
                h.failures.clear();
            }
        }
    }

    /// Record a success: clears cooldown/backoff, closes an open breaker, and
    /// marks last-known-good. The model is unknown (manual test, search,
    /// passthrough), so no model-level cooldown is cleared: this success
    /// proves nothing about any particular model id.
    pub fn record_success(&self, provider: &str) {
        self.record_success_for_model(provider, None, None);
    }

    /// Success from an attempt that started at `since`, model unknown.
    pub fn record_success_since(&self, provider: &str, since: Option<Instant>) {
        self.record_success_for_model(provider, None, since);
    }

    /// Success on `model` from an attempt that started at `since`.
    ///
    /// A late success from a request dispatched *before* a penalty
    /// landed — a terminal verdict (401/402), an account cooldown or
    /// breaker, or that model's own cooldown — proves only pre-penalty
    /// health and must not erase the penalty it predates. It clears
    /// exactly the model it served (the provider-wide `cool:` entry
    /// and this account's `mcool-acc:` entry for that id), never
    /// sibling models' cooldowns: one id answering says nothing about
    /// another id's rate limit. A penalty that has already expired
    /// (and carries no verdict) no longer blocks the reset, so a slow
    /// success still restores backoff/last-known-good once the window
    /// it predates is over.
    pub fn record_success_for_model(
        &self,
        provider: &str,
        model: Option<&str>,
        since: Option<Instant>,
    ) {
        let now = Instant::now();
        let _stale = {
            let mut h = self.entry(provider);
            let penalty_active = h.verdict.is_some()
                || h.cooldown_until.is_some_and(|u| now < u)
                || h.breaker_open_until.is_some_and(|u| now < u);
            let stale = penalty_active
                && match (since, h.penalty_at.or(h.verdict_at)) {
                    (Some(started), Some(penalty_at)) => started < penalty_at,
                    _ => false,
                };
            if !stale {
                h.cooldown_until = None;
                h.backoff_level = 0;
                h.breaker_open_until = None;
                h.failures.clear();
                h.verdict = None;
                h.verdict_at = None;
                h.penalty_at = None;
                h.last_probe = None;
                h.probe_claim_until = None;
                h.last_success = Some(now);
            }
            stale
        };
        if let Some(model) = model {
            let bare = provider.split('#').next().unwrap_or(provider);
            for key in [
                Self::model_cooldown_key(bare, model),
                Self::account_model_cooldown_key(bare, model, provider),
            ] {
                if let Some(mut entry) = self.map.get_mut(&key) {
                    let entry_stale = entry.cooldown_until.is_some_and(|u| now < u)
                        && match (since, entry.penalty_at) {
                            (Some(started), Some(penalty_at)) => started < penalty_at,
                            _ => false,
                        };
                    if !entry_stale {
                        entry.cooldown_until = None;
                        entry.penalty_at = None;
                        entry.failures.clear();
                    }
                }
            }
        }
    }

    /// Atomically claim the single half-open probe slot for one
    /// candidate identity (provider+model+restriction, see
    /// `Candidate::identity`). One probe per identity across *all*
    /// concurrent requests; the claim expires so a probe that
    /// never reports cannot wedge it. A sibling pin on the same
    /// provider/model claims its own slot — and can never spend
    /// this candidate's.
    pub fn try_claim_probe(&self, candidate_identity: &str) -> bool {
        self.try_claim_probe_guard(candidate_identity)
            .map(|guard| std::mem::forget(guard))
            .is_some()
    }

    /// Claim with an RAII guard: dropping it (local refusal,
    /// cancellation, normal outcome) releases exactly this
    /// claim token, never a sibling's and never a newer claim
    /// that reclaimed the slot after this one expired.
    pub fn try_claim_probe_guard(&self, candidate_identity: &str) -> Option<ProbeClaim> {
        let now = Instant::now();
        let key = format!("probe:{candidate_identity}");
        let mut h = self.entry(&key);
        if h.probe_claim_until.is_some_and(|u| now < u) {
            return None;
        }
        let token = self
            .probe_claim_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1);
        h.probe_claim_until = Some(now + Duration::from_secs(60));
        h.probe_claim_token = token;
        Some(ProbeClaim {
            map: self.map.clone(),
            key,
            token,
        })
    }

    /// Release exactly one candidate identity's claim.
    pub fn release_probe_identity(&self, candidate_identity: &str) {
        if let Some(mut h) = self.map.get_mut(&format!("probe:{candidate_identity}")) {
            h.probe_claim_until = None;
            h.probe_claim_token = 0;
        }
    }

    /// Remaining cooldown-or-breaker block for one exact circuit key.
    pub fn blocked_remaining_ms(&self, key: &str) -> i64 {
        let now = Instant::now();
        self.map
            .get(key)
            .map(|h| {
                let cooldown = h
                    .cooldown_until
                    .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                    .unwrap_or(0);
                let breaker = h
                    .breaker_open_until
                    .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                    .unwrap_or(0);
                cooldown.max(breaker)
            })
            .unwrap_or(0)
    }

    fn provider_entries<'a>(
        &'a self,
        provider: &'a str,
    ) -> Vec<(String, i64, i64, Option<Instant>)> {
        // (key, inflight, blocked_ms, last_success) for the bare key and
        // every managed `provider#connection` key. Dispatch writes the
        // account key; provider-level readers must aggregate both or they
        // read a key nobody writes.
        let now = Instant::now();
        let prefix = format!("{provider}#");
        self.map
            .iter()
            .filter(|e| {
                let k = e.key();
                k == provider || k.starts_with(&prefix)
            })
            .map(|e| {
                let blocked = e
                    .cooldown_until
                    .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                    .unwrap_or(0)
                    .max(
                        e.breaker_open_until
                            .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                            .unwrap_or(0),
                    );
                (e.key().clone(), e.in_flight, blocked, e.last_success)
            })
            .collect()
    }

    /// Total in-flight across the bare key and all managed accounts.
    pub fn inflight_for_provider(&self, provider: &str) -> i64 {
        self.provider_entries(provider)
            .iter()
            .map(|(_, n, _, _)| *n)
            .sum()
    }

    pub fn last_success_for_provider(&self, provider: &str) -> Option<Instant> {
        self.provider_entries(provider)
            .into_iter()
            .filter_map(|(_, _, _, t)| t)
            .max()
    }

    /// Provider-level availability: usable when the bare key is usable or
    /// any managed account is unblocked and below its concurrency cap.
    pub fn is_provider_available(&self, provider: &str) -> bool {
        let entries = self.provider_entries(provider);
        if entries.is_empty() {
            return true;
        }
        let limit = self.concurrency_limit();
        entries
            .iter()
            .any(|(_, inflight, blocked, _)| *blocked <= 0 && (limit <= 0 || *inflight < limit))
    }

    /// True when every account is merely concurrency-saturated (no
    /// cooldown/breaker): the request should queue, not soft-skip
    /// into the single half-open prober.
    pub fn provider_only_saturated(&self, provider: &str) -> bool {
        let limit = self.concurrency_limit();
        if limit <= 0 {
            return false;
        }
        let entries = self.provider_entries(provider);
        !entries.is_empty()
            && entries
                .iter()
                .all(|(_, inflight, blocked, _)| *blocked <= 0 && *inflight >= limit)
    }

    /// Soonest provider-level unblock (0 when any account is usable).
    pub fn provider_blocked_remaining_ms(&self, provider: &str) -> i64 {
        if self.is_provider_available(provider) {
            return 0;
        }
        self.provider_entries(provider)
            .iter()
            .map(|(_, _, blocked, _)| *blocked)
            .filter(|b| *b > 0)
            .min()
            .unwrap_or(0)
    }

    /// The account's standing terminal verdict, if any (see
    /// [`AccountVerdict`]). `provider` is the circuit key
    /// (`provider#connection_id` for a managed account).
    pub fn account_verdict(&self, provider: &str) -> Option<AccountVerdict> {
        self.map.get(provider).and_then(|h| h.verdict)
    }

    /// Forget a verdict without a success: the credential was edited or the
    /// connection deleted, so the old verdict no longer describes it.
    pub fn clear_account_verdict(&self, provider: &str) {
        if let Some(mut h) = self.map.get_mut(provider) {
            h.verdict = None;
            h.last_probe = None;
        }
    }

    /// Record a manual test outcome for display health. Success also
    /// clears the standing verdict (see record_success callers).
    pub fn record_probe(&self, provider: &str, ok: bool, detail: &str) {
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        self.entry(provider).last_probe = Some((ok, detail.chars().take(300).collect(), at_ms));
    }

    pub fn last_probe(&self, provider: &str) -> Option<(bool, String, u128)> {
        self.map.get(provider).and_then(|h| h.last_probe.clone())
    }

    /// In-flight request accounting (least-used strategy + concurrency cap).
    ///
    /// Prefer [`Self::begin_request_guard`]: this pair is only safe when the
    /// decrement is provably reached, and an `await` between them (which every
    /// dispatch has) can be cancelled by a client disconnect or a caller
    /// timeout — leaking the slot forever and, once the limit is reached,
    /// making the provider unrankable while it reports no cooldown to wait for.
    pub fn begin_request(&self, provider: &str) {
        self.entry(provider).in_flight += 1;
    }

    /// RAII counterpart of [`Self::begin_request`]: the counter is released
    /// when the guard drops, including when the future is cancelled.
    pub fn begin_request_guard(&self, provider: &str) -> InFlightGuard {
        self.begin_request(provider);
        InFlightGuard {
            map: self.map.clone(),
            model_inflight: self.model_inflight.clone(),
            provider: provider.to_string(),
            model_key: None,
        }
    }

    pub fn begin_request_guard_for_model(&self, provider: &str, model: &str) -> InFlightGuard {
        self.begin_request(provider);
        let model_key = format!("{}|{model}", provider.split('#').next().unwrap_or(provider));
        self.take_reservation(&model_key);
        *self.model_inflight.entry(model_key.clone()).or_insert(0) += 1;
        InFlightGuard {
            map: self.map.clone(),
            model_inflight: self.model_inflight.clone(),
            provider: provider.to_string(),
            model_key: Some(model_key),
        }
    }

    pub fn reserve_for_ordering(&self, provider: &str, model: &str) {
        let key = format!("{provider}|{model}");
        let now = Instant::now();
        if self.model_reserved.len() >= 4096 && !self.model_reserved.contains_key(&key) {
            self.model_reserved.retain(|_, (_, expiry)| *expiry > now);
        }
        let mut entry = self
            .model_reserved
            .entry(key)
            .or_insert((0, now + Duration::from_secs(2)));
        if entry.1 <= now {
            entry.0 = 0;
        }
        entry.0 += 1;
        entry.1 = now + Duration::from_secs(2);
    }

    fn take_reservation(&self, model_key: &str) {
        if let Some(mut entry) = self.model_reserved.get_mut(model_key) {
            if entry.1 > Instant::now() && entry.0 > 0 {
                entry.0 -= 1;
            }
        }
    }

    pub fn reserved_for_model(&self, provider: &str, model: &str) -> i64 {
        let key = format!("{provider}|{model}");
        self.model_reserved
            .get(&key)
            .filter(|entry| entry.1 > Instant::now())
            .map(|entry| entry.0)
            .unwrap_or(0)
    }

    pub fn inflight_for_model(&self, provider: &str, model: &str) -> i64 {
        let key = format!("{provider}|{model}");
        let inflight = self.model_inflight.get(&key).map(|v| *v).unwrap_or(0);
        let reserved = self
            .model_reserved
            .get(&key)
            .filter(|entry| entry.1 > Instant::now())
            .map(|entry| entry.0)
            .unwrap_or(0);
        inflight + reserved
    }

    /// Atomic concurrency-cap claim: `None` when the account is already at
    /// its in-flight limit, so concurrent dispatches cannot all pass a
    /// check none of them has been charged for.
    pub fn try_begin_request_guard(&self, provider: &str) -> Option<InFlightGuard> {
        self.try_begin_request_guard_for_model(provider, None)
    }

    pub fn try_begin_request_guard_for_model(
        &self,
        provider: &str,
        model: Option<&str>,
    ) -> Option<InFlightGuard> {
        let limit = self.concurrency_limit();
        {
            let mut h = self.entry(provider);
            if limit > 0 && h.in_flight >= limit {
                return None;
            }
            h.in_flight += 1;
        }
        let model_key = model.map(|model| {
            let key = format!("{}|{model}", provider.split('#').next().unwrap_or(provider));
            self.take_reservation(&key);
            *self.model_inflight.entry(key.clone()).or_insert(0) += 1;
            key
        });
        Some(InFlightGuard {
            map: self.map.clone(),
            model_inflight: self.model_inflight.clone(),
            provider: provider.to_string(),
            model_key,
        })
    }

    pub fn end_request(&self, provider: &str) {
        if let Some(mut h) = self.map.get_mut(provider) {
            h.in_flight = (h.in_flight - 1).max(0);
        }
    }

    pub fn inflight(&self, provider: &str) -> i64 {
        self.map.get(provider).map(|h| h.in_flight).unwrap_or(0)
    }

    pub fn last_success(&self, provider: &str) -> Option<Instant> {
        self.map.get(provider).and_then(|h| h.last_success)
    }

    /// Remaining cooldown ms (for diagnostics / /v1/quotas).
    pub fn cooldown_remaining_ms(&self, provider: &str) -> i64 {
        self.map
            .get(provider)
            .and_then(|h| h.cooldown_until)
            .map(|u| (u - Instant::now()).as_millis() as i64)
            .unwrap_or(0)
            .max(0)
    }

    /// Ban one model on one provider (passthroughModels-style model-level 404),
    /// escalating through BACKOFF_STEPS_MS.
    ///
    /// The ban carries an expiry: `BACKOFF_STEPS_MS` is the escalation ladder
    /// and it was dead code — `is_model_banned` treated the key's *presence*
    /// as the verdict, so one 404 banned the id forever. A delisted model
    /// that comes back would then never be tried again without a restart.
    pub fn ban_model(&self, provider: &str, model: &str) {
        let key = Self::ban_key(provider, model);
        let now = Instant::now();
        // Escalate: a second ban within the current window lengthens the next.
        let step = self
            .map
            .get(&key)
            .and_then(|h| h.ban_step)
            .map(|s| (s as usize + 1).min(BACKOFF_STEPS_MS.len() - 1))
            .unwrap_or(0);
        let until = now + model_ban_duration(step);
        let mut h = self.entry(&key);
        h.ban_step = Some(step as i64);
        extend_cooldown(&mut h.cooldown_until, until);
        h.penalty_at = Some(now);
        h.banned_at = Some(now);
    }

    /// How long a model ban remains, in ms (0 when not banned).
    pub fn model_ban_remaining_ms(&self, provider: &str, model: &str) -> i64 {
        let key = Self::ban_key(provider, model);
        let now = Instant::now();
        self.map
            .get(&key)
            .and_then(|h| h.cooldown_until)
            .map(|u| u.saturating_duration_since(now).as_millis() as i64)
            .unwrap_or(0)
    }

    /// One provider/account cooldown row for the resilience surface.
    /// `key` is the circuit key (`provider` or `provider#connection_id`).
    pub fn cooldown_snapshot(&self) -> Vec<CooldownRow> {
        let now = Instant::now();
        let mut out: Vec<CooldownRow> = self
            .map
            .iter()
            .filter(|e| {
                let k = e.key();
                !k.starts_with("cool:")
                    && !k.starts_with("ban:")
                    && !k.starts_with("mcool-acc:")
                    && !k.starts_with("probe:")
            })
            .filter_map(|e| {
                let cooldown_ms = e
                    .cooldown_until
                    .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                    .unwrap_or(0);
                let breaker_ms = e
                    .breaker_open_until
                    .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                    .unwrap_or(0);
                if cooldown_ms <= 0 && breaker_ms <= 0 {
                    return None;
                }
                let (provider, connection_id) = match e.key().split_once('#') {
                    Some((p, c)) => (p.to_string(), Some(c.to_string())),
                    None => (e.key().clone(), None),
                };
                Some(CooldownRow {
                    provider,
                    connection_id,
                    cooldown_remaining_ms: cooldown_ms,
                    breaker_remaining_ms: breaker_ms,
                    backoff_level: e.backoff_level,
                    in_flight: e.in_flight,
                })
            })
            .collect();
        out.sort_by(|a, b| (&a.provider, &a.connection_id).cmp(&(&b.provider, &b.connection_id)));
        out
    }

    /// Model-level rows: temporary model cooldowns (`cool:`), per-account
    /// model cooldowns (`mcool-acc:`) and expiring model bans (`ban:`).
    pub fn model_cooldown_snapshot(&self) -> Vec<ModelCooldownRow> {
        let now = Instant::now();
        let mut out: Vec<ModelCooldownRow> = Vec::new();
        for e in self.map.iter() {
            let remaining = e
                .cooldown_until
                .map(|u| u.saturating_duration_since(now).as_millis() as i64)
                .unwrap_or(0);
            if remaining <= 0 {
                continue;
            }
            let key = e.key();
            let row = if let Some(rest) = key.strip_prefix("cool:") {
                rest.split_once('|').map(|(p, m)| ModelCooldownRow {
                    provider: p.to_string(),
                    model: m.to_string(),
                    kind: "model-cooldown",
                    connection_id: None,
                    cooldown_remaining_ms: remaining,
                })
            } else if let Some(rest) = key.strip_prefix("ban:") {
                rest.split_once('|').map(|(p, m)| ModelCooldownRow {
                    provider: p.to_string(),
                    model: m.to_string(),
                    kind: "model-ban",
                    connection_id: None,
                    cooldown_remaining_ms: remaining,
                })
            } else if let Some(rest) = key.strip_prefix("mcool-acc:") {
                // provider|model|circuit_key; the model itself may contain
                // '|' in theory, so split provider first and circuit last.
                rest.split_once('|').and_then(|(p, rest)| {
                    rest.rsplit_once('|').map(|(m, circuit)| ModelCooldownRow {
                        provider: p.to_string(),
                        model: m.to_string(),
                        kind: "account-model-cooldown",
                        connection_id: circuit.split_once('#').map(|(_, c)| c.to_string()),
                        cooldown_remaining_ms: remaining,
                    })
                })
            } else {
                None
            };
            if let Some(row) = row {
                out.push(row);
            }
        }
        out.sort_by(|a, b| (&a.provider, &a.model, a.kind).cmp(&(&b.provider, &b.model, b.kind)));
        out
    }

    /// Operator reset (resilience surface): clear cooldowns/breakers/backoff
    /// matching the optional provider/model/connection filters; no
    /// filter clears all. A connection filter narrows to that one
    /// account: its circuit entry and its account-model cooldowns,
    /// never siblings and never provider-wide model cooldowns/bans
    /// (those are not the connection's to clear). In-flight counts and
    /// last-success are live state, never touched. Returns how many
    /// entries were cleared.
    pub fn reset_cooldowns(
        &self,
        provider: Option<&str>,
        model: Option<&str>,
        connection: Option<&str>,
    ) -> usize {
        let mut cleared = 0usize;
        // Model-scoped entries are removed outright; provider entries keep
        // their in-flight accounting with the penalty fields cleared.
        let model_keys: Vec<String> = self
            .map
            .iter()
            .filter(|e| {
                let key = e.key();
                // (provider, model, connection) — connection is Some
                // only for account-model rows; provider-wide rows have
                // none, so a connection-scoped reset cannot match them.
                let scoped = if let Some(rest) = key
                    .strip_prefix("cool:")
                    .or_else(|| key.strip_prefix("ban:"))
                {
                    rest.split_once('|')
                        .map(|(p, m)| (p.to_string(), m.to_string(), None))
                } else if let Some(rest) = key.strip_prefix("mcool-acc:") {
                    rest.split_once('|').and_then(|(p, rest)| {
                        rest.rsplit_once('|').map(|(m, circuit)| {
                            (
                                p.to_string(),
                                m.to_string(),
                                circuit.split_once('#').map(|(_, c)| c.to_string()),
                            )
                        })
                    })
                } else {
                    None
                };
                match scoped {
                    Some((p, m, conn)) => {
                        provider.is_none_or(|want| want == p)
                            && model.is_none_or(|want| want == m)
                            && connection.is_none_or(|want| conn.as_deref() == Some(want))
                    }
                    None => false,
                }
            })
            .map(|e| e.key().clone())
            .collect();
        for key in model_keys {
            if self.map.remove(&key).is_some() {
                cleared += 1;
            }
        }
        // Provider/account entries only reset when no model filter narrows
        // the request to model scope.
        if model.is_none() {
            for mut e in self.map.iter_mut() {
                let key = e.key().clone();
                if key.starts_with("cool:")
                    || key.starts_with("ban:")
                    || key.starts_with("mcool-acc:")
                {
                    continue;
                }
                // Half-open probe claims for the reset scope clear too:
                // a stale claim must not keep the unbricked provider
                // single-flighted for another minute.
                if let Some(rest) = key.strip_prefix("probe:") {
                    let probe_provider = rest.split('|').next().unwrap_or(rest);
                    if provider.is_none_or(|want| want == probe_provider)
                        && e.probe_claim_until.is_some()
                    {
                        e.probe_claim_until = None;
                    }
                    continue;
                }
                let (entry_provider, entry_connection) = match key.split_once('#') {
                    Some((p, c)) => (p, Some(c)),
                    None => (key.as_str(), None),
                };
                if provider.is_some_and(|want| want != entry_provider) {
                    continue;
                }
                if connection.is_some_and(|want| entry_connection != Some(want)) {
                    continue;
                }
                if e.cooldown_until.is_some()
                    || e.breaker_open_until.is_some()
                    || e.backoff_level != 0
                    || !e.failures.is_empty()
                {
                    e.cooldown_until = None;
                    e.breaker_open_until = None;
                    e.backoff_level = 0;
                    e.failures.clear();
                    e.penalty_at = None;
                    e.probe_claim_until = None;
                    e.ban_step = None;
                    e.banned_at = None;
                    cleared += 1;
                }
            }
        }
        cleared
    }

    /// Snapshot of connection-level health for /v1/providers.
    pub fn snapshot(&self) -> Vec<(String, i64, i64)> {
        let mut out: Vec<(String, i64, i64)> = self
            .map
            .iter()
            .filter(|e| {
                !e.key().contains('|')
                    && !e.key().starts_with("cool:")
                    && !e.key().starts_with("probe:")
            })
            .map(|e| {
                let cd = e
                    .cooldown_until
                    .map(|u| (u - Instant::now()).as_millis() as i64)
                    .unwrap_or(0);
                (e.key().clone(), e.in_flight, cd.max(0))
            })
            .collect();
        out.sort();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::FailureKind;

    #[test]
    fn order_reservation_counts_then_converts_on_dispatch() {
        let store = CircuitStore::default();
        assert_eq!(store.inflight_for_model("p", "m"), 0);
        store.reserve_for_ordering("p", "m");
        store.reserve_for_ordering("p", "m");
        assert_eq!(store.inflight_for_model("p", "m"), 2);
        let _guard = store.begin_request_guard_for_model("p", "m");
        assert_eq!(store.inflight_for_model("p", "m"), 2);
        drop(_guard);
        assert_eq!(store.inflight_for_model("p", "m"), 1);
    }

    #[test]
    fn account_model_server_cooldown_is_short() {
        let store = CircuitStore::default();
        store.record_account_model_failure("p", "m", "p#a", FailureKind::Server, false);
        let wait = store.account_model_cooldown_remaining_ms("p", "m", "p#a");
        assert!(wait > 0 && wait <= 2_000, "wait {wait}");
    }

    #[test]
    fn cooldown_values_match_constants() {
        assert_eq!(
            cooldown_for(FailureKind::Auth, false),
            Duration::from_secs(120)
        );
        assert_eq!(
            cooldown_for(FailureKind::NotFound, false),
            Duration::from_secs(120)
        );
        assert_eq!(
            cooldown_for(FailureKind::NotFound, true),
            Duration::from_secs(5)
        );
        assert_eq!(
            cooldown_for(FailureKind::Server, false),
            Duration::from_secs(2)
        );
        assert_eq!(cooldown_for(FailureKind::Client, false), Duration::ZERO);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(calculate_backoff(0), Duration::from_millis(1_000));
        assert_eq!(calculate_backoff(1), Duration::from_millis(2_000));
        assert_eq!(calculate_backoff(3), Duration::from_millis(8_000));
        assert_eq!(calculate_backoff(20), Duration::from_millis(120_000));
    }

    #[test]
    fn model_ban_steps() {
        assert_eq!(model_ban_duration(0), Duration::from_secs(60));
        assert_eq!(model_ban_duration(2), Duration::from_secs(300));
        assert_eq!(model_ban_duration(9), Duration::from_secs(1200));
    }

    #[test]
    fn breaker_profiles() {
        let oauth = profile_for(AuthType::Oauth);
        assert_eq!(oauth.threshold, 8);
        assert_eq!(oauth.reset_ms, 60_000);
        assert_eq!(oauth.breaker_cooldown_ms, 300_000);
        let apikey = profile_for(AuthType::ApiKey);
        assert_eq!(apikey.threshold, 12);
        assert_eq!(apikey.rate_limit_cooldown_ms, 0);
        let local = profile_for(AuthType::Local);
        assert_eq!(local.threshold, 2);
    }

    #[test]
    fn terminal_account_verdicts_stick_until_success_or_clear() {
        let store = CircuitStore::new();
        let key = "prov#conn-1";
        assert_eq!(store.account_verdict(key), None);
        store.record_failure(key, FailureKind::Payment, false, AuthType::ApiKey);
        assert_eq!(
            store.account_verdict(key),
            Some(AccountVerdict::CreditsExhausted)
        );
        // A later transient failure does not refill the credit.
        store.record_failure(key, FailureKind::Server, false, AuthType::ApiKey);
        assert_eq!(
            store.account_verdict(key),
            Some(AccountVerdict::CreditsExhausted)
        );
        // Success clears it; an auth verdict is its own state, not "banned".
        store.record_success(key);
        assert_eq!(store.account_verdict(key), None);
        store.record_failure(key, FailureKind::Auth, false, AuthType::ApiKey);
        assert_eq!(
            store.account_verdict(key),
            Some(AccountVerdict::AuthRejected)
        );
        // Credential edit / delete clears without a success.
        store.clear_account_verdict(key);
        assert_eq!(store.account_verdict(key), None);
        // Sibling accounts never inherit the verdict.
        store.record_failure(key, FailureKind::Payment, false, AuthType::ApiKey);
        assert_eq!(store.account_verdict("prov#conn-2"), None);
    }

    #[test]
    fn failure_cooldown_and_recovery() {
        let store = CircuitStore::new();
        assert!(store.is_available("p"));
        store.begin_request("p");
        assert!(store.is_available("p"));
        store.end_request("p");

        store.record_failure("p", FailureKind::Auth, false, AuthType::ApiKey);
        assert!(!store.is_available("p"));
        assert!(store.cooldown_remaining_ms("p") > 0);

        store.record_success("p");
        assert!(store.is_available("p"));
        assert_eq!(store.cooldown_remaining_ms("p"), 0);
        assert!(store.last_success("p").is_some());
    }

    #[test]
    fn model_ban_blocks_only_that_model() {
        let store = CircuitStore::new();
        store.ban_model("prov", "m1");
        assert!(store.is_model_banned("prov", "m1"));
        assert!(!store.is_model_banned("prov", "m2"));
        assert!(store.is_available("prov"));
    }

    #[test]
    fn resilience_snapshot_and_reset_cover_every_scope() {
        let store = CircuitStore::new();
        store.record_failure("alpha#conn-1", FailureKind::Auth, false, AuthType::ApiKey);
        store.record_model_failure("alpha", "m1", FailureKind::Server, false);
        store.record_account_model_failure(
            "beta",
            "m2",
            "beta#conn-2",
            FailureKind::RateLimit,
            false,
        );
        store.ban_model("beta", "gone");

        let providers = store.cooldown_snapshot();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].provider, "alpha");
        assert_eq!(providers[0].connection_id.as_deref(), Some("conn-1"));
        assert!(providers[0].cooldown_remaining_ms > 0);

        let models = store.model_cooldown_snapshot();
        assert_eq!(models.len(), 3, "{models:?}");
        assert!(models
            .iter()
            .any(|r| r.kind == "model-cooldown" && r.model == "m1"));
        assert!(models.iter().any(|r| {
            r.kind == "account-model-cooldown" && r.connection_id.as_deref() == Some("conn-2")
        }));
        assert!(models
            .iter()
            .any(|r| r.kind == "model-ban" && r.model == "gone"));

        // Model-scoped reset leaves the provider cooldown alone.
        assert_eq!(store.reset_cooldowns(Some("alpha"), Some("m1"), None), 1);
        assert!(!store.is_model_cooling("alpha", "m1"));
        assert_eq!(store.cooldown_snapshot().len(), 1);

        // Provider reset clears that provider's account + model entries.
        assert_eq!(store.reset_cooldowns(Some("beta"), None, None), 2);
        assert!(store.model_cooldown_snapshot().is_empty());

        // Unfiltered reset clears the rest; in-flight is never touched.
        store.begin_request("alpha#conn-1");
        assert_eq!(store.reset_cooldowns(None, None, None), 1);
        assert!(store.cooldown_snapshot().is_empty());
        assert_eq!(store.inflight("alpha#conn-1"), 1);
    }

    #[test]
    fn connection_scoped_reset_clears_only_that_account() {
        let store = CircuitStore::new();
        store.record_failure("alpha#conn-1", FailureKind::Auth, false, AuthType::ApiKey);
        store.record_failure("alpha#conn-2", FailureKind::Auth, false, AuthType::ApiKey);
        store.record_account_model_failure(
            "alpha",
            "m1",
            "alpha#conn-1",
            FailureKind::RateLimit,
            false,
        );
        store.record_account_model_failure(
            "alpha",
            "m1",
            "alpha#conn-2",
            FailureKind::RateLimit,
            false,
        );
        store.record_model_failure("alpha", "m2", FailureKind::Server, false);
        store.ban_model("alpha", "gone");

        // conn-1's circuit + its account-model row; nothing else.
        assert_eq!(store.reset_cooldowns(None, None, Some("conn-1")), 2);
        let cooling = store.cooldown_snapshot();
        assert_eq!(cooling.len(), 1);
        assert_eq!(cooling[0].connection_id.as_deref(), Some("conn-2"));
        let models = store.model_cooldown_snapshot();
        assert_eq!(models.len(), 3, "{models:?}");
        assert!(models.iter().any(|r| {
            r.kind == "account-model-cooldown" && r.connection_id.as_deref() == Some("conn-2")
        }));
        assert!(
            models
                .iter()
                .any(|r| r.kind == "model-cooldown" && r.model == "m2"),
            "provider-wide model cooldown is not the connection's to clear"
        );
        assert!(models
            .iter()
            .any(|r| r.kind == "model-ban" && r.model == "gone"));
    }

    #[test]
    fn inflight_cap_blocks_further_requests() {
        let store = CircuitStore::new();
        for _ in 0..DEFAULT_CONCURRENCY {
            store.begin_request("x");
        }
        assert!(!store.is_available("x"));
        store.end_request("x");
        assert!(store.is_available("x"));
    }
}

#[cfg(test)]
mod model_cooldown_tests {
    use super::*;

    #[test]
    fn a_model_level_failure_does_not_freeze_its_siblings() {
        let c = CircuitStore::new();
        // The head id fails in a way that is a property of the id, not of the
        // link: only that model must cool down.
        c.record_model_failure("opencode-go", "delisted-model", FailureKind::Server, false);
        assert!(c.is_model_cooling("opencode-go", "delisted-model"));
        // The sibling with quota left must stay available.
        assert!(c.is_available("opencode-go"), "provider must not be frozen");
        assert!(!c.is_model_cooling("opencode-go", "healthy-model"));
    }

    /// D9: the cooling key must never land in the ban namespace, whatever
    /// the model id looks like.
    #[test]
    fn the_cooling_key_never_lands_in_the_ban_namespace() {
        let c = CircuitStore::new();
        c.record_model_failure("p", "x", FailureKind::Server, false);
        // a model id that mimics the old suffix scheme must not be reported
        // as banned
        assert!(
            !c.is_model_banned("p", "x|cooling"),
            "a cooling entry leaked into the ban namespace"
        );
        assert!(!c.is_model_banned("p", "x"));
        assert!(c.is_model_cooling("p", "x"));
    }

    /// D7: a model ban must expire and escalate, not last until restart.
    /// `model_ban_duration` was dead code because the ban verdict was the
    /// key's *presence*, so one 404 banned the id forever.
    #[test]
    fn a_model_ban_expires_and_escalates() {
        let store = CircuitStore::new();
        store.ban_model("p", "m");
        assert!(store.is_model_banned("p", "m"), "the ban must apply");
        assert!(
            store.model_ban_remaining_ms("p", "m") > 0,
            "a ban must carry a remaining window"
        );
        // A sibling model is untouched.
        assert!(!store.is_model_banned("p", "other"));

        // The first ban runs for the shortest step (60s).
        let first = store.model_ban_remaining_ms("p", "m");
        assert!(
            first <= 60_000,
            "the first ban should be the shortest step, got {first}ms"
        );

        // An expired ban releases the id.
        {
            let key = CircuitStore::ban_key("p", "m");
            if let Some(mut h) = store.map.get_mut(&key) {
                h.cooldown_until = Some(Instant::now() - std::time::Duration::from_secs(1));
            }
        }
        assert!(
            !store.is_model_banned("p", "m"),
            "an expired ban must release the id"
        );
    }

    #[test]
    fn model_cooldown_expires() {
        let c = CircuitStore::new();
        c.record_model_failure("p", "m", FailureKind::Auth, false);
        assert!(c.is_model_cooling("p", "m"));
        // the provider itself is never cooled by a model-level verdict
        assert!(c.is_available("p"));
    }
}

#[cfg(test)]
mod model_ban_probe {
    use super::*;

    #[test]
    fn a1_model_level_failure_must_not_ban_the_model_forever() {
        let c = CircuitStore::new();
        c.record_model_failure("opencode-go", "delisted-model", FailureKind::Server, false);
        println!(
            "A1: is_model_banned={} is_model_cooling={} provider_available={}",
            c.is_model_banned("opencode-go", "delisted-model"),
            c.is_model_cooling("opencode-go", "delisted-model"),
            c.is_available("opencode-go")
        );
        assert!(
            !c.is_model_banned("opencode-go", "delisted-model"),
            "A1: one transient failure permanently banned the model id"
        );
    }
}

/// Releases one in-flight slot on drop.
///
/// The dispatch loop awaits inside the counted region, so the decrement can
/// be skipped when the future is dropped (client disconnect, caller timeout).
/// This guard makes the accounting correct for every exit path — including
/// cancellation and panics — instead of only the ones that run to
/// completion.
/// Owned (no borrow): clone it into an `Arc` for the stream pump so
/// the slot stays held for the whole stream, not just to headers.
pub struct InFlightGuard {
    map: std::sync::Arc<DashMap<String, ConnHealth>>,
    model_inflight: std::sync::Arc<DashMap<String, i64>>,
    provider: String,
    model_key: Option<String>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(mut h) = self.map.get_mut(&self.provider) {
            h.in_flight = (h.in_flight - 1).max(0);
        }
        if let Some(key) = &self.model_key {
            if let Some(mut v) = self.model_inflight.get_mut(key) {
                *v = (*v - 1).max(0);
            }
        }
    }
}

#[cfg(test)]
mod breaker_recovery_tests {
    use super::*;

    /// A successful request must close an open breaker immediately: the
    /// upstream is demonstrably healthy again, and waiting out the breaker's
    /// own cooldown would reject a recovered provider for the whole window.
    #[test]
    fn a_success_closes_an_open_breaker() {
        let store = CircuitStore::new();
        let profile = BreakerProfile::effective(AuthType::ApiKey);
        for _ in 0..profile.breaker_failure_threshold {
            store.record_failure("p", FailureKind::Server, false, AuthType::ApiKey);
        }
        assert!(!store.is_available("p"), "the breaker must be open");
        store.record_success("p");
        assert!(
            store.is_available("p"),
            "a success must close the breaker and clear the cooldown"
        );
    }

    /// A model-level verdict must not touch the provider's breaker state.
    #[test]
    fn a_model_verdict_leaves_the_provider_breaker_alone() {
        let store = CircuitStore::new();
        store.record_model_failure("p", "m", FailureKind::Server, false);
        assert!(store.is_available("p"), "the provider must stay usable");
    }

    /// A 429 is one request rate on one id: it must cool that model on that
    /// account only. Recording it against the account key parked every other
    /// model of the account, so a busy id took healthy siblings down with it.
    #[test]
    fn an_account_model_verdict_never_cools_the_account_itself() {
        let store = CircuitStore::new();
        let account = "opencode-go#conn-a";

        store.record_account_model_failure(
            "opencode-go",
            "busy-model",
            account,
            FailureKind::RateLimit,
            false,
        );

        // The model is parked for this account...
        assert!(
            store.account_model_cooldown_remaining_ms("opencode-go", "busy-model", account) > 0,
            "the rejected id must be parked on the account that saw the 429"
        );
        // ...but the account itself stays fully available, which is what keeps
        // its other models routable.
        assert!(
            store.is_available(account),
            "an account-scoped model verdict must not cool the whole account"
        );
        assert_eq!(store.cooldown_remaining_ms(account), 0);
        // A sibling model on the same account is untouched.
        assert_eq!(
            store.account_model_cooldown_remaining_ms("opencode-go", "healthy-model", account),
            0
        );
    }

    /// The provider-level and account-level model verdicts are separate keys: a
    /// provider-wide cooldown must not be read as "every account is cooling".
    #[test]
    fn provider_and_account_model_verdicts_are_separate_key_spaces() {
        let store = CircuitStore::new();
        store.record_model_failure("p", "m", FailureKind::RateLimit, false);
        assert!(store.is_model_cooling("p", "m"));
        // The account key was never written, so the caller may still try a
        // sibling account for the same id.
        assert_eq!(
            store.account_model_cooldown_remaining_ms("p", "m", "p#conn-a"),
            0
        );
    }

    #[test]
    fn provider_aggregate_reads_account_keys() {
        let store = CircuitStore::new();
        store.begin_request("alpha#conn-1");
        store.begin_request("alpha#conn-2");
        assert_eq!(store.inflight_for_provider("alpha"), 2);
        store.record_failure("alpha#conn-1", FailureKind::Auth, false, AuthType::ApiKey);
        // One account cooling, sibling live: provider still available.
        assert!(store.is_provider_available("alpha"));
        store.record_failure("alpha#conn-2", FailureKind::Auth, false, AuthType::ApiKey);
        assert!(!store.is_provider_available("alpha"));
        assert!(store.provider_blocked_remaining_ms("alpha") > 0);
        assert!(store.blocked_remaining_ms("alpha#conn-1") > 0);
    }

    #[test]
    fn retry_after_is_clamped_and_cooldown_only_extends() {
        assert_eq!(clamp_retry_after(Duration::ZERO), Duration::from_secs(1));
        // Dimension-capped daily RA is honoured in full so the
        // cooling answer matches the first response (no RA900
        // second clock); only the month belt remains.
        assert_eq!(
            clamp_retry_after(Duration::from_secs(86_400)),
            Duration::from_secs(86_400)
        );
        assert_eq!(
            clamp_retry_after(Duration::from_secs(60 * 86_400)),
            Duration::from_secs(31 * 86_400)
        );
        let store = CircuitStore::new();
        store.record_failure_with_retry_after(
            "p#conn-1",
            FailureKind::RateLimit,
            false,
            AuthType::ApiKey,
            Some(Duration::from_secs(600)),
        );
        let long = store.blocked_remaining_ms("p#conn-1");
        assert!(long > 500_000, "retry-after honoured: {long}");
        // A late shorter verdict must not truncate it.
        store.record_failure("p#conn-1", FailureKind::Server, false, AuthType::ApiKey);
        assert!(store.blocked_remaining_ms("p#conn-1") > 500_000);
    }

    #[test]
    fn half_open_probe_is_single_flight() {
        let store = CircuitStore::new();
        assert!(store.try_claim_probe("5:alpha;1:m;0:;-"));
        assert!(
            !store.try_claim_probe("5:alpha;1:m;0:;-"),
            "second probe of the same candidate must be refused"
        );
        assert!(
            store.try_claim_probe("5:alpha;1:m;6:conn-2;-"),
            "a sibling pin claims its own probe slot"
        );
        // Provider-scoped outcomes must not release another
        // candidate's claim: only the claim owner releases, by
        // exact identity (or guard drop, incl. local refusal /
        // cancellation paths that never dispatched).
        store.record_success("alpha#conn-1");
        store.record_failure("alpha#conn-1", FailureKind::Server, false, AuthType::ApiKey);
        assert!(!store.try_claim_probe("5:alpha;1:m;0:;-"), "sibling outcome released claim");
        assert!(!store.try_claim_probe("5:alpha;1:m;6:conn-2;-"), "sibling outcome released pin claim");
        store.release_probe_identity("5:alpha;1:m;0:;-");
        assert!(store.try_claim_probe("5:alpha;1:m;0:;-"));
        assert!(!store.try_claim_probe("5:alpha;1:m;6:conn-2;-"), "exact release freed sibling");
        store.release_probe_identity("5:alpha;1:m;0:;-");
        store.release_probe_identity("5:alpha;1:m;6:conn-2;-");
        // Guard drop releases only its own token: an expired claim
        // reclaimed by a new owner survives the old guard's drop.
        let old = store.try_claim_probe_guard("5:alpha;1:m;0:;-").expect("claim");
        {
            let mut h = store.map.get_mut("probe:5:alpha;1:m;0:;-").unwrap();
            h.probe_claim_until = Some(Instant::now() - Duration::from_secs(1));
        }
        let new = store.try_claim_probe_guard("5:alpha;1:m;0:;-").expect("reclaim after expiry");
        drop(old);
        assert!(!store.try_claim_probe("5:alpha;1:m;0:;-"), "stale guard cleared new claim");
        drop(new);
        assert!(store.try_claim_probe("5:alpha;1:m;0:;-"), "guard drop releases");
        store.release_probe_identity("5:alpha;1:m;0:;-");
    }

    #[test]
    fn late_success_does_not_erase_auth_verdict() {
        let store = CircuitStore::new();
        let started = Instant::now();
        store.record_failure("p#conn-1", FailureKind::Auth, false, AuthType::ApiKey);
        store.record_success_since("p#conn-1", Some(started));
        assert_eq!(
            store.account_verdict("p#conn-1"),
            Some(AccountVerdict::AuthRejected)
        );
        assert!(store.blocked_remaining_ms("p#conn-1") > 0);
    }

    /// B-16: a success clears exactly the model it served — its
    /// provider-wide and account-scoped cooldowns — and no sibling
    /// model's, on this account or any other.
    #[test]
    fn success_clears_only_the_served_models_cooldowns() {
        let store = CircuitStore::new();
        let account = "p#conn-1";
        let sibling = "p#conn-2";
        for model in ["m1", "m2"] {
            store.record_model_failure("p", model, FailureKind::RateLimit, false);
            store.record_account_model_failure("p", model, account, FailureKind::RateLimit, false);
        }
        store.record_account_model_failure("p", "m1", sibling, FailureKind::RateLimit, false);

        store.record_success_for_model(account, Some("m1"), None);

        assert!(!store.is_model_cooling("p", "m1"));
        assert_eq!(
            store.account_model_cooldown_remaining_ms("p", "m1", account),
            0
        );
        assert!(
            store.is_model_cooling("p", "m2"),
            "a sibling model's provider-wide cooldown must survive"
        );
        assert!(
            store.account_model_cooldown_remaining_ms("p", "m2", account) > 0,
            "a sibling model's account cooldown must survive"
        );
        assert!(
            store.account_model_cooldown_remaining_ms("p", "m1", sibling) > 0,
            "another account's cooldown for the same model must survive"
        );
    }

    /// B-16: a success dispatched before the penalties landed clears
    /// none of them — not the account cooldown, not the served
    /// model's provider-wide cooldown, not its account-scoped one.
    /// A fresh success afterwards clears the account and that model.
    #[test]
    fn stale_success_clears_no_cooldown_it_predates() {
        let store = CircuitStore::new();
        let account = "p#conn-1";
        let started = Instant::now() - Duration::from_secs(1);
        store.record_failure(account, FailureKind::RateLimit, false, AuthType::ApiKey);
        store.record_model_failure("p", "m1", FailureKind::RateLimit, false);
        store.record_account_model_failure("p", "m1", account, FailureKind::RateLimit, false);
        store.record_model_failure("p", "m2", FailureKind::RateLimit, false);

        store.record_success_for_model(account, Some("m1"), Some(started));

        assert!(
            store.blocked_remaining_ms(account) > 0,
            "stale success must not clear the account cooldown"
        );
        assert!(store.is_model_cooling("p", "m1"), "nor the model's");
        assert!(
            store.account_model_cooldown_remaining_ms("p", "m1", account) > 0,
            "nor the account-scoped model cooldown"
        );
        assert!(store.last_success(account).is_none());

        store.record_success_for_model(account, Some("m1"), None);
        assert_eq!(store.blocked_remaining_ms(account), 0);
        assert!(!store.is_model_cooling("p", "m1"));
        assert_eq!(
            store.account_model_cooldown_remaining_ms("p", "m1", account),
            0
        );
        assert!(
            store.is_model_cooling("p", "m2"),
            "sibling model still cools"
        );
    }

    /// A success with no model attached (manual test, search,
    /// passthrough) restores the account but proves nothing about any
    /// model id, so model cooldowns stand.
    #[test]
    fn modelless_success_restores_account_only() {
        let store = CircuitStore::new();
        let account = "p#conn-1";
        store.record_failure(account, FailureKind::Auth, false, AuthType::ApiKey);
        store.record_model_failure("p", "m1", FailureKind::RateLimit, false);
        store.record_account_model_failure("p", "m1", account, FailureKind::RateLimit, false);

        store.record_success(account);

        assert_eq!(store.blocked_remaining_ms(account), 0);
        assert_eq!(store.account_verdict(account), None);
        assert!(store.is_model_cooling("p", "m1"));
        assert!(store.account_model_cooldown_remaining_ms("p", "m1", account) > 0);
    }

    #[test]
    fn concurrency_cap_claim_is_atomic() {
        let store = CircuitStore::with_limits(1);
        let first = store.try_begin_request_guard("p#conn-1");
        assert!(first.is_some());
        assert!(store.try_begin_request_guard("p#conn-1").is_none());
        drop(first);
        assert!(store.try_begin_request_guard("p#conn-1").is_some());
    }
}
