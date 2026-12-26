//! OpenCode **subscription quota discovery** (`/zen/go/v1/usage`).
//!
//! The DSH community quota plugins (`dsh-plugin-balance`, `dsh-quota-panel`,
//! `dsh-quota`, `dsh-hub-oauth-gateway`, `dsh-cost-meter`, Tokdash, EchoBird,
//! `dsh-opencode-go`) all read the same public endpoint:
//!
//! ```text
//! GET https://opencode.ai/zen/go/v1/usage          (alias: /inference/go/v1/usage)
//! Authorization: Bearer <OPENCODE_GO_API_KEY>
//! -> {"usage":{"rolling":{...},"weekly":{...},"monthly":{...}}}
//! ```
//!
//! Each window is `{status: "ok"|"rate-limited", percent: <used 0..100>,
//! resetsAt: <ISO-8601>}`; several plugins also accept the relative
//! `resetInSec`/`resetsInSeconds` spellings. The anonymous **Zen free lane has
//! no quota endpoint at all** — three independent sources state it explicitly
//! (EchoBird `usage_providers/opencode.rs:1`, Tokdash
//! `docs/reference/QUOTA.md:158-159`, `dsh-usage-stats lib/balance.js:7-9`) —
//! so the free lane's budget is only observable through 429/403 feedback,
//! which [`crate::opencode_free`] learns from. This module covers the tier that
//! *does* publish a reading, and turns an exhausted window into a bounded
//! routing gate so the combo falls through to a provider that still has budget.

use serde_json::Value;
use std::sync::{Arc, OnceLock, RwLock};

/// Relative paths tried in order (the second is the newer alias).
pub const USAGE_PATHS: [&str; 2] = ["/usage", "/usage?source=omniroute"];

/// How long a reading stays actionable for routing.
pub const FRESH_MS: u128 = 900_000;
/// Upper bound of the routing gate, even if the reset is further out.
pub const MAX_GATE_MS: u128 = 6 * 3_600_000;
/// Default gate when a window reports exhaustion without a reset time.
pub const DEFAULT_GATE_MS: u128 = 120_000;

/// One rolling/weekly/monthly quota window.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Window {
    pub status: String,
    /// Percentage **already used** (0–100), as the upstream reports it.
    pub used_percent: f64,
    pub resets_at_ms: Option<u128>,
}

impl Window {
    pub fn exhausted(&self) -> bool {
        self.status.eq_ignore_ascii_case("rate-limited") || self.used_percent >= 100.0
    }

    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }
}

/// Account-scoped free-model request counter (OpenRouter
/// `free_model_daily_requests`): requests used today out of the daily
/// allowance, resetting at 00:00 UTC. It belongs to the account, so keys
/// on one account report the same counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct FreeRequests {
    pub used: u64,
    pub limit: u64,
    pub remaining: u64,
}

/// Last known usage, plus where it came from.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Usage {
    pub provider: String,
    pub url: String,
    pub fetched_at_ms: u128,
    pub error: String,
    /// Prepaid balance reported by providers that work this way (OpenRouter,
    /// DeepSeek, Moonshot, SiliconFlow). `None` for windowed subscriptions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rolling: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly: Option<Window>,
    /// Per-key spending cap in USD (OpenRouter `limit`); `None` = no cap
    /// set on the key, which is not the same as a cap of zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    /// USD left under [`Self::limit`] in the current reset window
    /// (OpenRouter `limit_remaining`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_remaining: Option<f64>,
    /// How often the cap resets: `daily`, `weekly` or `monthly`
    /// (OpenRouter `limit_reset`); `None` = the cap never resets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_reset: Option<String>,
    /// Whether the account is on the provider's free tier
    /// (OpenRouter `is_free_tier`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_free_tier: Option<bool>,
    /// Free-model daily request counter, when the provider reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_requests: Option<FreeRequests>,
    /// USD spent by this key, all time (OpenRouter `usage`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_amount: Option<f64>,
    /// USD spent by this key today / this week / this month
    /// (OpenRouter `usage_daily` / `usage_weekly` / `usage_monthly`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_daily: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_weekly: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_monthly: Option<f64>,
}

impl Usage {
    pub fn fresh(&self, now_ms: u128) -> bool {
        self.fetched_at_ms > 0 && now_ms.saturating_sub(self.fetched_at_ms) <= FRESH_MS
    }

    /// The tightest exhausted window, if any.
    pub fn exhausted_window(&self) -> Option<&Window> {
        [self.monthly.as_ref(), self.weekly.as_ref(), self.rolling.as_ref()]
            .into_iter()
            .flatten()
            .find(|window| window.exhausted())
    }
}

fn shared() -> &'static RwLock<Option<Arc<Usage>>> {
    static SHARED: OnceLock<RwLock<Option<Arc<Usage>>>> = OnceLock::new();
    SHARED.get_or_init(|| RwLock::new(None))
}

/// Readings per *credential*, keyed by [`crate::usage_probe::credential_id`].
///
/// A subscription belongs to a key, not to a provider id: the same key
/// registered under two provider names reports one quota. The dashboard groups
/// by this id so those registrations collapse into a single row, and one
/// upstream request per key is enough.
fn per_credential() -> &'static RwLock<std::collections::BTreeMap<String, Arc<Usage>>> {
    static PER_CREDENTIAL: OnceLock<RwLock<std::collections::BTreeMap<String, Arc<Usage>>>> =
        OnceLock::new();
    PER_CREDENTIAL.get_or_init(|| RwLock::new(std::collections::BTreeMap::new()))
}

/// Record a reading against the credential that produced it.
pub fn install_for(credential: &str, mut usage: Usage) {
    if usage.fetched_at_ms == 0 {
        usage.fetched_at_ms = now_ms();
    }
    let usage = Arc::new(usage);
    per_credential()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(credential.to_string(), usage);
}

/// Every credential reading taken so far, in stable key order.
pub fn snapshot_all() -> std::collections::BTreeMap<String, Arc<Usage>> {
    per_credential()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// The reading for one credential, if any. Falls back to the shared
/// reading when it was taken for this provider: `install` (manual refresh,
/// tests) records the provider-level reading, and the routing gate reads it
/// by provider id before trying account keys.
pub fn snapshot_for(credential: &str) -> Option<Arc<Usage>> {
    if let Some(usage) = per_credential()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .cloned()
    {
        return Some(usage);
    }
    snapshot().filter(|usage| usage.provider == credential)
}

/// Forget every per-credential reading (tests, re-keying).
pub fn clear_per_credential() {
    per_credential()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Current reading, if one was ever taken.
pub fn snapshot() -> Option<Arc<Usage>> {
    shared().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Install a reading (also used by tests and the manual refresh endpoint).
pub fn install(mut usage: Usage) {
    if usage.fetched_at_ms == 0 {
        usage.fetched_at_ms = now_ms();
    }
    *shared().write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(usage));
}

/// Forget the reading (tests, and a manual reset after re-keying).
pub fn clear() {
    *shared().write().unwrap_or_else(|e| e.into_inner()) = None;
    clear_per_credential();
}

/// Serializes the tests that install the process-wide reading.
///
/// Shared across modules: the routing gate in `chat_core` reads the same
/// snapshot, so its tests must not race this module's own.
#[cfg(test)]
pub(crate) fn serial_test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

pub fn now_ms() -> u128 {
    crate::time::now_ms_u128()
}

/// Build the usage URL from a provider base (`https://opencode.ai/zen/go/v1`).
pub fn usage_url(base: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), USAGE_PATHS[0])
}

fn parse_window(value: &Value) -> Option<Window> {
    let object = value.as_object()?;
    let status = object
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("ok")
        .to_string();
    let used_percent = object
        .get("percent")
        .or_else(|| object.get("usedPercent"))
        .or_else(|| object.get("used_percent"))
        .and_then(|p| p.as_f64())
        .filter(|p| p.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 100.0);
    let resets_at_ms = object
        .get("resetsAt")
        .or_else(|| object.get("resets_at"))
        .and_then(|v| v.as_str())
        .and_then(parse_iso_ms)
        .or_else(|| {
            // Relative fallbacks used by some clients.
            object
                .get("resetInSec")
                .or_else(|| object.get("resetsInSeconds"))
                .or_else(|| object.get("reset_in_sec"))
                .and_then(|v| v.as_f64())
                .map(|secs| now_ms().saturating_add((secs.max(0.0) * 1000.0) as u128))
        });
    Some(Window { status, used_percent, resets_at_ms })
}

/// Parse the `usage` envelope; `None` when the payload carries no window at all.
pub fn parse_usage(provider: &str, url: &str, body: &Value) -> Option<Usage> {
    let usage = body.get("usage").unwrap_or(body);
    let rolling = usage.get("rolling").and_then(parse_window);
    let weekly = usage.get("weekly").and_then(parse_window);
    let monthly = usage.get("monthly").and_then(parse_window);
    if rolling.is_none() && weekly.is_none() && monthly.is_none() {
        return None;
    }
    Some(Usage {
        provider: provider.to_string(),
        url: url.to_string(),
        fetched_at_ms: now_ms(),
        error: String::new(),
        rolling,
        weekly,
        monthly,
        ..Default::default()
    })
}

/// A JSON number, or a numeric string (vendors send both).
fn json_num(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(text) => text.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

/// A non-negative request count, as a number or numeric string.
fn json_count(value: Option<&Value>) -> Option<u64> {
    let n = json_num(value)?;
    (0.0..=1e12).contains(&n).then_some(n as u64)
}

/// A plausible money amount: finite, non-negative, not absurd. An
/// implausible figure is a parser/schema mismatch, not a healthy balance.
fn plausible_money(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && (0.0..=1e9).contains(v))
}

/// Parse a balance-style payload into a [`Usage`].
///
/// Vendors disagree on both the shape and the field names, so this accepts the
/// documented spellings rather than one exact path:
///
///  * DeepSeek  `{"balance_infos":[{"total_balance":"12.34","currency":"CNY"}]}`
///  * Moonshot  `{"data":{"available_balance":12.34}}`
///  * SiliconFlow `{"data":{"balance":"12.34"}}`
///  * grant minus spend `{"data":{"total_credits":10,"total_usage":9.57}}`
///
/// OpenRouter does not use this parser: its `/key` payload is a per-key cap
/// plus a free-request counter, not an account balance (see
/// [`parse_openrouter_key`]).
///
/// A payload that yields no number returns `None`, so an unexpected vendor page
/// (an HTML error, a schema change) surfaces as "not fetched" instead of `0`.
pub fn parse_balance(provider: &str, url: &str, body: &Value) -> Option<Usage> {
    let data = body.get("data").unwrap_or(body);

    // Money left: try explicit balances first.
    let direct = json_num(data.get("balance"))
        .or_else(|| json_num(data.get("available_balance")))
        .or_else(|| json_num(data.get("total_balance")))
        .or_else(|| json_num(body.get("balance")))
        .or_else(|| {
            // DeepSeek keeps balances in an array of currency entries.
            body.get("balance_infos")
                .and_then(|b| b.as_array())
                .and_then(|a| a.iter().find_map(|e| json_num(e.get("total_balance"))))
        });

    // Grant minus spend.
    let granted = json_num(data.get("total_credits"));
    let spent = json_num(data.get("total_usage"));
    let from_grant = match (granted, spent) {
        (Some(g), Some(s)) => Some(g - s),
        _ => None,
    };

    let balance = plausible_money(direct.or(from_grant))?;
    let currency = body
        .get("balance_infos")
        .and_then(|b| b.as_array())
        .and_then(|a| {
            a.iter()
                .find(|e| json_num(e.get("total_balance")).is_some())
                .or_else(|| a.first())
        })
        .and_then(|e| e.get("currency"))
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .or_else(|| data.get("currency").and_then(|c| c.as_str()).map(str::to_string))
        .or_else(|| {
            // Grant/spend credits are USD by definition.
            (granted.is_some() || spent.is_some()).then(|| "USD".to_string())
        });

    Some(Usage {
        provider: provider.to_string(),
        url: url.to_string(),
        fetched_at_ms: now_ms(),
        error: String::new(),
        balance: Some(balance),
        currency,
        ..Default::default()
    })
}

/// Parse OpenRouter's `GET /api/v1/key` payload (legacy alias `/auth/key`).
///
/// ```text
/// {"data":{"limit":10.0,"limit_remaining":7.5,"limit_reset":"monthly",
///          "usage":2.5,"usage_daily":0.1,"usage_weekly":1.0,
///          "usage_monthly":2.5,"is_free_tier":false,
///          "free_model_daily_requests":{"used":3,"limit":1000,"remaining":997}}}
/// ```
///
/// `limit` is a per-key USD spending cap and is `null` when no cap is set —
/// the common case, and always the case for free-tier keys. The old probe
/// read `/api/v1/credits`, which regular keys cannot use (403) and which
/// reports a free account as a misleading $0 balance. So `balance` here is
/// `limit_remaining` **only when a cap exists**; a capless or free key has
/// no balance to report, and its reading is the free-request counter
/// (20 RPM; 50 free-model requests/day, 1000/day once the account has
/// bought credits) plus the usage amounts. A payload carrying only the
/// free counter is still a valid reading.
pub fn parse_openrouter_key(provider: &str, url: &str, body: &Value) -> Option<Usage> {
    let data = body.get("data").unwrap_or(body);
    if !data.is_object() {
        return None;
    }
    let limit = json_num(data.get("limit"));
    let limit_remaining = json_num(data.get("limit_remaining"));
    let limit_reset = data
        .get("limit_reset")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reset| matches!(*reset, "daily" | "weekly" | "monthly"))
        .map(str::to_string);
    let is_free_tier = data.get("is_free_tier").and_then(Value::as_bool);
    let usage_amount = json_num(data.get("usage"));
    let usage_daily = json_num(data.get("usage_daily"));
    let usage_weekly = json_num(data.get("usage_weekly"));
    let usage_monthly = json_num(data.get("usage_monthly"));

    let free_requests = data.get("free_model_daily_requests").and_then(|counter| {
        let used = json_count(counter.get("used"));
        let limit = json_count(counter.get("limit"));
        let remaining = json_count(counter.get("remaining"));
        // Any two of the three determine the third; one alone would force
        // inventing the others, so it does not count as a counter.
        match (used, limit, remaining) {
            (Some(used), Some(limit), Some(remaining)) => {
                Some(FreeRequests { used, limit, remaining })
            }
            (Some(used), Some(limit), None) => Some(FreeRequests {
                used,
                limit,
                remaining: limit.saturating_sub(used),
            }),
            (Some(used), None, Some(remaining)) => Some(FreeRequests {
                used,
                limit: used.saturating_add(remaining),
                remaining,
            }),
            (None, Some(limit), Some(remaining)) => Some(FreeRequests {
                used: limit.saturating_sub(remaining),
                limit,
                remaining,
            }),
            _ => None,
        }
    });

    let has_money = limit.is_some()
        || limit_remaining.is_some()
        || usage_amount.is_some()
        || usage_daily.is_some()
        || usage_weekly.is_some()
        || usage_monthly.is_some();
    if !has_money && free_requests.is_none() && is_free_tier.is_none() {
        return None;
    }

    Some(Usage {
        provider: provider.to_string(),
        url: url.to_string(),
        fetched_at_ms: now_ms(),
        error: String::new(),
        // Money left under the cap, and only under a cap: with no cap
        // there is no balance, and reporting $0 would read as exhausted.
        balance: limit.and(limit_remaining),
        currency: has_money.then(|| "USD".to_string()),
        limit,
        limit_remaining,
        limit_reset,
        is_free_tier,
        free_requests,
        usage_amount,
        usage_daily,
        usage_weekly,
        usage_monthly,
        ..Default::default()
    })
}

/// One quota GET through the connection's egress, exactly as
/// `upstream_quota::call` does it: `exit_for_egress` resolves the account
/// pin / provider assignment / relay / pool, an unresolvable pin errors
/// instead of dialing direct with the credential (fail-closed), and relay
/// headers ride along. Only the transport exit changes — the request
/// itself (authorization, accept, the caller's user-agent) is byte-for-byte
/// what the direct dial sent, and egress headers may not replace those
/// three, so the OpenCode lane's fingerprint survives a pinned exit.
///
/// `Err` is an egress/transport/read failure; an HTTP error status is
/// returned as `(status, body)` so callers can try a fallback URL.
async fn egress_get(
    state: &crate::state::AppState,
    target: &CredentialTarget,
    url: &str,
    user_agent: &str,
    admin_triggered: bool,
) -> Result<(u16, String), String> {
    // Per-dial, not per-target: a probe loops fallback URLs, and a
    // row designated/retargeted mid-fetch must not be dialed again.
    if admin_triggered && !admin_target_still_allowed(state, target) {
        return Err("quota dial skipped: target no longer admin-refreshable".to_string());
    }
    // A literal internal dial URL needs the row's allowInternal
    // opt-in on every trigger, operator and background included —
    // the same refusal test/sync/provider-sync return. Base-derived
    // usage probes (StepFun, Xiaomi token-plan) build the URL from
    // the stored base, so a stored/imported internal base reached
    // this dial with the credential attached. Judged on the fresh
    // row: opting out mid-fetch stops the next dial, and a deleted
    // row is not dialled. The env-fallback target has no row; its
    // base is operator config, gated for admin at collection.
    if !target.connection_id.is_empty()
        && crate::server::providers_admin::url_host_is_internal(url)
    {
        let opted_in = state
            .provider_connections
            .get(&target.connection_id)
            .is_some_and(|row| row.allow_internal_effective());
        if !opted_in {
            return Err(
                "quota dial skipped: base URL host is an internal/loopback address; set allowInternal to reach it deliberately"
                    .to_string(),
            );
        }
    }
    let (exit, headers) = state
        .exit_for_egress(
            &target.provider,
            &target.connection_id,
            target.proxy_url.as_deref(),
            url,
            None,
            Vec::new(),
        )
        .map_err(|e| format!("egress unavailable: {}", e.message))?;
    let (client, final_url) = match exit {
        crate::upstream::executor::Exit::Direct => (
            state.upstream.direct_client(),
            url.to_string(),
        ),
        crate::upstream::executor::Exit::Pinned { client, url_override, .. } => {
            (client, url_override.unwrap_or_else(|| url.to_string()))
        }
    };
    let mut req = client
        .get(&final_url)
        .header("authorization", format!("Bearer {}", target.key.trim()))
        .header("accept", "application/json")
        .header("user-agent", user_agent)
        .timeout(std::time::Duration::from_secs(20));
    for (name, value) in headers {
        // Relay/custom egress headers ride along, but never over the
        // lane's own authorization/accept/user-agent.
        if ["authorization", "accept", "user-agent"]
            .iter()
            .any(|own| name.eq_ignore_ascii_case(own))
        {
            continue;
        }
        req = req.header(name, value);
    }
    let response = req.send().await.map_err(|e| format!("request failed: {e}"))?;
    let status = response.status().as_u16();
    // Bounded read; a read error is reported, never an empty body.
    let text = if (200..300).contains(&status) {
        crate::upstream::executor::read_response_text_capped(
            response,
            crate::upstream::executor::MAX_CONTROL_BODY_BYTES,
        )
        .await
        .map_err(|e| format!("usage endpoint body read failed: {e}"))?
    } else {
        crate::upstream::executor::read_response_error_text(
            response,
            crate::upstream::executor::MAX_ERROR_BODY_BYTES,
        )
        .await
        .map_err(|e| format!("usage endpoint body read failed: {e}"))?
    };
    Ok((status, text))
}

/// Fetch usage for an arbitrary probe target (windowed or balance).
///
/// The OpenCode lane does not come through here (it keeps its own request
/// shape in [`fetch`]); everything else goes through this generic form,
/// trying the probe's fallback URLs in order when the primary answers an
/// HTTP error or an unparseable payload. An egress/transport failure does
/// not fall back: the same exit would fail again, and a pinned credential
/// must never be retried direct.
pub async fn fetch_probe(
    state: &crate::state::AppState,
    target: &CredentialTarget,
    admin_triggered: bool,
) -> Result<Usage, String> {
    let probe = target
        .probe
        .ok_or_else(|| "no probe for the usage endpoint".to_string())?;
    if !crate::config::is_usable_api_key(&target.key) {
        return Err("no credential for the usage endpoint".to_string());
    }
    let mut last_error = String::new();
    for url in probe.usage_urls(&target.base) {
        let (status, text) = egress_get(state, target, &url, "omniroute-rust", admin_triggered).await?;
        if !(200..300).contains(&status) {
            last_error = format!(
                "usage endpoint returned HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            );
            continue;
        }
        let body: Value = match serde_json::from_str(&text) {
            Ok(body) => body,
            Err(error) => {
                last_error = format!("invalid JSON: {error}");
                continue;
            }
        };
        let parsed = match probe.shape() {
            crate::usage_probe::UsageShape::Windowed => parse_usage(&target.provider, &url, &body),
            crate::usage_probe::UsageShape::Balance => {
                probe.parse_balance(&target.provider, &url, &body)
            }
        };
        match parsed {
            Some(usage) => return Ok(usage),
            None => {
                last_error = match probe.shape() {
                    crate::usage_probe::UsageShape::Windowed => {
                        "usage payload carried no window".to_string()
                    }
                    crate::usage_probe::UsageShape::Balance => {
                        "payload carried no balance".to_string()
                    }
                };
            }
        }
    }
    Err(last_error)
}

/// Minimal RFC 3339 → epoch ms (the upstream always sends `...Z`).
pub fn parse_iso_ms(value: &str) -> Option<u128> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| value.get(range)?.parse::<i64>().ok();
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month)
        || day < 1
        || day > month_days[(month - 1) as usize]
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
    {
        return None;
    }
    // Zone: Z/z or ±HH:MM offset (previously ignored, shifting resets).
    let tail = &value[19.min(value.len())..];
    let offset_secs: i64 = if tail.starts_with(['Z', 'z']) || tail.is_empty() {
        0
    } else if let Some(pos) = tail.rfind(['+', '-']) {
        let sign = if tail.as_bytes()[pos] == b'-' { -1 } else { 1 };
        let zone = &tail[pos + 1..];
        let (zh, zm) = zone.split_once(':').unwrap_or((zone, "0"));
        let zh: i64 = zh.parse().ok()?;
        let zm: i64 = zm.parse().ok()?;
        if zh > 23 || zm > 59 {
            return None;
        }
        sign * (zh * 3600 + zm * 60)
    } else {
        0
    };
    // days since epoch (civil-from-days, Howard Hinnant's algorithm)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_secs;
    Some((seconds.max(0) as u128) * 1000)
}

/// GET the OpenCode usage endpoint with a bearer key.
///
/// The request shape is unchanged (the lane is fingerprint-sensitive:
/// same headers, same user-agent); only the transport exit now follows
/// the connection's egress pin like every other quota fetch.
pub async fn fetch(
    state: &crate::state::AppState,
    target: &CredentialTarget,
    admin_triggered: bool,
) -> Result<Usage, String> {
    if !crate::config::is_usable_api_key(&target.key) {
        return Err("no credential for the usage endpoint".to_string());
    }
    let url = usage_url(&target.base);
    let (status, text) = egress_get(state, target, &url, "opencode/latest/2.0.29/cli", admin_triggered).await?;
    if !(200..300).contains(&status) {
        // 401/403 mean "no subscription for this key" — a neutral state, not a
        // gateway error (parity with `dsh-cost-meter`'s soft handling).
        return Err(format!("usage endpoint returned HTTP {status}: {}", text.chars().take(200).collect::<String>()));
    }
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("invalid JSON: {e}"))?;
    parse_usage(&target.provider, &url, &body).ok_or_else(|| "usage payload carried no window".to_string())
}

/// One refresh round for one OpenCode credential; records the reading or
/// the error in the single-value slot the routing gate reads.
pub async fn refresh(state: &crate::state::AppState, target: &CredentialTarget) -> Result<Usage, String> {
    match fetch(state, target, false).await {
        Ok(usage) => {
            install(usage.clone());
            Ok(usage)
        }
        Err(error) => {
            install(Usage {
                provider: target.provider.clone(),
                url: usage_url(&target.base),
                fetched_at_ms: now_ms(),
                error: error.clone(),
                ..Default::default()
            });
            Err(error)
        }
    }
}

/// Routing gate: when a fresh reading shows an exhausted window, hand back the
/// instant the gate should lift (the window reset, bounded). `None` means
/// "no quota evidence — dispatch normally", which is also what a stale reading
/// returns, so a broken probe can never black-hole a provider.
pub fn gate_until_ms(now: u128) -> Option<u128> {
    let usage = snapshot()?;
    if !usage.fresh(now) {
        return None;
    }
    let window = usage.exhausted_window()?;
    let until = window
        .resets_at_ms
        .filter(|reset| *reset > now)
        .unwrap_or_else(|| now.saturating_add(DEFAULT_GATE_MS));
    Some(until.min(now.saturating_add(MAX_GATE_MS)))
}

/// Is the subscription tier currently gated by its own quota reading?
pub fn gated(now: u128) -> Option<u128> {
    gate_until_ms(now).map(|until| until.saturating_sub(now))
}

/// Whether the gate's recovery time is *known* (the window published a future
/// `resetsAt`).
///
/// The pass-1 half-open probe exists to escape cooldowns whose recovery is
/// unknown — without it one transient failure would hard-fail the whole window.
/// A published reset is the opposite case: the tier cannot serve before it, so
/// probing only burns a guaranteed 429 on every request until then. Callers use
/// this to skip such a candidate outright.
pub fn gate_has_known_reset(now: u128) -> bool {
    snapshot()
        .filter(|usage| usage.fresh(now))
        .and_then(|usage| usage.exhausted_window().and_then(|window| window.resets_at_ms))
        .is_some_and(|reset| reset > now)
}

/// Background refresher: immediate reading, then the steady cadence.
pub fn spawn_background(state: Arc<crate::state::AppState>, ttl_seconds: u64) {
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
            .redirect(crate::upstream::executor::same_origin_redirect_policy())
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!("opencode quota: http client failed: {error}");
                return;
            }
        };
        let ttl = ttl_seconds.max(60);
        loop {
            refresh_all_credentials(&state, &client).await;
            crate::sleep_wall(std::time::Duration::from_secs(ttl)).await;
        }
    });
}

/// One credential that can be asked for usage.
#[derive(Clone)]
pub struct CredentialTarget {
    /// Fingerprint (`usage_probe::credential_id`); never the raw key.
    pub credential: String,
    /// A provider id this credential is registered under (used for base URL).
    pub provider: String,
    /// The connection this credential was read from; its egress pin and
    /// custom headers govern the quota fetch. Empty for the env-key
    /// fallback, which has no connection.
    pub connection_id: String,
    /// The connection's own proxy pin, when it has one. Passed to
    /// `exit_for_egress` as the required proxy, so an unresolvable pin
    /// fails closed instead of dialing direct with the credential.
    pub proxy_url: Option<String>,
    /// Extras headers snapshot: `exit_for_egress` reads them fresh at
    /// dial time, so the admin re-gate compares against this.
    pub headers: Vec<crate::server::providers_admin::ConnectionHeader>,
    pub key: String,
    pub base: String,
    /// `None` for the OpenCode lane (which keeps its own request shape);
    /// `Some` for every other probe.
    pub probe: Option<&'static dyn crate::usage_probe::UsageProbe>,
}

impl std::fmt::Debug for CredentialTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The probe is a trait object, so print its id rather than deriving.
        f.debug_struct("CredentialTarget")
            .field("credential", &self.credential)
            .field("provider", &self.provider)
            .field("connection_id", &self.connection_id)
            .field("base", &self.base)
            .field("probe", &self.probe.map(|p| p.id()))
            .finish()
    }
}

/// Every distinct credential the dashboard should report on.
///
/// Deduplicated by key: a subscription registered under several provider ids is
/// one quota and must be fetched once. Only *connected* providers are included,
/// so the dashboard never advertises a provider the operator has not set up.
pub fn credential_targets(state: &crate::state::AppState) -> Vec<CredentialTarget> {
    credential_targets_scoped(state, false)
}

fn credential_targets_scoped(
    state: &crate::state::AppState,
    admin_triggered: bool,
) -> Vec<CredentialTarget> {
    let mut out: Vec<CredentialTarget> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Env-fallback eligibility judges the unfiltered managed set:
    // admin filtering must not conjure a target operator refresh
    // would not fetch.
    let mut managed_any = false;
    // Any designated row at all — even disabled, keyless, or
    // probe-uncovered — suppresses the admin env fallback: the
    // config/overlay/env credential may be that operator key in
    // another form, and admin must not dial it.
    let mut designated_any = false;

    for conn in state.provider_connections.all_unmasked() {
        designated_any |= conn.free_lane_account;
        if !conn.enabled {
            continue;
        }
        let Some(key) = conn.api_key.clone().filter(|k| !k.trim().is_empty()) else {
            continue;
        };
        let base = conn
            .base_url
            .clone()
            .filter(|b| !b.trim().is_empty())
            .or_else(|| state.config.base_url_for(&state.registry, &conn.provider))
            .unwrap_or_else(|| "https://opencode.ai/zen/go/v1".to_string());
        // Host-bound: a custom-base connection's key is never sent to
        // the provider's official usage host.
        let Some(probe) = crate::usage_probe::probe_for_host(&conn.provider, Some(&base)) else {
            continue;
        };
        managed_any = true;
        // A literal internal base without the per-connection
        // allowInternal opt-in is not dialled for any caller,
        // operator and background cadence included — the same
        // refusal test/sync/provider-sync return. Only base-derived
        // usage probes (StepFun, Xiaomi token-plan) can carry an
        // internal base this far; fixed-host probes already failed
        // probe_for_host above. Skip before credential dedupe so a
        // public twin of the same key still refreshes.
        if crate::server::providers_admin::url_host_is_internal(&base)
            && !conn.allow_internal_effective()
        {
            continue;
        }
        // Admin-triggered refresh must not dial an internal endpoint
        // or egress, nor an operator-designated free-lane credential;
        // skip before credential dedupe so a public twin of the same
        // key still refreshes. managed_any is already set, so a
        // designated-only deployment does not conjure the env
        // fallback below.
        if admin_triggered
            && (conn.free_lane_account
                || crate::server::admin::connection_dial_is_internal(state, &conn))
        {
            continue;
        }
        let credential = crate::usage_probe::credential_id(&key);
        if !seen.insert(credential.clone()) {
            continue;
        }
        // The OpenCode lane keeps its dedicated request path (the free lane is
        // fingerprint-sensitive), so it is flagged as "no probe" here.
        let probe = (probe.id() != "opencode").then_some(probe);
        out.push(CredentialTarget {
            credential,
            provider: conn.provider.clone(),
            connection_id: conn.id.clone(),
            proxy_url: conn.proxy_url.clone(),
            headers: state.provider_connections.extras(&conn.id).headers,
            key,
            base,
            probe,
        });
    }

    // A single-credential deployment (env key, no managed connection) keeps the
    // previous behaviour so the routing gate still has a reading.
    if out.is_empty() && !managed_any && !(admin_triggered && designated_any) {
        if let Some(key) = state
            .api_key_for("opencode-go")
            .or_else(|| std::env::var("OPENCODE_GO_API_KEY").ok())
        {
            let base = state
                .base_url_for(&state.registry, "opencode-go")
                .unwrap_or_else(|| "https://opencode.ai/zen/go/v1".to_string());
            if admin_triggered
                && (crate::server::providers_admin::url_host_is_internal(&base)
                    || crate::server::admin::egress_is_internal(
                        state,
                        "opencode-go",
                        "",
                        None,
                    ))
            {
                return out;
            }
            out.push(CredentialTarget {
                credential: crate::usage_probe::credential_id(&key),
                provider: "opencode-go".to_string(),
                connection_id: String::new(),
                proxy_url: None,
                headers: Vec::new(),
                key,
                base,
                probe: None,
            });
        }
    }
    out
}

/// Refresh every credential, then publish the tightest reading to the
/// single-value slot the routing gate reads.
pub async fn refresh_all_credentials(
    state: &crate::state::AppState,
    client: &reqwest::Client,
) -> usize {
    refresh_all_credentials_scoped(state, client, false).await
}

/// Refresh triggered by a management principal: an admin API key
/// refreshes only public, non-designated targets.
pub async fn refresh_all_credentials_for_principal(
    state: &crate::state::AppState,
    client: &reqwest::Client,
    admin_triggered: bool,
) -> usize {
    refresh_all_credentials_scoped(state, client, admin_triggered).await
}

/// Execution-time re-gate for an admin-triggered target snapshot.
/// Targets queue behind the bounded fan-out; an operator could
/// designate, retarget internal, rotate, disable or delete the row
/// after collection, and dialing the stale snapshot would use the
/// designated/internal credential or egress anyway. The fresh row
/// must still be public, non-designated, enabled, and identical in
/// every field the dial uses, extras headers included. Effective
/// egress is resolved fresh by `exit_for_egress`; a public egress
/// identity shared with a designated row is provider routing, not
/// the designated credential, and stays admin-refreshable — an
/// internal egress is refused here. The env-fallback target (no
/// row) must still be the configured env credential on a public
/// dial, with no managed/designated row having appeared since.
fn admin_target_still_allowed(state: &crate::state::AppState, target: &CredentialTarget) -> bool {
    if target.connection_id.is_empty() {
        let key = state
            .api_key_for("opencode-go")
            .or_else(|| std::env::var("OPENCODE_GO_API_KEY").ok());
        let base = state
            .base_url_for(&state.registry, "opencode-go")
            .unwrap_or_else(|| "https://opencode.ai/zen/go/v1".to_string());
        let managed_appeared = state
            .provider_connections
            .all_unmasked()
            .iter()
            .any(|conn| {
                conn.free_lane_account
                    || (conn.enabled
                        && conn
                            .api_key
                            .as_deref()
                            .is_some_and(|k| !k.trim().is_empty())
                        && crate::usage_probe::probe_for_host(
                            &conn.provider,
                            Some(
                                &conn
                                    .base_url
                                    .clone()
                                    .filter(|b| !b.trim().is_empty())
                                    .or_else(|| {
                                        state
                                            .config
                                            .base_url_for(&state.registry, &conn.provider)
                                    })
                                    .unwrap_or_else(|| {
                                        "https://opencode.ai/zen/go/v1".to_string()
                                    }),
                            ),
                        )
                        .is_some())
            });
        return !managed_appeared
            && key.as_deref() == Some(target.key.as_str())
            && base == target.base
            && !crate::server::providers_admin::url_host_is_internal(&base)
            && !crate::server::admin::egress_is_internal(state, "opencode-go", "", None);
    }
    let Some(conn) = state.provider_connections.get(&target.connection_id) else {
        return false;
    };
    if !conn.enabled
        || conn.free_lane_account
        || crate::server::admin::connection_dial_is_internal(state, &conn)
        || conn.provider != target.provider
        || conn.api_key.as_deref() != Some(target.key.as_str())
        || conn.proxy_url != target.proxy_url
        || state.provider_connections.extras(&conn.id).headers != target.headers
    {
        return false;
    }
    let base = conn
        .base_url
        .clone()
        .filter(|b| !b.trim().is_empty())
        .or_else(|| state.config.base_url_for(&state.registry, &conn.provider))
        .unwrap_or_else(|| "https://opencode.ai/zen/go/v1".to_string());
    base == target.base
        && crate::usage_probe::probe_for_host(&conn.provider, Some(&base)).is_some()
}

/// Acquire the refresh flight, or `None` to coalesce onto the
/// round that just ran. Uncontended acquisition always starts a
/// new round and stamps its admin-filtered flag into the payload.
/// A contended waiter reads the finished round's flag from the
/// payload while holding the lock, so no third caller can swap the
/// flag between the wait and the read: an operator waiter on an
/// admin-filtered round reruns (stamping its own flag), everyone
/// else coalesces, leaving the payload for the next waiter.
async fn flight_acquire<'a>(
    flight: &'a tokio::sync::Mutex<Option<bool>>,
    admin_triggered: bool,
) -> Option<tokio::sync::MutexGuard<'a, Option<bool>>> {
    match flight.try_lock() {
        Ok(mut guard) => {
            *guard = Some(admin_triggered);
            Some(guard)
        }
        Err(_) => {
            let mut guard = flight.lock().await;
            if admin_triggered || guard.as_ref() != Some(&true) {
                None
            } else {
                *guard = Some(false);
                Some(guard)
            }
        }
    }
}

async fn refresh_all_credentials_scoped(
    state: &crate::state::AppState,
    // Retained for call-site compatibility: egress resolution owns the
    // client choice now (pinned client, or the shared direct client),
    // so an ambient client must not be dialed with a credential whose
    // connection is pinned elsewhere.
    _client: &reqwest::Client,
    admin_triggered: bool,
) -> usize {
    // Single-flight: a manual refresh racing the background round
    // (or a second manual click) coalesces onto the running round
    // instead of fanning out a duplicate probe per credential. The
    // waiter returns 0 — the readings it wanted are the ones the
    // running round just installed. An admin waiter coalescing onto
    // an operator/background round therefore receives that round's
    // readings in its response; the dial was operator-triggered,
    // not admin-caused. The round's admin-filtered flag lives in
    // the mutex payload, bound to the round that set it.
    static REFRESH_FLIGHT: tokio::sync::Mutex<Option<bool>> =
        tokio::sync::Mutex::const_new(None);
    let Some(_flight) = flight_acquire(&REFRESH_FLIGHT, admin_triggered).await else {
        return 0;
    };
    let targets = credential_targets_scoped(state, admin_triggered);
    // Bounded-parallel: sequential probing cost N x (20s timeout x
    // fallback URLs) of wall clock with many credentials, while an
    // unbounded fanout would stampede providers and egress exits.
    // Results are re-ordered to target order before installing, so
    // gate tie-breaking matches the sequential behaviour.
    use futures::StreamExt as _;
    let mut outcomes: Vec<(usize, Option<Usage>)> =
        futures::stream::iter(targets.iter().cloned().enumerate())
            .map(|(index, target)| async move {
                if admin_triggered && !admin_target_still_allowed(state, &target) {
                    return (index, None);
                }
                let outcome = match target.probe {
                    // The OpenCode lane keeps its byte-identical request; the
                    // lane is fingerprint-sensitive and must not gain a
                    // different user-agent.
                    None => fetch(state, &target, admin_triggered).await,
                    Some(_probe) => fetch_probe(state, &target, admin_triggered).await,
                };
                let usage = match outcome {
                    Ok(usage) => usage,
                    Err(error) => Usage {
                        provider: target.provider.clone(),
                        url: target
                            .probe
                            .map(|p| p.usage_url(&target.base))
                            .unwrap_or_else(|| usage_url(&target.base)),
                        fetched_at_ms: now_ms(),
                        error,
                        ..Default::default()
                    },
                };
                (index, Some(usage))
            })
            .buffer_unordered(8)
            .collect()
            .await;
    outcomes.sort_by_key(|(index, _)| *index);
    let mut updated = 0usize;
    // Every reading of this run, so the gate can ask "is the whole
    // provider spent?" instead of trusting a single flattened value.
    let mut readings: Vec<Arc<Usage>> = Vec::new();
    for (index, usage) in outcomes {
        let Some(usage) = usage else {
            continue;
        };
        let target = &targets[index];
        // Install-time re-gate: designation during the fetch must
        // not let an admin-triggered reading (or error) land.
        if admin_triggered && !admin_target_still_allowed(state, target) {
            continue;
        }
        if usage.error.is_empty() {
            tracing::info!(
                provider = %target.provider,
                credential = %target.credential,
                balance = ?usage.balance,
                currency = ?usage.currency,
                "quota: rolling {:?}% weekly {:?}% monthly {:?}%",
                usage.rolling.as_ref().map(|w| w.used_percent),
                usage.weekly.as_ref().map(|w| w.used_percent),
                usage.monthly.as_ref().map(|w| w.used_percent)
            );
        } else {
            tracing::debug!(
                provider = %target.provider,
                credential = %target.credential,
                error = %usage.error,
                "opencode quota: reading failed"
            );
        }
        install_for(&target.credential, usage.clone());
        updated += 1;
        readings.push(Arc::new(usage));
    }

    // An admin-filtered subset must not publish the provider gate:
    // a skipped healthy internal/designated credential would read
    // as spent.
    if !admin_triggered {
        if let Some(reading) = provider_gate_reading(&readings) {
            install(reading);
        }
    }
    updated
}

/// The reading that should drive `gated()` after one refresh round.
///
/// `gated()` has no account dimension, so whatever lands in the single-value
/// slot speaks for the whole provider. Publishing the *tightest* credential made
/// one exhausted subscription stall every sibling — the healthy ones were never
/// tried even though each key has its own budget upstream. The provider is only
/// parked when **every** credential is out of headroom; otherwise a reading that
/// cannot trip the gate is published, so rotation keeps working.
fn provider_gate_reading(readings: &[Arc<Usage>]) -> Option<Usage> {
    if readings.is_empty() {
        return None;
    }
    if readings.iter().all(|reading| headroom(reading) <= 0.0) {
        // All spent: any reading describes the outage; keep the one with the
        // furthest reset so callers wait the shortest plausible time.
        return readings
            .iter()
            .max_by_key(|reading| {
                reading
                    .exhausted_window()
                    .and_then(|window| window.resets_at_ms)
                    .unwrap_or(0)
            })
            .map(|reading| (**reading).clone());
    }
    let roomiest = readings.iter().max_by(|a, b| {
        headroom(a)
            .partial_cmp(&headroom(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let mut healthy = (**roomiest).clone();
    healthy.error.clear();
    for window in [&mut healthy.rolling, &mut healthy.weekly, &mut healthy.monthly] {
        if window.as_ref().is_some_and(|w| w.exhausted()) {
            // A spent window on this credential says nothing about
            // the provider: drop it (unknown), never fabricate ok/0%.
            *window = None;
        }
    }
    Some(healthy)
}

/// Smallest remaining percentage across the windows; an error or an exhausted
/// window means zero headroom.
fn headroom(usage: &Usage) -> f64 {
    if !usage.error.is_empty() {
        return 0.0;
    }
    let windows: Vec<&Window> = [usage.rolling.as_ref(), usage.weekly.as_ref(), usage.monthly.as_ref()]
        .into_iter()
        .flatten()
        .collect();
    if windows.is_empty() {
        // Balance/cap readings prove headroom only with money left;
        // a bare unknown reading must not clear exhausted siblings.
        let funded = usage.balance.is_some_and(|b| b.is_finite() && b > 0.0)
            || usage
                .limit_remaining
                .is_some_and(|b| b.is_finite() && b > 0.0);
        return if funded { f64::INFINITY } else { 0.0 };
    }
    windows
        .iter()
        .map(|w| w.remaining_percent())
        .fold(f64::INFINITY, f64::min)
}

#[cfg(test)]
mod tests {
    /// Serializes the tests that touch the process-wide quota reading: the
    /// module keeps one global snapshot and the suite runs in parallel, so two
    /// tests installing different readings used to make `gate_until_ms`
    /// assertions flaky. The routing-gate tests in `chat_core` share the same
    /// guard because they install the same snapshot.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        super::serial_test_guard()
    }

    use super::*;

    fn reading(percent: f64, status: &str, reset_at: Option<u128>) -> Arc<Usage> {
        Arc::new(Usage {
            provider: "opencode-go".into(),
            url: String::new(),
            fetched_at_ms: now_ms(),
            error: String::new(),
            rolling: Some(Window {
                status: status.to_string(),
                used_percent: percent,
                resets_at_ms: reset_at,
            }),
            weekly: None,
            monthly: None,
            ..Default::default()
        })
    }

    /// One spent subscription must not stall the provider: every key has its own
    /// budget, so the gate may only close when all of them are out.
    #[test]
    fn a_single_exhausted_credential_does_not_gate_the_provider() {
        let readings = vec![
            reading(100.0, "rate-limited", Some(9_000_000_000_000)),
            reading(12.0, "ok", None),
            reading(40.0, "ok", None),
            reading(7.0, "ok", None),
        ];
        let published = provider_gate_reading(&readings).expect("a reading");
        assert_eq!(
            published.exhausted_window(),
            None,
            "healthy siblings keep the provider usable"
        );
        assert_eq!(published.rolling.as_ref().unwrap().used_percent, 7.0);
    }

    #[test]
    fn the_provider_is_gated_only_when_every_credential_is_spent() {
        let readings = vec![
            reading(100.0, "rate-limited", Some(9_000_000_000_000)),
            reading(100.0, "rate-limited", Some(9_000_000_000_000)),
        ];
        let published = provider_gate_reading(&readings).expect("a reading");
        assert!(
            published.exhausted_window().is_some(),
            "all credentials spent must close the gate"
        );
    }

    #[test]
    fn a_refresh_with_no_readings_publishes_nothing() {
        assert!(provider_gate_reading(&[]).is_none());
    }

    #[test]
    fn parses_the_documented_payload() {
        let body: Value = serde_json::from_str(
            r#"{"usage":{
                "rolling":{"status":"ok","percent":12.5,"resetsAt":"2026-10-16T12:00:00.000Z"},
                "weekly":{"status":"ok","percent":40.0,"resetsAt":"2026-10-20T00:00:00.000Z"},
                "monthly":{"status":"rate-limited","percent":100.0,"resetsAt":"2026-11-01T00:00:00.000Z"}}}"#,
        )
        .unwrap();
        let usage = parse_usage("opencode-go", "https://opencode.ai/zen/go/v1/usage", &body).unwrap();
        assert_eq!(usage.rolling.as_ref().unwrap().used_percent, 12.5);
        assert_eq!(usage.rolling.as_ref().unwrap().remaining_percent(), 87.5);
        assert!(usage.monthly.as_ref().unwrap().exhausted());
        assert!(usage.exhausted_window().is_some());
        assert!(usage.rolling.as_ref().unwrap().resets_at_ms.is_some());
    }

    #[test]
    fn relative_reset_spellings_are_accepted() {
        let body: Value = serde_json::from_str(
            r#"{"usage":{"rolling":{"percent":5,"resetInSec":600},"weekly":{"percent":0}}}"#,
        )
        .unwrap();
        let usage = parse_usage("opencode-go", "u", &body).unwrap();
        let reset = usage.rolling.as_ref().unwrap().resets_at_ms.unwrap();
        assert!(reset > now_ms());
    }

    #[test]
    fn a_window_without_a_window_is_not_a_reading() {
        assert!(parse_usage("opencode-go", "u", &serde_json::json!({"usage":{}})).is_none());
        assert!(parse_usage("opencode-go", "u", &serde_json::json!({})).is_none());
    }

    #[test]
    fn iso_timestamps_round_trip() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso_ms("2026-10-16T12:00:00.000Z"), Some(1_792_152_000_000));
        assert_eq!(parse_iso_ms("not-a-date"), None);
    }

    #[test]
    fn gate_only_fires_on_a_fresh_exhausted_reading() {
        let _guard = serial();
        let now = now_ms();
        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            monthly: Some(Window { status: "ok".into(), used_percent: 10.0, resets_at_ms: None }),
            ..Default::default()
        });
        assert_eq!(gate_until_ms(now), None, "a healthy reading must not gate");

        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            monthly: Some(Window {
                status: "rate-limited".into(),
                used_percent: 100.0,
                resets_at_ms: Some(now + 3_600_000),
            }),
            ..Default::default()
        });
        assert_eq!(gate_until_ms(now), Some(now + 3_600_000));

        // A stale reading never gates: a broken probe must not black-hole the provider.
        assert_eq!(gate_until_ms(now + FRESH_MS + 1), None);
    }

    #[test]
    fn a_published_reset_is_a_known_recovery_point() {
        let _guard = serial();
        let now = now_ms();
        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            rolling: Some(Window {
                status: "rate-limited".into(),
                used_percent: 100.0,
                resets_at_ms: Some(now + 3_600_000),
            }),
            ..Default::default()
        });
        assert!(gate_has_known_reset(now), "a future resetsAt is a known recovery");
        assert_eq!(gate_until_ms(now), Some(now + 3_600_000));

        // No reset time → the gate still applies but probing must stay allowed.
        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            rolling: Some(Window { status: "rate-limited".into(), used_percent: 100.0, resets_at_ms: None }),
            ..Default::default()
        });
        assert!(gate_until_ms(now).is_some());
        assert!(!gate_has_known_reset(now));

        // A reset already in the past is not a gate at all.
        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            rolling: Some(Window {
                status: "rate-limited".into(),
                used_percent: 100.0,
                resets_at_ms: Some(now - 1),
            }),
            ..Default::default()
        });
        install(Usage { fetched_at_ms: now, ..Default::default() });
        assert!(!gate_has_known_reset(now));
    }

    #[test]
    fn gate_is_bounded_when_the_reset_is_far_out() {
        let _guard = serial();
        let now = now_ms();
        install(Usage {
            provider: "opencode-go".into(),
            url: "u".into(),
            fetched_at_ms: now,
            rolling: Some(Window {
                status: "rate-limited".into(),
                used_percent: 100.0,
                resets_at_ms: Some(now + 10 * 3_600_000),
            }),
            ..Default::default()
        });
        assert_eq!(gate_until_ms(now), Some(now + MAX_GATE_MS));
    }

    /// A subscription belongs to a key, not to a provider id: the same key
    /// registered under two providers is one quota and must be fetched once.
    #[test]
    fn one_key_registered_twice_yields_one_credential_target() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, provider, name) in [
            ("c1", "opencode-go", "go1"),
            ("c2", "opencode-zen", "zen1"),
            ("c3", "opencode-go", "go2"),
        ] {
            let key = if id == "c3" { "key-second" } else { "key-shared" };
            state.provider_connections.upsert(ProviderConnection {
                free_lane_account: false,
            custom_kind: None,
                oauth: Default::default(),
                chat_path: None,
                search_provider: None,
                account_id: None,
                force_responses_upstream: None,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
                id: id.into(),
                provider: provider.into(),
                name: name.into(),
                api_key: Some(key.into()),
                base_url: None,
                api_type: None,
                proxy_url: None,
                model_list: Vec::new(),
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: Vec::new(),
                enabled: true,
                priority: None,
                created_at_ms: 0,
            }).unwrap();
        }
        let targets = credential_targets(&state);
        assert_eq!(targets.len(), 2, "two distinct keys → two targets, saw {targets:?}", );
        let creds: std::collections::HashSet<&String> =
            targets.iter().map(|t| &t.credential).collect();
        assert_eq!(creds.len(), 2);
        // Each target carries the connection it was read from, so the
        // quota fetch can follow that connection's egress pin.
        let conn_ids: std::collections::HashSet<&str> =
            targets.iter().map(|t| t.connection_id.as_str()).collect();
        assert!(conn_ids.contains("c3"), "second key keeps its connection: {conn_ids:?}");
        assert!(
            conn_ids.contains("c1") || conn_ids.contains("c2"),
            "shared key keeps one of its connections: {conn_ids:?}"
        );
        assert!(targets.iter().all(|t| t.proxy_url.is_none()));
    }


    #[test]
    fn admin_refresh_skips_internal_proxy_credential_targets() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, proxy) in [
            ("c-in", "http://127.0.0.1:3128"),
            ("c-pub", "http://proxy.example.com:3128"),
        ] {
            state.provider_connections.upsert(ProviderConnection {
                id: id.into(),
                provider: "opencode-go".into(),
                name: id.into(),
                api_key: Some("key-shared".into()),
                proxy_url: Some(proxy.into()),
                enabled: true,
                ..Default::default()
            }).unwrap();
        }
        assert_eq!(credential_targets_scoped(&state, false).len(), 1);
        let admin_targets = credential_targets_scoped(&state, true);
        assert_eq!(admin_targets.len(), 1);
        assert_eq!(admin_targets[0].connection_id, "c-pub");
    }

    #[tokio::test]
    async fn quota_refresh_skips_literal_internal_base_without_opt_in() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Base-derived usage probes (StepFun, Xiaomi token-plan)
        // build the dial URL from the stored base, so a stored
        // literal-internal base reached the quota dial — background
        // cadence and operator refresh included — with the
        // credential attached and no allowInternal opt-in.
        for (id, provider, key, base, allow_internal) in [
            ("c-step-in", "stepfun", "key-shared", "http://127.0.0.1:9/v1", Some(false)),
            ("c-step-pub", "stepfun", "key-shared", "https://api.stepfun.com/v1", Some(false)),
            ("c-xiaomi-in", "xiaomi-mimo-token-plan", "key-xiaomi", "http://192.168.1.9/v1", None),
            ("c-step-opted", "stepfun", "key-opted", "http://127.0.0.1:9/v1", Some(true)),
        ] {
            state
                .provider_connections
                .upsert(ProviderConnection {
                    id: id.into(),
                    provider: provider.into(),
                    name: id.into(),
                    api_key: Some(key.into()),
                    base_url: Some(base.into()),
                    allow_internal,
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        // Operator/background and admin alike: internal rows without
        // the opt-in are skipped before dedupe, so the public twin
        // of the shared key still refreshes; the opted-in internal
        // row stays a target.
        // Admin additionally skips the opted-in internal row under
        // its existing internal-dial gate.
        for (admin_triggered, want) in [
            (false, vec!["c-step-pub", "c-step-opted"]),
            (true, vec!["c-step-pub"]),
        ] {
            let ids: Vec<String> = credential_targets_scoped(&state, admin_triggered)
                .iter()
                .map(|t| t.connection_id.clone())
                .collect();
            assert_eq!(ids, want, "admin={admin_triggered}");
        }
        // Per-dial re-gate: a target snapshot collected while opted
        // in must not dial once the row opts out.
        let mut target = credential_targets_scoped(&state, false)
            .into_iter()
            .find(|t| t.connection_id == "c-step-opted")
            .unwrap();
        target.probe = crate::usage_probe::probe_for("stepfun");
        let mut row = state.provider_connections.get("c-step-opted").unwrap();
        row.allow_internal = Some(false);
        state.provider_connections.upsert(row).unwrap();
        let err = fetch_probe(&state, &target, false).await.unwrap_err();
        assert!(err.contains("allowInternal"), "{err}");
    }

    #[test]
    fn admin_refresh_skips_designated_credential_targets() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, key, designated) in [
            ("c-des", "key-shared", true),
            ("c-twin", "key-shared", false),
            ("c-pub", "key-public", false),
            ("c-des-only", "key-designated", true),
        ] {
            state
                .provider_connections
                .upsert(ProviderConnection {
                    id: id.into(),
                    provider: "opencode-go".into(),
                    name: id.into(),
                    api_key: Some(key.into()),
                    enabled: true,
                    free_lane_account: designated,
                    ..Default::default()
                })
                .unwrap();
        }
        // Operator: shared key dedupes onto the designated row first.
        let operator_ids: Vec<String> = credential_targets_scoped(&state, false)
            .iter()
            .map(|t| t.connection_id.clone())
            .collect();
        assert_eq!(operator_ids, ["c-des", "c-pub", "c-des-only"]);
        // Admin: designated rows skipped before dedupe, so the public
        // twin of the shared key still refreshes; the designated-only
        // key never dials.
        let admin_targets = credential_targets_scoped(&state, true);
        let admin_ids: Vec<&str> = admin_targets
            .iter()
            .map(|t| t.connection_id.as_str())
            .collect();
        assert_eq!(admin_ids, ["c-twin", "c-pub"]);
        // Twin attribution: installs key by credential, so the admin
        // twin refresh lands on the same credential the designated
        // row reads — same key, accepted semantics, asserted here.
        let operator_targets = credential_targets_scoped(&state, false);
        assert_eq!(admin_targets[0].credential, operator_targets[0].credential);

        // Execution-time re-gate: designating, retargeting internal,
        // or deleting the row after collection refuses the snapshot.
        let target = admin_targets[1].clone();
        assert!(admin_target_still_allowed(&state, &target));
        let mut row = state.provider_connections.get("c-pub").unwrap();
        row.free_lane_account = true;
        state.provider_connections.upsert(row.clone()).unwrap();
        assert!(!admin_target_still_allowed(&state, &target));
        row.free_lane_account = false;
        row.proxy_url = Some("http://127.0.0.1:3128".into());
        state.provider_connections.upsert(row).unwrap();
        assert!(!admin_target_still_allowed(&state, &target));
        state.provider_connections.remove("c-pub").unwrap();
        assert!(!admin_target_still_allowed(&state, &target));
    }

    #[test]
    fn admin_refresh_designated_only_conjures_no_env_fallback() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(ProviderConnection {
                id: "c-des".into(),
                provider: "opencode-go".into(),
                name: "c-des".into(),
                api_key: Some("key-designated".into()),
                enabled: true,
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(credential_targets_scoped(&state, false).len(), 1);
        assert!(credential_targets_scoped(&state, true).is_empty());
    }

    #[test]
    fn admin_refresh_disabled_designated_suppresses_env_fallback() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Config/overlay credential present (may be the operator key
        // in another form); designated row disabled, so managed_any
        // stays false — admin must still not dial the env fallback.
        state.credentials_overlay.write().unwrap().insert(
            "opencode-go".to_string(),
            crate::config::ProviderCredentials {
                api_key: Some("key-env".into()),
                enabled: Some(true),
                ..Default::default()
            },
        );
        state
            .provider_connections
            .upsert(ProviderConnection {
                id: "c-des".into(),
                provider: "opencode-go".into(),
                name: "c-des".into(),
                api_key: Some("key-designated".into()),
                enabled: false,
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
        assert!(credential_targets_scoped(&state, true).is_empty());
        // Operator path unchanged: env fallback still refreshes.
        let operator = credential_targets_scoped(&state, false);
        assert_eq!(operator.len(), 1);
        assert!(operator[0].connection_id.is_empty());
        // Env-target re-gate refuses once a designated row exists.
        assert!(!admin_target_still_allowed(&state, &operator[0]));
    }

    #[tokio::test]
    async fn admin_refresh_designated_only_dials_nothing() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(ProviderConnection {
                id: "c-des".into(),
                provider: "opencode-go".into(),
                name: "c-des".into(),
                api_key: Some("key-designated".into()),
                enabled: true,
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
        let client = crate::upstream::executor::explicit_egress_client();
        assert_eq!(
            refresh_all_credentials_for_principal(&state, &client, true).await,
            0
        );
    }

    #[tokio::test]
    async fn flight_operator_waiter_reruns_after_admin_round() {
        let flight = std::sync::Arc::new(tokio::sync::Mutex::new(None));
        let admin_guard = flight_acquire(&flight, true).await.unwrap();
        let waiter_flight = flight.clone();
        let operator = tokio::spawn(async move {
            flight_acquire(&waiter_flight, false)
                .await
                .map(|guard| *guard)
        });
        tokio::task::yield_now().await;
        drop(admin_guard);
        // Operator waiter on the admin-filtered round reruns.
        assert_eq!(operator.await.unwrap(), Some(Some(false)));

        // Admin waiter on an operator round coalesces (None).
        let operator_guard = flight_acquire(&flight, false).await.unwrap();
        let waiter_flight = flight.clone();
        let admin = tokio::spawn(async move {
            flight_acquire(&waiter_flight, true)
                .await
                .map(|guard| *guard)
        });
        tokio::task::yield_now().await;
        drop(operator_guard);
        assert_eq!(admin.await.unwrap(), None);
    }

    /// A provider with no usage endpoint must not be asked, and must not appear.
    #[test]
    fn providers_without_a_probe_are_not_targets() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.provider_connections.upsert(ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            chat_path: None,
            search_provider: None,
            account_id: None,
            force_responses_upstream: None,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
            id: "x".into(),
            provider: "openai-compatible-plain".into(),
            name: "plain".into(),
            api_key: Some("sk-plain".into()),
            base_url: Some("http://127.0.0.1:1/v1".into()),
            api_type: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
        }).unwrap();
        assert!(credential_targets(&state).is_empty(), "no probe → no target");
    }

    /// Readings are stored per credential: two keys never overwrite each other.
    #[test]
    fn per_credential_readings_do_not_overwrite_each_other() {
        let _guard = serial();
        clear();
        install_for(
            "aaa",
            Usage {
                provider: "opencode-go".into(),
                url: "u".into(),
                fetched_at_ms: 1,
                error: String::new(),
                rolling: Some(Window { status: "ok".into(), used_percent: 10.0, resets_at_ms: None }),
                ..Default::default()
            },
        );
        install_for(
            "bbb",
            Usage {
                provider: "opencode-zen".into(),
                url: "u".into(),
                fetched_at_ms: 2,
                error: String::new(),
                rolling: Some(Window { status: "ok".into(), used_percent: 90.0, resets_at_ms: None }),
                ..Default::default()
            },
        );
        let all = snapshot_all();
        assert_eq!(all.len(), 2);
        assert_eq!(all["aaa"].rolling.as_ref().unwrap().used_percent, 10.0);
        assert_eq!(all["bbb"].rolling.as_ref().unwrap().used_percent, 90.0);
        assert!(snapshot_for("missing").is_none());
        clear();
    }

    /// A failed reading must not be mistaken for "zero used".
    #[test]
    fn an_error_reading_has_no_headroom() {
        let _guard = serial();
        let ok = Usage {
            rolling: Some(Window { status: "ok".into(), used_percent: 10.0, resets_at_ms: None }),
            ..Default::default()
        };
        let failed = Usage { error: "boom".into(), ..Default::default() };
        assert!(headroom(&failed) < headroom(&ok), "an error must rank as the tightest");
    }

    /// Vendors disagree on both shape and field names; each documented spelling
    /// must land on the same number.
    #[test]
    fn balance_payloads_from_every_supported_vendor_parse() {
        // Grant minus spend (the generic shape; OpenRouter itself now
        // reads /key through parse_openrouter_key).
        let u = parse_balance(
            "openrouter",
            "u",
            &serde_json::json!({"data": {"total_credits": 10, "total_usage": 9.570476099}}),
        )
        .expect("openrouter credits");
        let bal = u.balance.expect("balance");
        assert!((bal - 0.429523901).abs() < 1e-6, "got {bal}");
        assert_eq!(u.currency.as_deref(), Some("USD"));

        // DeepSeek: balance array with a currency.
        let u = parse_balance(
            "deepseek",
            "u",
            &serde_json::json!({"balance_infos": [{"total_balance": "12.34", "currency": "CNY"}]}),
        )
        .expect("deepseek balance");
        assert_eq!(u.balance, Some(12.34));
        assert_eq!(u.currency.as_deref(), Some("CNY"));

        // Moonshot.
        let u = parse_balance(
            "moonshot",
            "u",
            &serde_json::json!({"data": {"available_balance": 5.5}}),
        )
        .expect("moonshot balance");
        assert_eq!(u.balance, Some(5.5));

        // SiliconFlow keeps the number as a string.
        let u = parse_balance(
            "siliconflow",
            "u",
            &serde_json::json!({"data": {"balance": "7.25"}}),
        )
        .expect("siliconflow balance");
        assert_eq!(u.balance, Some(7.25));
    }

    /// A payload we do not recognise must read as "no reading", never as zero:
    /// a bogus 0 would look like an exhausted account.
    #[test]
    fn an_unrecognised_payload_is_not_a_zero_balance() {
        for body in [
            serde_json::json!({}),
            serde_json::json!({"error": {"message": "unauthorized"}}),
            serde_json::json!({"data": {"unexpected": "shape"}}),
            serde_json::json!("<html>maintenance</html>"),
        ] {
            assert!(
                parse_balance("openrouter", "u", &body).is_none(),
                "must not invent a balance from {body}"
            );
        }
    }

    /// A windowed subscription must not be reported as a balance (and vice
    /// versa) — the dashboard picks its renderer from this.
    #[test]
    fn the_two_shapes_do_not_bleed_into_each_other() {
        let windowed = serde_json::json!({"usage": {"rolling": {"status": "ok", "percent": 5}}});
        assert!(parse_balance("opencode-go", "u", &windowed).is_none());
        let balance = serde_json::json!({"data": {"total_credits": 1, "total_usage": 0}});
        assert!(parse_usage("openrouter", "u", &balance).is_none());
    }

    /// A free-tier key has no cap and no balance: the reading is the
    /// free-model daily counter. Reporting the old `/credits` $0 here
    /// read as an exhausted account, which is why quota never showed.
    #[test]
    fn openrouter_free_key_reports_the_free_counter_not_a_zero_balance() {
        let u = parse_openrouter_key(
            "openrouter",
            "https://openrouter.ai/api/v1/key",
            &serde_json::json!({"data": {
                "label": "sk-or-v1-...",
                "limit": null,
                "limit_remaining": null,
                "limit_reset": null,
                "usage": 0,
                "usage_daily": 0,
                "usage_weekly": 0,
                "usage_monthly": 0,
                "is_free_tier": true,
                "free_model_daily_requests": {"used": 12, "limit": 50, "remaining": 38}
            }}),
        )
        .expect("free key payload");
        assert_eq!(u.balance, None, "no cap means no balance, never a fake $0");
        assert_eq!(u.limit, None);
        assert_eq!(u.limit_remaining, None);
        assert_eq!(u.limit_reset, None);
        assert_eq!(u.is_free_tier, Some(true));
        assert_eq!(
            u.free_requests,
            Some(FreeRequests { used: 12, limit: 50, remaining: 38 })
        );
        assert_eq!(u.usage_amount, Some(0.0));
    }

    /// A paid key with no cap set: usage amounts are the reading, and
    /// there is still no balance to invent.
    #[test]
    fn openrouter_paid_key_without_a_cap_has_no_balance() {
        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {
                "limit": null,
                "limit_remaining": null,
                "limit_reset": null,
                "usage": 41.25,
                "usage_daily": 1.5,
                "usage_weekly": 9.0,
                "usage_monthly": 20.0,
                "is_free_tier": false,
                "free_model_daily_requests": {"used": 0, "limit": 1000, "remaining": 1000}
            }}),
        )
        .expect("paid no-cap payload");
        assert_eq!(u.balance, None);
        assert_eq!(u.currency.as_deref(), Some("USD"));
        assert_eq!(u.is_free_tier, Some(false));
        assert_eq!(u.usage_amount, Some(41.25));
        assert_eq!(u.usage_daily, Some(1.5));
        assert_eq!(u.usage_weekly, Some(9.0));
        assert_eq!(u.usage_monthly, Some(20.0));
        assert_eq!(u.free_requests.map(|f| f.limit), Some(1000));
    }

    /// With a cap, `limit_remaining` is the balance and the reset
    /// cadence rides along for the window synthesis.
    #[test]
    fn openrouter_capped_key_balance_is_the_limit_remaining() {
        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {
                "limit": 10.0,
                "limit_remaining": 7.5,
                "limit_reset": "monthly",
                "usage": 32.5,
                "is_free_tier": false
            }}),
        )
        .expect("capped payload");
        assert_eq!(u.balance, Some(7.5));
        assert_eq!(u.currency.as_deref(), Some("USD"));
        assert_eq!(u.limit, Some(10.0));
        assert_eq!(u.limit_remaining, Some(7.5));
        assert_eq!(u.limit_reset.as_deref(), Some("monthly"));
        assert_eq!(u.free_requests, None);

        // A cap whose remaining is not reported has no balance either:
        // limit minus all-time usage would be wrong under a reset.
        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {"limit": 10.0, "limit_remaining": null, "usage": 3.0}}),
        )
        .expect("cap without remaining");
        assert_eq!(u.balance, None);
        assert_eq!(u.limit, Some(10.0));
    }

    /// The free counter alone is a valid reading, and any two of
    /// used/limit/remaining determine the third.
    #[test]
    fn openrouter_free_counter_alone_is_a_reading() {
        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {
                "free_model_daily_requests": {"used": 50, "limit": 50, "remaining": 0}
            }}),
        )
        .expect("counter-only payload");
        assert_eq!(u.balance, None);
        assert_eq!(u.currency, None, "no money in the payload, no currency");
        assert_eq!(
            u.free_requests,
            Some(FreeRequests { used: 50, limit: 50, remaining: 0 })
        );

        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {
                "free_model_daily_requests": {"used": 5, "limit": 50}
            }}),
        )
        .expect("counter without remaining");
        assert_eq!(u.free_requests.map(|f| f.remaining), Some(45));
    }

    /// An unrecognised payload is "no reading", never a zero quota; an
    /// unknown reset cadence is dropped rather than rendered as a window.
    #[test]
    fn openrouter_unrecognised_payload_is_not_a_reading() {
        for body in [
            serde_json::json!({}),
            serde_json::json!({"data": {"label": "sk-or-v1-..."}}),
            serde_json::json!({"error": {"message": "unauthorized"}}),
            serde_json::json!({"data": {"free_model_daily_requests": {"used": 1}}}),
        ] {
            assert!(
                parse_openrouter_key("openrouter", "u", &body).is_none(),
                "must not invent a reading from {body}"
            );
        }
        let u = parse_openrouter_key(
            "openrouter",
            "u",
            &serde_json::json!({"data": {"limit": 5, "limit_remaining": 5, "limit_reset": "hourly"}}),
        )
        .expect("capped payload");
        assert_eq!(u.limit_reset, None);
    }
}