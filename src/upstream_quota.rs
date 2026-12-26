//! Upstream quota fetching: ask the provider itself how much is left,
//! instead of only estimating locally from learned 429s / user limits.
//!
//! The generic surface is a fetcher registry ([`fetchers`]): each entry
//! knows which connections it covers and how to turn that provider's own
//! analytics/billing API into a [`QuotaReading`]. Existing balance/window
//! probes live in [`crate::usage_probe`]; this module covers providers
//! whose quota is a metered unit with per-model pricing — starting with
//! Cloudflare Workers AI (neurons).
//!
//! Cloudflare specifics (verified live 2026-12-18):
//! * Usage: GraphQL `aiInferenceAdaptiveGroups` with a `date` filter,
//!   `sum.totalNeurons`, `dimensions.modelId`. Needs a token with
//!   Account Analytics Read. Analytics lag real usage by hours, so a
//!   reading is a floor on today's spend, never proof of headroom.
//! * Pricing: `GET /accounts/{id}/ai/models/search` carries a `price`
//!   property: `[{unit:"per M input tokens", price:<usd>, currency}]`.
//!   Neurons convert at $0.011 per 1,000 neurons, matching the pricing
//!   page's neuron column.
//! * Free allocation is 10,000 neurons/day, resetting 00:00 UTC. Paid
//!   plans bill overage instead of stopping, so exhaustion here only
//!   ever *lowers* selection headroom — it never hard-blocks dispatch
//!   and never raises a user limit.
//!
//! Anchor + delta accounting (Pedro's design): the upstream reading
//! anchors remaining quota at fetch time; local per-response accounting
//! covers the analytics lag after that. We know the cap and each
//! model's neuron price, so estimated remaining =
//! cap − anchor_used − local_delta_since_anchor, where the delta uses
//! response-reported neurons when present and tokens × price otherwise.
//! On the next fetch the anchor moves and the delta keeps only the part
//! analytics has not caught up with yet:
//! `new_delta = max(0, old_anchor + old_delta − new_anchor)`, so usage
//! is never double-counted and estimated used never drops below either
//! known lower bound. Cloudflare analytics expose no data-as-of time
//! (date filter only), so the delta counts from fetch time — the
//! conservative direction (remaining is understated, never overstated,
//! for gateway traffic). Anchor + delta persist across restarts in
//! `<data_dir>/upstream-quota-anchors.json` (fingerprint-keyed, no
//! secrets); delta saves are throttled to 5s, so a crash loses at most
//! ~5s of delta, which the next anchor then re-covers.
//!
//! When analytics is refused (commonly a token without Account
//! Analytics Read) or no account id is known, a local-only anchor is
//! seeded instead: gateway burn keeps accumulating against it, and the
//! reading reports `estimated_remaining = cap − local_delta`, labelled
//! `localOnly` with the refusal preserved in `error`/`note`. Upstream
//! fields stay zero — an estimate is never dressed as an upstream
//! reading — and a later successful fetch reconciles the local delta
//! against the real anchor without double-counting. Model pricing is
//! best-effort throughout: a pricing failure keeps previously fetched
//! prices and never discards a successful analytics reading.
//!
//! Secrets: the token is used as a bearer header and never logged,
//! stored in a reading, or returned. Readings key on the credential
//! fingerprint ([`crate::usage_probe::credential_id`]).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};

pub const CF_FREE_NEURONS_PER_DAY: f64 = 10_000.0;
/// $0.011 per 1,000 neurons.
pub const CF_USD_PER_NEURON: f64 = 0.000_011;
/// A reading older than this is stale for selection (still shown, marked).
pub const FRESH_MS: u128 = 30 * 60_000;
/// How long an anchor + local delta stays trusted for selection. The
/// delta covers gateway traffic, so the estimate stays honest far past
/// the upstream reading's own freshness; the cap exists because usage
/// outside this gateway is invisible to the delta.
pub const ANCHOR_TRUST_MS: u128 = 6 * 3_600_000;
/// Model pricing changes rarely; cache it far longer than usage.
pub const PRICE_TTL_MS: u128 = 6 * 3_600_000;
/// Assumed shape of one "typical request" for remaining-request estimates.
pub const EST_INPUT_TOKENS: f64 = 1_000.0;
pub const EST_OUTPUT_TOKENS: f64 = 500.0;
/// Fraction of an account's cap held back from selection headroom.
/// Pedro's per-window policy (2026-12-19): hourly/daily/weekly
/// windows squeeze until the provider 429s — 0% margin here (this
/// module's window is daily). Per-minute windows are NOT squeezed;
/// they pace smoothly in `router::ratelimit` instead.
pub const QUOTA_SAFETY_MARGIN_FRACTION: f64 = 0.0;
/// Bounded fan-out for `refresh_all`: dozens of accounts behind
/// proxies must not serialize into minutes, nor stampede egress.
pub const REFRESH_CONCURRENCY: usize = 8;

/// Selection headroom after the safety margin: the raw remaining
/// fraction minus the margin fraction of cap, floored at zero.
pub fn margin_adjusted_headroom(remaining_fraction: f64) -> f64 {
    (remaining_fraction - QUOTA_SAFETY_MARGIN_FRACTION).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPrice {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neurons_per_m_input_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neurons_per_m_cached_input_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neurons_per_m_output_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd_per_m_input_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd_per_m_output_tokens: Option<f64>,
    /// Neurons one typical request (see EST_*_TOKENS) would burn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub est_neurons_per_request: Option<f64>,
}

impl ModelPrice {
    fn finish(mut self) -> Self {
        let conv = |usd: Option<f64>| usd.map(|u| (u / CF_USD_PER_NEURON).round());
        if self.neurons_per_m_input_tokens.is_none() {
            self.neurons_per_m_input_tokens = conv(self.usd_per_m_input_tokens);
        }
        if self.neurons_per_m_output_tokens.is_none() {
            self.neurons_per_m_output_tokens = conv(self.usd_per_m_output_tokens);
        }
        if let (Some(i), Some(o)) = (
            self.neurons_per_m_input_tokens,
            self.neurons_per_m_output_tokens,
        ) {
            self.est_neurons_per_request =
                Some(i * EST_INPUT_TOKENS / 1e6 + o * EST_OUTPUT_TOKENS / 1e6);
        }
        self
    }

    /// Neurons for one response's token counts. Cached input bills at
    /// the cached rate when known, else the fresh-input rate.
    pub fn neurons_for(&self, prompt: u64, completion: u64, cache_read: u64) -> Option<f64> {
        let input = self.neurons_per_m_input_tokens?;
        let output = self.neurons_per_m_output_tokens?;
        let cached_rate = self.neurons_per_m_cached_input_tokens.unwrap_or(input);
        let cached = cache_read.min(prompt) as f64;
        let fresh = (prompt as f64 - cached).max(0.0);
        Some(
            fresh * input / 1e6 + cached * cached_rate / 1e6 + completion as f64 * output / 1e6,
        )
    }

    /// Whole typical requests the remaining neurons could still buy.
    pub fn est_requests_remaining(&self, remaining_neurons: f64) -> Option<u64> {
        let per = self.est_neurons_per_request.filter(|p| *p > 0.0)?;
        Some((remaining_neurons.max(0.0) / per).floor() as u64)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    pub neurons: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaReading {
    pub fetcher: String,
    pub provider: String,
    pub connection_id: String,
    pub connection_name: String,
    /// Credential fingerprint, never the secret.
    pub credential: String,
    /// Masked upstream account id (`…ab12`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id_masked: Option<String>,
    pub unit: String,
    pub allocation_per_day: f64,
    /// Upstream-reported used today at anchor time (analytics floor).
    pub used_today: f64,
    /// `allocation − used_today`: what upstream alone says is left.
    pub remaining_today: f64,
    /// Same as `used_today`, named for the anchor/delta contract.
    pub upstream_used_today: f64,
    /// Same as `remaining_today`, named for the anchor/delta contract.
    pub upstream_remaining_today: f64,
    /// When the anchor reading was fetched (== `fetched_at_ms`).
    pub anchor_fetched_at_ms: u128,
    /// Analytics data-as-of time when the provider exposes one.
    /// Cloudflare does not (date filter only), so this stays null and
    /// the local delta counts from fetch time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_as_of_ms: Option<u128>,
    /// Neurons this gateway burned after the anchor — the amount of
    /// analytics lag the local accounting covers.
    pub local_delta_neurons: f64,
    /// Alias of `local_delta_neurons` for the dashboard.
    pub lag_covered_neurons: f64,
    pub local_delta_requests: u64,
    /// Of those, how many were token×price estimates rather than
    /// response-reported neurons.
    pub local_delta_estimated_requests: u64,
    /// Requests since the anchor with neither reported neurons nor a
    /// known model price; counted, never guessed into the delta.
    pub local_unpriced_requests: u64,
    pub last_local_usage_at_ms: u128,
    /// `upstream_used + local_delta`: best estimate of true used.
    pub estimated_used_today: f64,
    /// `allocation − estimated_used`: best estimate of true remaining.
    pub estimated_remaining_today: f64,
    /// 0..=1 estimated headroom (what selection consumes).
    pub estimated_headroom: f64,
    /// 0..=1 of the daily allocation still unused (clamped).
    /// Equals `estimated_headroom`.
    pub headroom: f64,
    pub resets_at_ms: u128,
    pub fetched_at_ms: u128,
    pub prices_fetched_at_ms: u128,
    pub stale: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub per_model_usage: Vec<ModelUsage>,
    /// Local delta broken down by model since the anchor.
    pub per_model_local_delta: Vec<ModelUsage>,
    pub model_prices: Vec<ModelPrice>,
    /// Analytics lag warning / plan caveat for the dashboard to show.
    pub note: String,
    /// True when there is no upstream anchor and the estimated fields
    /// come from this gateway's recorded burn alone (analytics
    /// refused / no account id). Upstream fields are zero then; the
    /// dashboard must label the number estimated, never upstream.
    pub local_only: bool,
}

impl QuotaReading {
    pub fn fresh(&self, now: u128) -> bool {
        self.error.is_empty()
            && self.fetched_at_ms > 0
            && now.saturating_sub(self.fetched_at_ms) <= FRESH_MS
    }

    /// Anchor + delta estimate is usable for selection: same UTC day
    /// as the anchor and inside the trust window (see ANCHOR_TRUST_MS).
    pub fn estimated_fresh(&self, now: u128) -> bool {
        if self.local_only {
            // No upstream anchor: the estimate is only as good as the
            // recorded local burn. It still caps selection headroom
            // (remaining can only be lower than estimated), but only
            // once some burn is actually recorded today.
            let effective = self.fetched_at_ms.max(self.last_local_usage_at_ms);
            return self.local_delta_neurons > 0.0
                && effective > 0
                && utc_date_string(now) == utc_date_string(effective)
                && now.saturating_sub(effective) <= ANCHOR_TRUST_MS;
        }
        // A failed refresh does not invalidate the anchor + delta;
        // only age and day rollover do.
        self.anchor_fetched_at_ms > 0
            && utc_date_string(now) == utc_date_string(self.anchor_fetched_at_ms)
            && now.saturating_sub(self.anchor_fetched_at_ms) <= ANCHOR_TRUST_MS
    }
}

/// One provider family that can report its own quota.
pub struct Fetcher {
    pub id: &'static str,
    pub unit: &'static str,
    pub required_permissions: &'static str,
}

pub fn fetchers() -> &'static [Fetcher] {
    &[Fetcher {
        id: "cloudflare-workers-ai",
        unit: "neurons",
        required_permissions: "Workers AI Read (model pricing) + Account Analytics Read (neuron usage)",
    }]
}

/// Does a fetcher cover this connection? Provider id or the Cloudflare
/// API host in the base URL (compatible-family connections included).
pub fn fetcher_for(provider: &str, base_url: Option<&str>) -> Option<&'static Fetcher> {
    // Exact ids and parsed-host equality only: a substring match
    // would send a lookalike host's credential to api.cloudflare.com.
    let p = provider.to_ascii_lowercase();
    let by_id = matches!(
        p.as_str(),
        "cloudflare-ai"
            | "cloudflare"
            | "cloudflare-workers-ai"
            | "workers-ai"
            | "cf-workers-ai"
            | "cf"
    );
    let by_host = base_url
        .and_then(|b| reqwest::Url::parse(b).ok())
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| h == "api.cloudflare.com" || h == "gateway.ai.cloudflare.com");
    (by_id || by_host).then(|| &fetchers()[0])
}

fn valid_account_id_segment(segment: &str) -> bool {
    // Real ids are hex, but stay permissive on shape; reject only
    // placeholders and path words that mean "no id was filled in"
    // (`/accounts/ai/v1`), which otherwise surface as a misleading
    // analytics refusal against a nonsense account.
    !segment.is_empty()
        && segment.len() <= 128
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !matches!(
            segment.to_ascii_lowercase().as_str(),
            "ai" | "v1" | "account-id" | "account_id" | "your-account-id" | "your_account_id"
        )
}

/// Account id embedded in a URL-ish string: the segment after
/// `accounts` in `.../accounts/{id}/ai/v1`, `.../accounts/{id}/ai/run/…`
/// and the accounts-root `.../accounts/{id}` (trailing slash/query
/// included), or the segment after `/v1/` on the AI Gateway host
/// (`gateway.ai.cloudflare.com/v1/{id}/{gateway}/…`).
fn account_id_from_urlish(value: &str) -> Option<String> {
    let path = value.split(['?', '#']).next().unwrap_or(value);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, segment) in segments.iter().enumerate() {
        if *segment == "accounts" {
            return segments
                .get(i + 1)
                .filter(|id| valid_account_id_segment(id))
                .map(|id| id.to_string());
        }
    }
    if segments
        .first()
        .is_some_and(|host| host.contains("gateway.ai.cloudflare.com"))
        || segments.get(1).is_some_and(|host| host.contains("gateway.ai.cloudflare.com"))
    {
        let v1 = segments.iter().position(|s| *s == "v1")?;
        return segments
            .get(v1 + 1)
            .filter(|id| valid_account_id_segment(id))
            .map(|id| id.to_string());
    }
    None
}

/// Account id from an explicit field (a bare id, or a URL pasted into
/// the field), else derived from the base URL (see
/// [`account_id_from_urlish`]). A placeholder/garbage explicit value
/// falls through to the base URL instead of poisoning the lookup.
pub fn account_id_of(explicit: Option<&str>, base_url: Option<&str>) -> Option<String> {
    if let Some(value) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(id) = account_id_from_urlish(value) {
            return Some(id);
        }
        if !value.contains(['/', ':']) && valid_account_id_segment(value) {
            return Some(value.to_string());
        }
    }
    base_url.and_then(account_id_from_urlish)
}

pub fn mask_account_id(id: &str) -> String {
    let tail: String = id.chars().rev().take(4).collect::<String>().chars().rev().collect();
    format!("…{tail}")
}

// --- Error classification (plain, actionable dashboard text) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfErrorKind {
    MissingAccountId,
    AnalyticsPermission,
    Pricing,
    Other,
}

pub fn classify_cf_error(raw: &str) -> CfErrorKind {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("no cloudflare account id") {
        CfErrorKind::MissingAccountId
    } else if lower.contains("model pricing") || lower.contains("model catalog") {
        CfErrorKind::Pricing
    } else if lower.contains("account analytics read")
        || lower.contains("not authorized")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("permission")
        || lower.contains("http 401")
        || lower.contains("http 403")
    {
        CfErrorKind::AnalyticsPermission
    } else {
        CfErrorKind::Other
    }
}

/// Turn a raw Cloudflare failure into text that names the fix: which
/// permission is missing, on which (masked) account. Idempotent —
/// already-actionable text passes through unchanged.
pub fn actionable_cf_error(raw: &str, account_id: Option<&str>) -> String {
    if raw.starts_with("Cloudflare refused")
        || raw.starts_with("Cloudflare model pricing")
        || raw.starts_with("No Cloudflare account id")
        || raw.starts_with("Could not read Cloudflare")
    {
        return raw.to_string();
    }
    let account = account_id
        .map(|id| format!(" for account {}", mask_account_id(id)))
        .unwrap_or_default();
    // The parser's own prefix would just repeat the permission name.
    let detail = raw
        .strip_prefix("cloudflare analytics refused (token needs Account Analytics Read): ")
        .unwrap_or(raw);
    match classify_cf_error(raw) {
        CfErrorKind::MissingAccountId => "No Cloudflare account id for this connection: set the \
             connection's accountId, or use a base URL like \
             https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1. The API token \
             also needs the Account Analytics Read permission to read daily neurons."
            .to_string(),
        CfErrorKind::AnalyticsPermission => format!(
            "Cloudflare refused the daily-neuron reading{account}: the API token is missing \
             the Account Analytics Read permission. Add Account Analytics Read to the token \
             for this account, then refresh. Cloudflare said: {detail}"
        ),
        CfErrorKind::Pricing => format!(
            "Cloudflare model pricing is unavailable{account} (the token may need Workers AI \
             Read): {detail}"
        ),
        CfErrorKind::Other => {
            format!("Could not read Cloudflare daily neurons{account}: {detail}")
        }
    }
}

// --- UTC day helpers (no chrono dependency) ---

/// (year, month, day) for epoch ms, Howard Hinnant's civil-from-days.
pub fn utc_date(now_ms: u128) -> (i64, u32, u32) {
    let days = (now_ms / 86_400_000) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn utc_date_string(now_ms: u128) -> String {
    let (y, m, d) = utc_date(now_ms);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Next 00:00 UTC strictly after `now_ms` (the allocation reset).
pub fn next_utc_midnight_ms(now_ms: u128) -> u128 {
    (now_ms / 86_400_000 + 1) * 86_400_000
}

// --- Cloudflare payload parsing (fixture-tested) ---

/// GraphQL analytics response -> (total neurons, per-model neurons).
/// `Err` on GraphQL errors (e.g. token lacks analytics access) so the
/// dashboard can say *why*, not just show zeros.
pub fn parse_cf_analytics(body: &Value) -> Result<(f64, Vec<ModelUsage>), String> {
    if let Some(errors) = body.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            let msg = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!(
                "cloudflare analytics refused (token needs Account Analytics Read): {msg}"
            ));
        }
    }
    let groups = body
        .pointer("/data/viewer/accounts/0/aiInferenceAdaptiveGroups")
        .and_then(Value::as_array)
        .ok_or_else(|| "cloudflare analytics payload had no aiInferenceAdaptiveGroups".to_string())?;
    let mut total = 0.0;
    let mut per_model = Vec::new();
    for g in groups {
        let neurons = g
            .pointer("/sum/totalNeurons")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        total += neurons;
        if let Some(model) = g.pointer("/dimensions/modelId").and_then(Value::as_str) {
            per_model.push(ModelUsage {
                model: model.to_string(),
                neurons,
            });
        }
    }
    per_model.sort_by(|a, b| b.neurons.partial_cmp(&a.neurons).unwrap_or(std::cmp::Ordering::Equal));
    Ok((total, per_model))
}

/// One page of `/ai/models/search` -> priced models. Models whose price
/// property uses non-token units (images, audio) are kept unpriced
/// rather than guessed.
pub fn parse_cf_model_prices(body: &Value) -> Result<Vec<ModelPrice>, String> {
    if body.get("success").and_then(Value::as_bool) == Some(false) {
        let msg = body
            .get("errors")
            .and_then(Value::as_array)
            .map(|es| {
                es.iter()
                    .filter_map(|e| e.get("message").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        return Err(format!("cloudflare model catalog refused: {msg}"));
    }
    let result = body
        .get("result")
        .and_then(Value::as_array)
        .ok_or_else(|| "cloudflare model catalog payload had no result array".to_string())?;
    let mut out = Vec::new();
    for model in result {
        let Some(name) = model.get("name").and_then(Value::as_str) else {
            continue;
        };
        let mut price = ModelPrice {
            model: name.to_string(),
            ..Default::default()
        };
        if let Some(props) = model.get("properties").and_then(Value::as_array) {
            for prop in props {
                if prop.get("property_id").and_then(Value::as_str) != Some("price") {
                    continue;
                }
                if let Some(entries) = prop.get("value").and_then(Value::as_array) {
                    for entry in entries {
                        let unit = entry.get("unit").and_then(Value::as_str).unwrap_or("");
                        let usd = entry.get("price").and_then(Value::as_f64);
                        match unit {
                            "per M input tokens" => price.usd_per_m_input_tokens = usd,
                            "per M output tokens" => price.usd_per_m_output_tokens = usd,
                            "per M cached input tokens" => {
                                price.neurons_per_m_cached_input_tokens =
                                    usd.map(|u| (u / CF_USD_PER_NEURON).round())
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        out.push(price.finish());
    }
    out.sort_by(|a, b| a.model.cmp(&b.model));
    Ok(out)
}

pub fn build_reading(
    provider: &str,
    connection_id: &str,
    connection_name: &str,
    credential: &str,
    account_id: Option<&str>,
    used_today: f64,
    per_model_usage: Vec<ModelUsage>,
    model_prices: Vec<ModelPrice>,
    prices_fetched_at_ms: u128,
    now: u128,
) -> QuotaReading {
    let remaining = (CF_FREE_NEURONS_PER_DAY - used_today).max(0.0);
    QuotaReading {
        fetcher: "cloudflare-workers-ai".into(),
        provider: provider.into(),
        connection_id: connection_id.into(),
        connection_name: connection_name.into(),
        credential: credential.into(),
        account_id_masked: account_id.map(mask_account_id),
        unit: "neurons".into(),
        allocation_per_day: CF_FREE_NEURONS_PER_DAY,
        used_today,
        remaining_today: remaining,
        upstream_used_today: used_today,
        upstream_remaining_today: remaining,
        anchor_fetched_at_ms: now,
        data_as_of_ms: None,
        local_delta_neurons: 0.0,
        lag_covered_neurons: 0.0,
        local_delta_requests: 0,
        local_delta_estimated_requests: 0,
        local_unpriced_requests: 0,
        last_local_usage_at_ms: 0,
        estimated_used_today: used_today,
        estimated_remaining_today: remaining,
        estimated_headroom: margin_adjusted_headroom(remaining / CF_FREE_NEURONS_PER_DAY),
        headroom: margin_adjusted_headroom(remaining / CF_FREE_NEURONS_PER_DAY),
        resets_at_ms: next_utc_midnight_ms(now),
        fetched_at_ms: now,
        prices_fetched_at_ms,
        stale: false,
        error: String::new(),
        per_model_usage,
        per_model_local_delta: Vec::new(),
        model_prices,
        note: "Free allocation resets 00:00 UTC; Workers Paid bills overage instead of stopping."
            .into(),
        local_only: false,
    }
}


// --- Anchor + delta accounting (durable) ---

/// One credential's anchor: the last upstream reading plus the local
/// delta burned through this gateway since. Persisted fingerprint-keyed;
/// never contains the secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Anchor {
    pub credential: String,
    pub provider: String,
    pub connection_id: String,
    pub connection_name: String,
    pub account_id_masked: Option<String>,
    /// UTC date the anchor's used_today belongs to.
    pub day: String,
    pub anchor_used: f64,
    pub anchor_per_model: Vec<ModelUsage>,
    pub anchor_fetched_at_ms: u128,
    pub data_as_of_ms: Option<u128>,
    pub prices: Vec<ModelPrice>,
    pub prices_fetched_at_ms: u128,
    pub local_delta_neurons: f64,
    pub local_per_model: BTreeMap<String, f64>,
    pub local_delta_requests: u64,
    pub local_delta_estimated_requests: u64,
    pub local_unpriced_requests: u64,
    pub last_local_usage_at_ms: u128,
    /// No upstream anchor yet (analytics refused / no account id):
    /// `anchor_used` is 0 and the delta is the whole estimate.
    #[serde(default)]
    pub local_only: bool,
    /// When local-only recording started for `day`; burn before this
    /// (or outside this gateway) is not in the delta.
    #[serde(default)]
    pub local_since_ms: u128,
    /// Last refresh failure, preserved across restarts so a reloaded
    /// local-only reading still says why there is no upstream number.
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub last_refresh_error_at_ms: u128,
}

impl Anchor {
    pub fn estimated_used(&self) -> f64 {
        self.anchor_used + self.local_delta_neurons
    }
    pub fn estimated_remaining(&self) -> f64 {
        (CF_FREE_NEURONS_PER_DAY - self.estimated_used()).max(0.0)
    }
}


/// Hard cap on credential-keyed quota state. Rotated/revoked keys
/// otherwise accumulate anchors and readings forever (and in the
/// persisted anchor file). Eviction drops the stalest entry; a live
/// credential re-seeds on its next refresh.
const MAX_QUOTA_CREDENTIALS: usize = 1024;

fn cap_anchors(guard: &mut BTreeMap<String, Anchor>) {
    while guard.len() > MAX_QUOTA_CREDENTIALS {
        let Some(stalest) = guard
            .iter()
            .min_by_key(|(_, a)| {
                a.anchor_fetched_at_ms
                    .max(a.last_local_usage_at_ms)
                    .max(a.local_since_ms)
                    .max(a.last_refresh_error_at_ms)
            })
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        guard.remove(&stalest);
    }
}

fn cap_cache(guard: &mut BTreeMap<String, Arc<QuotaReading>>) {
    while guard.len() > MAX_QUOTA_CREDENTIALS {
        let Some(stalest) = guard
            .iter()
            .min_by_key(|(_, r)| r.fetched_at_ms)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        guard.remove(&stalest);
    }
}

fn anchors() -> &'static RwLock<BTreeMap<String, Anchor>> {
    static ANCHORS: OnceLock<RwLock<BTreeMap<String, Anchor>>> = OnceLock::new();
    ANCHORS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn persist_path() -> &'static RwLock<Option<std::path::PathBuf>> {
    static PATH: OnceLock<RwLock<Option<std::path::PathBuf>>> = OnceLock::new();
    PATH.get_or_init(|| RwLock::new(None))
}

static LAST_SAVE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Point persistence at `<data_dir>/upstream-quota-anchors.json` and
/// load any saved anchors (once; later calls just keep the path).
/// Loaded anchors also seed the reading cache so the dashboard and
/// selection see the estimate before the first fetch of this run.
pub fn init(data_dir: &std::path::Path) {
    let path = data_dir.join("upstream-quota-anchors.json");
    {
        let mut guard = persist_path().write().unwrap_or_else(|e| e.into_inner());
        if guard.as_deref() == Some(path.as_path()) {
            return;
        }
        *guard = Some(path.clone());
    }
    let Some(loaded) = load_anchor_file(&path) else { return };
    let now = crate::usage_probe::now_ms();
    let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
    for (cred, anchor) in loaded {
        // Yesterday's anchor says nothing about today's allocation.
        if anchor.day != utc_date_string(now) {
            continue;
        }
        guard.entry(cred).or_insert_with(|| {
            let reading = reading_from_anchor(&anchor);
            cache()
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(anchor.credential.clone())
                .or_insert_with(|| Arc::new(reading));
            anchor
        });
    }
    cap_anchors(&mut guard);
}

/// Reload anchors from disk after a restore, replacing live state.
/// `init` only inserts missing entries (boot semantics), so a
/// restored file would otherwise be overwritten by the next
/// `save_anchors` from stale in-memory anchors. A missing file
/// (restore deleted it) clears the store and its reading cache.
pub fn reload(data_dir: &std::path::Path) {
    let path = data_dir.join("upstream-quota-anchors.json");
    {
        let mut guard = persist_path().write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(path.clone());
    }
    let loaded = load_anchor_file(&path).unwrap_or_default();
    let now = crate::usage_probe::now_ms();
    let today = utc_date_string(now);
    let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
    guard.clear();
    {
        let mut readings = cache().write().unwrap_or_else(|e| e.into_inner());
        readings.clear();
        for (cred, anchor) in loaded {
            if anchor.day != today {
                continue;
            }
            readings.insert(
                anchor.credential.clone(),
                Arc::new(reading_from_anchor(&anchor)),
            );
            guard.insert(cred, anchor);
        }
    }
    cap_anchors(&mut guard);
}

/// Load persisted anchors. Missing file = first run. A corrupt file is
/// quarantined byte-for-byte and the store starts empty (fail-open),
/// matching quota-usage / learned-limits / aggregates / affinity: the
/// old behaviour ignored the corrupt file in place, so the next save
/// silently overwrote the only evidence of what was lost.
fn load_anchor_file(path: &std::path::Path) -> Option<BTreeMap<String, Anchor>> {
    let text = match crate::read_regular_file_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "upstream quota anchors unreadable; starting fresh");
            return None;
        }
    };
    match serde_json::from_str::<BTreeMap<String, Anchor>>(&text) {
        Ok(loaded) => Some(loaded),
        Err(error) => {
            let quarantine = path.with_extension(format!(
                "json.corrupt-{}",
                crate::router::quota::now_ms()
            ));
            let _ = std::fs::rename(path, &quarantine);
            tracing::warn!(
                %error,
                quarantined = %quarantine.display(),
                "upstream quota anchors corrupt; quarantined, starting fresh"
            );
            None
        }
    }
}

/// Local-only estimate math: `(estimated_used, estimated_remaining,
/// headroom)` from recorded gateway burn alone. `None` when nothing
/// is recorded — no local data means no number, never a fake full
/// (or empty) allocation.
pub fn local_fallback_estimate(local_delta_neurons: f64) -> Option<(f64, f64, f64)> {
    if !local_delta_neurons.is_finite() || local_delta_neurons <= 0.0 {
        return None;
    }
    let remaining = (CF_FREE_NEURONS_PER_DAY - local_delta_neurons).max(0.0);
    Some((
        local_delta_neurons,
        remaining,
        margin_adjusted_headroom(remaining / CF_FREE_NEURONS_PER_DAY),
    ))
}

fn local_only_note(anchor: &Anchor, error: &str) -> String {
    if anchor.local_delta_neurons > 0.0 {
        format!(
            "Estimated from this gateway's recorded burn today only ({:.0} neurons); usage \
             before recording started or outside this gateway is not counted, so real \
             remaining may be lower. {error}",
            anchor.local_delta_neurons
        )
    } else if anchor.local_unpriced_requests > 0 {
        format!(
            "No upstream reading and no priced local burn recorded yet today ({} unpriced \
             request(s) not counted); recording local burn for an estimate. {error}",
            anchor.local_unpriced_requests
        )
    } else {
        format!(
            "No upstream reading and no local burn recorded yet today; recording local burn \
             for an estimate. {error}"
        )
    }
}

/// Reading for a local-only anchor: estimated fields from the delta,
/// upstream fields zero, error preserved in both `error` and `note`.
/// With no recorded burn the estimated fields stay zero (the error
/// placeholder convention) and `estimated_fresh` is false, so no
/// surface mistakes it for a real remaining number; the live-delta
/// overlay fills the estimate in as burn accumulates.
fn local_fallback_reading(anchor: &Anchor, error: String, now: u128) -> QuotaReading {
    let (estimated_used, estimated_remaining, headroom) =
        local_fallback_estimate(anchor.local_delta_neurons).unwrap_or((0.0, 0.0, 0.0));
    let mut reading = QuotaReading {
        fetcher: "cloudflare-workers-ai".into(),
        provider: anchor.provider.clone(),
        connection_id: anchor.connection_id.clone(),
        connection_name: anchor.connection_name.clone(),
        credential: anchor.credential.clone(),
        account_id_masked: anchor.account_id_masked.clone(),
        unit: "neurons".into(),
        allocation_per_day: CF_FREE_NEURONS_PER_DAY,
        // Upstream fields deliberately zero: nothing was read upstream.
        used_today: 0.0,
        remaining_today: 0.0,
        upstream_used_today: 0.0,
        upstream_remaining_today: 0.0,
        anchor_fetched_at_ms: 0,
        data_as_of_ms: None,
        estimated_used_today: estimated_used,
        estimated_remaining_today: estimated_remaining,
        estimated_headroom: headroom,
        headroom,
        resets_at_ms: next_utc_midnight_ms(now),
        fetched_at_ms: now,
        prices_fetched_at_ms: anchor.prices_fetched_at_ms,
        stale: true,
        note: local_only_note(anchor, &error),
        error,
        per_model_usage: Vec::new(),
        model_prices: anchor.prices.clone(),
        local_only: true,
        ..Default::default()
    };
    apply_anchor(&mut reading, anchor);
    reading
}

fn reading_from_anchor(anchor: &Anchor) -> QuotaReading {
    if anchor.local_only {
        let now = if anchor.last_refresh_error_at_ms > 0 {
            anchor.last_refresh_error_at_ms
        } else {
            anchor.local_since_ms
        };
        return local_fallback_reading(anchor, anchor.last_error.clone(), now);
    }
    let mut reading = build_reading(
        &anchor.provider,
        &anchor.connection_id,
        &anchor.connection_name,
        &anchor.credential,
        None,
        anchor.anchor_used,
        anchor.anchor_per_model.clone(),
        anchor.prices.clone(),
        anchor.prices_fetched_at_ms,
        anchor.anchor_fetched_at_ms,
    );
    reading.account_id_masked = anchor.account_id_masked.clone();
    apply_anchor(&mut reading, anchor);
    if !anchor.last_error.is_empty() {
        reading.stale = true;
        reading.error = anchor.last_error.clone();
    }
    reading
}

/// Overlay an anchor's delta onto a reading's estimated fields.
fn apply_anchor(reading: &mut QuotaReading, anchor: &Anchor) {
    reading.anchor_fetched_at_ms = anchor.anchor_fetched_at_ms;
    reading.data_as_of_ms = anchor.data_as_of_ms;
    reading.local_delta_neurons = anchor.local_delta_neurons;
    reading.lag_covered_neurons = anchor.local_delta_neurons;
    reading.local_delta_requests = anchor.local_delta_requests;
    reading.local_delta_estimated_requests = anchor.local_delta_estimated_requests;
    reading.local_unpriced_requests = anchor.local_unpriced_requests;
    reading.last_local_usage_at_ms = anchor.last_local_usage_at_ms;
    reading.local_only = anchor.local_only;
    if anchor.local_only {
        // Estimate from the delta alone; zero recorded burn stays a
        // zeroed error placeholder, not a fake full allocation. The
        // note is refreshed so a placeholder that later accumulates
        // burn starts labelling its number estimated.
        let (used, remaining, headroom) =
            local_fallback_estimate(anchor.local_delta_neurons).unwrap_or((0.0, 0.0, 0.0));
        reading.estimated_used_today = used;
        reading.estimated_remaining_today = remaining;
        reading.estimated_headroom = headroom;
        reading.headroom = headroom;
        if !reading.error.is_empty() {
            let error = reading.error.clone();
            reading.note = local_only_note(anchor, &error);
        }
    } else {
        reading.estimated_used_today = anchor.estimated_used();
        reading.estimated_remaining_today = anchor.estimated_remaining();
        reading.estimated_headroom =
            margin_adjusted_headroom(reading.estimated_remaining_today / CF_FREE_NEURONS_PER_DAY);
        reading.headroom = reading.estimated_headroom;
    }
    let mut per: Vec<ModelUsage> = anchor
        .local_per_model
        .iter()
        .map(|(model, neurons)| ModelUsage { model: model.clone(), neurons: *neurons })
        .collect();
    per.sort_by(|a, b| b.neurons.partial_cmp(&a.neurons).unwrap_or(std::cmp::Ordering::Equal));
    reading.per_model_local_delta = per;
}

/// Serializes whole anchor saves. `LAST_SAVE_MS` alone was a
/// check-then-act race: it only updates after the write, so concurrent
/// recorders (and any forced save) all passed the throttle check and
/// wrote the same fixed `*.tmp` at once — torn bytes, or an older
/// snapshot landing last and rolling the delta back.
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn save_anchors(force: bool) {
    // Forced saves wait and snapshot fresh state; throttled saves that
    // find one in flight skip — the in-flight snapshot may predate the
    // newest delta, but the next record past the throttle (or the next
    // forced save) persists it, same loss bound as the throttle itself.
    let _save_guard = if force {
        SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    } else {
        match SAVE_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        }
    };
    let now = crate::usage_probe::now_ms() as u64;
    if !force {
        let last = LAST_SAVE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(last) < 5_000 {
            return;
        }
    }
    // Same stale-writer gate as aggregates: while a restore +
    // reload owns the file, skip rather than resurrect pre-restore
    // anchors over it. LAST_SAVE_MS is untouched, so the next
    // record/forced save retries against the reloaded state.
    let Some(_writer_gate) = crate::server::backup::try_restore_writer_gate() else {
        return;
    };
    let Some(path) = persist_path().read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let snapshot = anchors().read().unwrap_or_else(|e| e.into_inner()).clone();
    let Ok(text) = serde_json::to_string(&snapshot) else { return };
    if crate::write_secret_file(&path, &text).is_ok() {
        LAST_SAVE_MS.store(now, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Reconcile a fresh upstream reading into the anchor store: the anchor
/// moves to the new reading and the delta keeps only what analytics
/// has not caught up with (`max(0, old_anchor + old_delta − new)`), so
/// nothing double-counts. A new UTC day resets the delta outright.
fn reconcile(reading: &QuotaReading) -> Anchor {
    let day = utc_date_string(reading.fetched_at_ms);
    let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
    let prev = guard.get(&reading.credential).cloned();
    // A local-only predecessor reconciles the same way: its
    // `estimated_used` is the recorded delta, so the kept remainder
    // is exactly the burn analytics has not caught up with yet.
    let (delta, per_model, reqs, est_reqs, unpriced, last_local) = match &prev {
        Some(old) if old.day == day => {
            let keep = (old.estimated_used() - reading.used_today)
                .clamp(0.0, 1e12);
            let keep = if keep.is_finite() { keep } else { 0.0 };
            // Scale the per-model split to the kept remainder; the
            // split is informational, the total is the contract.
            let scale = if old.local_delta_neurons > 0.0 {
                keep / old.local_delta_neurons
            } else {
                0.0
            };
            let per = old
                .local_per_model
                .iter()
                .map(|(m, n)| (m.clone(), n * scale))
                .filter(|(_, n)| *n > 0.0)
                .collect();
            (
                keep,
                per,
                old.local_delta_requests,
                old.local_delta_estimated_requests,
                old.local_unpriced_requests,
                old.last_local_usage_at_ms,
            )
        }
        _ => (0.0, BTreeMap::new(), 0, 0, 0, 0),
    };
    // Pricing is best-effort: an empty price table on the reading
    // never wipes previously fetched prices.
    let (prices, prices_fetched_at_ms) = if reading.model_prices.is_empty() {
        match prev.as_ref().filter(|old| !old.prices.is_empty()) {
            Some(old) => (old.prices.clone(), old.prices_fetched_at_ms),
            None => (Vec::new(), reading.prices_fetched_at_ms),
        }
    } else {
        (reading.model_prices.clone(), reading.prices_fetched_at_ms)
    };
    let anchor = Anchor {
        credential: reading.credential.clone(),
        provider: reading.provider.clone(),
        connection_id: reading.connection_id.clone(),
        connection_name: reading.connection_name.clone(),
        account_id_masked: reading
            .account_id_masked
            .clone()
            .or_else(|| prev.as_ref().and_then(|old| old.account_id_masked.clone())),
        day,
        anchor_used: reading.used_today,
        anchor_per_model: reading.per_model_usage.clone(),
        anchor_fetched_at_ms: reading.fetched_at_ms,
        data_as_of_ms: reading.data_as_of_ms,
        prices,
        prices_fetched_at_ms,
        local_delta_neurons: delta,
        local_per_model: per_model,
        local_delta_requests: reqs,
        local_delta_estimated_requests: est_reqs,
        local_unpriced_requests: unpriced,
        last_local_usage_at_ms: last_local,
        local_only: false,
        local_since_ms: 0,
        last_error: String::new(),
        last_refresh_error_at_ms: 0,
    };
    guard.insert(anchor.credential.clone(), anchor.clone());
    cap_anchors(&mut guard);
    drop(guard);
    save_anchors(true);
    anchor
}

/// True when any anchor exists — the request hot path checks this
/// before doing any credential resolution.
pub fn has_anchors() -> bool {
    !anchors().read().unwrap_or_else(|e| e.into_inner()).is_empty()
}

fn price_for<'a>(prices: &'a [ModelPrice], model: &str) -> Option<&'a ModelPrice> {
    if let Some(p) = prices.iter().find(|p| p.model == model) {
        return Some(p);
    }
    // Routed model may carry a provider prefix (`cf/@cf/…`) or omit the
    // `@cf/` namespace the catalog uses.
    prices.iter().find(|p| {
        model.ends_with(&p.model) || p.model.ends_with(model)
    })
}

/// Roll a local-only anchor into a new UTC day: yesterday's delta
/// says nothing about today's allocation, but prices carry over.
/// Returns false for upstream anchors (their day rollover waits for
/// the next fetch to re-anchor, per Pedro's design).
fn rollover_local_anchor(anchor: &mut Anchor, now: u128) -> bool {
    let today = utc_date_string(now);
    if anchor.day == today {
        return true;
    }
    if !anchor.local_only {
        return false;
    }
    anchor.day = today;
    anchor.anchor_used = 0.0;
    anchor.anchor_per_model.clear();
    anchor.anchor_fetched_at_ms = 0;
    anchor.local_delta_neurons = 0.0;
    anchor.local_per_model.clear();
    anchor.local_delta_requests = 0;
    anchor.local_delta_estimated_requests = 0;
    anchor.local_unpriced_requests = 0;
    anchor.last_local_usage_at_ms = 0;
    anchor.local_since_ms = now;
    true
}

/// Record one served response against its credential's anchor.
/// `reported_neurons` wins when the provider sent it; otherwise the
/// delta is estimated from tokens × the model's neuron price. No
/// anchor records nothing — a refresh seeds an upstream anchor, or a
/// local-only one when analytics is refused, and burn accumulates
/// from there. A local-only anchor rolls into the new day on its
/// own so midnight burn is not lost waiting for a refresh.
#[allow(clippy::too_many_arguments)]
pub fn record_local_usage(
    api_key: &str,
    model: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    cache_read_tokens: u64,
    reported_neurons: f64,
    now: u128,
) {
    let credential = crate::usage_probe::credential_id(api_key);
    let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
    let Some(anchor) = guard.get_mut(&credential) else { return };
    if !rollover_local_anchor(anchor, now) {
        return;
    }
    let (neurons, estimated) = if reported_neurons.is_finite() && reported_neurons > 0.0 {
        (reported_neurons, false)
    } else {
        match price_for(&anchor.prices, model)
            .and_then(|p| p.neurons_for(prompt_tokens, completion_tokens, cache_read_tokens))
        {
            Some(n) => (n, true),
            None => {
                anchor.local_unpriced_requests += 1;
                anchor.last_local_usage_at_ms = now;
                drop(guard);
                save_anchors(false);
                return;
            }
        }
    };
    let neurons = neurons.min(1e9);
    anchor.local_delta_neurons = (anchor.local_delta_neurons + neurons).min(1e12);
    *anchor.local_per_model.entry(model.to_string()).or_insert(0.0) += neurons;
    anchor.local_delta_requests += 1;
    if estimated {
        anchor.local_delta_estimated_requests += 1;
    }
    anchor.last_local_usage_at_ms = now;
    drop(guard);
    save_anchors(false);
}

// --- Cache (fail-soft: an error keeps the last good reading, marked) ---

fn cache() -> &'static RwLock<BTreeMap<String, Arc<QuotaReading>>> {
    static CACHE: OnceLock<RwLock<BTreeMap<String, Arc<QuotaReading>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub fn install(mut reading: QuotaReading) {
    let anchor = reconcile(&reading);
    if reading.model_prices.is_empty() && !anchor.prices.is_empty() {
        reading.model_prices = anchor.prices.clone();
        reading.prices_fetched_at_ms = anchor.prices_fetched_at_ms;
    }
    if reading.account_id_masked.is_none() {
        reading.account_id_masked = anchor.account_id_masked.clone();
    }
    apply_anchor(&mut reading, &anchor);
    let mut guard = cache().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(reading.credential.clone(), Arc::new(reading));
    cap_cache(&mut guard);
}

/// Overlay the live anchor delta onto a cached reading at read time,
/// so estimates move with traffic between upstream fetches.
fn with_live_delta(reading: &QuotaReading) -> Arc<QuotaReading> {
    let guard = anchors().read().unwrap_or_else(|e| e.into_inner());
    match guard.get(&reading.credential) {
        Some(anchor) if anchor.day == utc_date_string(crate::usage_probe::now_ms()) => {
            let mut r = reading.clone();
            apply_anchor(&mut r, anchor);
            Arc::new(r)
        }
        _ => Arc::new(reading.clone()),
    }
}

pub fn snapshot_all() -> Vec<Arc<QuotaReading>> {
    cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .map(|r| with_live_delta(r))
        .collect()
}

pub fn snapshot_for_credential(credential: &str) -> Option<Arc<QuotaReading>> {
    cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .map(|r| with_live_delta(r))
}

/// Selection signal: estimated headroom (anchor + local delta) for
/// this credential, if any. Callers take `min(local_headroom, this)` —
/// upstream can only lower headroom, never raise it past user limits
/// or learned cooldowns. The delta keeps the estimate honest between
/// fetches, so the trust window is ANCHOR_TRUST_MS, not FRESH_MS.
pub fn headroom_for_key(api_key: Option<&str>, now: u128) -> Option<f64> {
    let key = api_key.filter(|k| !k.trim().is_empty())?;
    let reading = snapshot_for_credential(&crate::usage_probe::credential_id(key))?;
    reading.estimated_fresh(now).then_some(reading.estimated_headroom)
}

/// Record a failed refresh without losing the last good numbers. A
/// reading that carries a trusted anchor (`anchor_fetched_at_ms > 0`)
/// survives any number of consecutive failures: only the error text and
/// the stale flag move, so the anchor + local delta keeps driving
/// selection until it ages out on its own (`estimated_fresh`). Gating
/// the keep on `error.is_empty()` made the *second* consecutive failure
/// replace the anchored reading with a blank placeholder.
///
/// With no trusted anchor today (analytics refused, no account id),
/// a local-only anchor is seeded/kept instead so gateway burn
/// accumulates into an estimated reading; see
/// [`install_refresh_error`].
pub fn install_error(credential: &str, provider: &str, connection_id: &str, name: &str, error: String, now: u128) {
    install_refresh_error(credential, provider, connection_id, name, None, error, None, now);
}

fn update_anchor_prices(anchor: &mut Anchor, prices: Option<(Vec<ModelPrice>, u128)>) {
    if let Some((prices, fetched_at_ms)) = prices {
        if !prices.is_empty()
            && (anchor.prices.is_empty() || fetched_at_ms >= anchor.prices_fetched_at_ms)
        {
            anchor.prices = prices;
            anchor.prices_fetched_at_ms = fetched_at_ms;
        }
    }
}

/// Failed-refresh install with everything the fetch learned anyway:
/// the account id (masked into the reading) and any model prices
/// fetched before/around the failure, so local burn can be priced
/// even while analytics is refused.
#[allow(clippy::too_many_arguments)]
pub fn install_refresh_error(
    credential: &str,
    provider: &str,
    connection_id: &str,
    name: &str,
    account_id: Option<&str>,
    error: String,
    prices: Option<(Vec<ModelPrice>, u128)>,
    now: u128,
) {
    let today = utc_date_string(now);
    let masked = account_id.map(mask_account_id);
    let anchor_snapshot = anchors()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .cloned();
    let prev_reading = cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .cloned();
    let anchored_anchor = anchor_snapshot.filter(|a| {
        a.day == today && !a.local_only && a.anchor_fetched_at_ms > 0
    });
    let anchored_prev = prev_reading.filter(|r| {
        !r.local_only
            && r.anchor_fetched_at_ms > 0
            && utc_date_string(r.anchor_fetched_at_ms) == today
    });

    if anchored_anchor.is_some() || anchored_prev.is_some() {
        if anchored_anchor.is_some() {
            // In-place under the write lock: a concurrent
            // record_local_usage must not lose its delta to a
            // clone-and-write-back of the whole anchor.
            let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
            if let Some(anchor) = guard.get_mut(credential) {
                anchor.last_error = error.clone();
                anchor.last_refresh_error_at_ms = now;
                if masked.is_some() {
                    anchor.account_id_masked = masked.clone();
                }
                update_anchor_prices(anchor, prices);
            }
            drop(guard);
            save_anchors(true);
        }
        let mut reading = match anchored_prev {
            Some(prev) => (*prev).clone(),
            None => reading_from_anchor(anchored_anchor.as_ref().expect("anchored checked")),
        };
        reading.provider = provider.into();
        reading.connection_id = connection_id.into();
        reading.connection_name = name.into();
        if masked.is_some() {
            reading.account_id_masked = masked;
        }
        reading.stale = true;
        reading.error = error;
        if let Some(anchor) = &anchored_anchor {
            apply_anchor(&mut reading, anchor);
        }
        let mut guard = cache().write().unwrap_or_else(|e| e.into_inner());
        guard.insert(credential.to_string(), Arc::new(reading));
        cap_cache(&mut guard);
        return;
    }

    // No trusted upstream anchor today: seed or keep the local-only
    // anchor so burn accumulates from here (and yesterday's numbers
    // are never presented as today's).
    let anchor = {
        let mut guard = anchors().write().unwrap_or_else(|e| e.into_inner());
        let anchor = guard.entry(credential.to_string()).or_insert_with(|| Anchor {
            credential: credential.to_string(),
            day: today.clone(),
            local_only: true,
            local_since_ms: now,
            ..Default::default()
        });
        if anchor.day != today {
            anchor.day = today;
            anchor.anchor_per_model.clear();
            anchor.data_as_of_ms = None;
            anchor.local_delta_neurons = 0.0;
            anchor.local_per_model.clear();
            anchor.local_delta_requests = 0;
            anchor.local_delta_estimated_requests = 0;
            anchor.local_unpriced_requests = 0;
            anchor.last_local_usage_at_ms = 0;
            anchor.local_since_ms = now;
        }
        anchor.local_only = true;
        anchor.anchor_used = 0.0;
        anchor.anchor_fetched_at_ms = 0;
        anchor.provider = provider.into();
        anchor.connection_id = connection_id.into();
        anchor.connection_name = name.into();
        if masked.is_some() {
            anchor.account_id_masked = masked;
        }
        if anchor.local_since_ms == 0 {
            anchor.local_since_ms = now;
        }
        update_anchor_prices(anchor, prices);
        anchor.last_error = error.clone();
        anchor.last_refresh_error_at_ms = now;
        let anchor = anchor.clone();
        cap_anchors(&mut guard);
        anchor
    };
    save_anchors(true);
    let reading = local_fallback_reading(&anchor, error, now);
    let mut guard = cache().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(credential.to_string(), Arc::new(reading));
    cap_cache(&mut guard);
}

// --- Fetching (egress-pinned) ---

struct Target {
    provider: String,
    connection_id: String,
    name: String,
    key: String,
    credential: String,
    account_id: Option<String>,
    proxy_url: Option<String>,
    /// Extras headers snapshot, compared by the admin re-gate
    /// (`exit_for_egress` reads them fresh at dial time).
    headers: Vec<crate::server::providers_admin::ConnectionHeader>,
}

fn targets(state: &crate::state::AppState, admin_triggered: bool) -> Vec<Target> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for conn in state.provider_connections.all_unmasked() {
        if !conn.enabled {
            continue;
        }
        if fetcher_for(&conn.provider, conn.base_url.as_deref()).is_none() {
            continue;
        }
        let Some(key) = conn.api_key.clone().filter(|k| crate::config::is_usable_api_key(k)) else {
            continue;
        };
        // Admin-triggered refresh must not dial an internal endpoint
        // or internal egress, nor an operator-designated free-lane
        // credential; skip before credential dedupe so a public twin
        // of the same key still refreshes.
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
        out.push(Target {
            account_id: account_id_of(conn.account_id.as_deref(), conn.base_url.as_deref()),
            provider: conn.provider.clone(),
            connection_id: conn.id.clone(),
            name: if conn.name.is_empty() { conn.id.clone() } else { conn.name.clone() },
            key,
            credential,
            proxy_url: conn.proxy_url.clone(),
            headers: state.provider_connections.extras(&conn.id).headers,
        });
    }
    out
}

/// One HTTP call through the connection's egress pin (fail-closed: an
/// unresolvable pin errors instead of dialing direct with the token).
async fn call(
    state: &crate::state::AppState,
    target: &Target,
    method: reqwest::Method,
    url: &str,
    body: Option<Value>,
    admin_triggered: bool,
) -> Result<Value, String> {
    // Per-dial, not per-target: analytics plus up to ten pricing
    // pages, and a row designated/retargeted mid-fetch must not be
    // dialed again.
    if admin_triggered && !admin_target_still_allowed(state, target) {
        return Err("quota dial skipped: target no longer admin-refreshable".to_string());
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
        .request(method, &final_url)
        .header("authorization", format!("Bearer {}", target.key.trim()))
        .header("accept", "application/json")
        .header("user-agent", "omniroute-rust")
        .timeout(std::time::Duration::from_secs(20));
    for (k, v) in headers {
        // Egress/relay headers ride along, but never over the lane's
        // own authorization/accept/user-agent (credential drift twin
        // of the opencode_quota guard).
        if ["authorization", "accept", "user-agent"]
            .iter()
            .any(|own| k.eq_ignore_ascii_case(own))
        {
            continue;
        }
        req = req.header(k, v);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req.send().await.map_err(|e| format!("request failed: {e}"))?;
    let status = response.status().as_u16();
    let text = crate::upstream::executor::read_response_text_capped(
        response,
        crate::upstream::executor::MAX_CONTROL_BODY_BYTES,
    )
    .await
    .map_err(|e| format!("body read failed: {e}"))?;
    if !(200..300).contains(&status) {
        // Body may echo request metadata; keep only a short prefix and
        // never the token (it is not in the response, but be conservative).
        return Err(format!(
            "cloudflare returned HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    serde_json::from_str(&text).map_err(|e| format!("invalid JSON: {e}"))
}

/// Best-effort pricing resolution: a failed/empty/partial pricing
/// fetch never discards a successful analytics reading and never
/// wipes previously fetched prices. Returns `(prices, fetched_at,
/// note)`; `fetched_at` stays at the previous fetch (or 0) whenever
/// the table is not freshly complete, so the next refresh retries
/// instead of caching a failure for the price TTL.
pub fn resolve_prices(
    prev: Option<(Vec<ModelPrice>, u128)>,
    fetched: Vec<ModelPrice>,
    fetch_error: Option<String>,
    now: u128,
) -> (Vec<ModelPrice>, u128, Option<String>) {
    let prev = prev.filter(|(prices, _)| !prices.is_empty());
    match fetch_error {
        None if !fetched.is_empty() => (fetched, now, None),
        None => match prev {
            Some((prices, fetched_at_ms)) => (
                prices,
                fetched_at_ms,
                Some(
                    "Model pricing refresh returned no models; using previously fetched prices."
                        .into(),
                ),
            ),
            None => (
                Vec::new(),
                0,
                Some(
                    "Model pricing returned no models; local burn uses response-reported \
                     neurons only."
                        .into(),
                ),
            ),
        },
        Some(error) => match prev {
            Some((prices, fetched_at_ms)) => (
                prices,
                fetched_at_ms,
                Some(format!(
                    "Model pricing refresh failed ({error}); using previously fetched prices."
                )),
            ),
            None if !fetched.is_empty() => (
                fetched,
                0,
                Some(format!(
                    "Model pricing refresh was incomplete ({error}); using the partial price \
                     list until the next refresh."
                )),
            ),
            None => (
                Vec::new(),
                0,
                Some(format!(
                    "Model pricing unavailable ({error}); local burn uses response-reported \
                     neurons only."
                )),
            ),
        },
    }
}

/// Previously fetched prices for a credential, from the anchor store
/// or the reading cache, whichever is newer.
fn previous_prices(credential: &str) -> Option<(Vec<ModelPrice>, u128)> {
    let from_anchor = anchors()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .filter(|a| !a.prices.is_empty())
        .map(|a| (a.prices.clone(), a.prices_fetched_at_ms));
    let from_cache = cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .filter(|r| !r.model_prices.is_empty())
        .map(|r| (r.model_prices.clone(), r.prices_fetched_at_ms));
    match (from_anchor, from_cache) {
        (Some(anchor), Some(cached)) => {
            Some(if cached.1 > anchor.1 { cached } else { anchor })
        }
        (anchor, cached) => anchor.or(cached),
    }
}

/// Page through `/ai/models/search`; a mid-pagination failure returns
/// the partial table plus the error instead of failing the refresh.
async fn fetch_prices(
    state: &crate::state::AppState,
    target: &Target,
    account_id: &str,
    admin_triggered: bool,
) -> (Vec<ModelPrice>, Option<String>) {
    let mut all = Vec::new();
    let mut error = None;
    for page in 1..=10u32 {
        let url = format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/models/search?per_page=100&page={page}"
        );
        let batch = match call(state, target, reqwest::Method::GET, &url, None, admin_triggered).await {
            Ok(body) => match parse_cf_model_prices(&body) {
                Ok(batch) => batch,
                Err(e) => {
                    error = Some(format!(
                        "model pricing refused — the token may need Workers AI Read ({e})"
                    ));
                    break;
                }
            },
            Err(e) => {
                error = Some(if e.contains("HTTP 401") || e.contains("HTTP 403") {
                    format!("model pricing refused — the token may need Workers AI Read ({e})")
                } else {
                    format!("model pricing request failed: {e}")
                });
                break;
            }
        };
        let n = batch.len();
        all.extend(batch);
        if n < 100 {
            break;
        }
    }
    all.sort_by(|a, b| a.model.cmp(&b.model));
    all.dedup_by(|a, b| a.model == b.model);
    (all, error)
}

struct FetchOutcome {
    reading: Option<QuotaReading>,
    error: Option<String>,
    /// Prices learned (or carried) regardless of the analytics
    /// outcome, so a local-only anchor can price gateway burn.
    prices: Option<(Vec<ModelPrice>, u128)>,
    account_id: Option<String>,
}

async fn fetch_one(
    state: &crate::state::AppState,
    target: &Target,
    now: u128,
    admin_triggered: bool,
) -> FetchOutcome {
    let Some(account_id) = target.account_id.clone() else {
        return FetchOutcome {
            reading: None,
            error: Some(actionable_cf_error("no Cloudflare account id", None)),
            prices: previous_prices(&target.credential),
            account_id: None,
        };
    };
    let query = json!({
        "query": "query($accountTag:String!,$date:String!){viewer{accounts(filter:{accountTag:$accountTag}){aiInferenceAdaptiveGroups(limit:1000,filter:{date:$date}){sum{totalNeurons} dimensions{modelId}}}}}",
        "variables": {"accountTag": account_id, "date": utc_date_string(now)},
    });
    let analytics = match call(
        state,
        target,
        reqwest::Method::POST,
        "https://api.cloudflare.com/client/v4/graphql",
        Some(query),
        admin_triggered,
    )
    .await
    {
        Ok(body) => parse_cf_analytics(&body),
        Err(e) => Err(e),
    };

    // Pricing is best-effort and independent of analytics: reuse the
    // cached table inside its TTL, otherwise fetch and resolve
    // against the previous table. Even when analytics is refused,
    // fresh prices let the local-only anchor price gateway burn.
    let prev_prices = previous_prices(&target.credential);
    let (prices, prices_at, pricing_note) = match prev_prices
        .clone()
        .filter(|(prices, fetched_at_ms)| {
            !prices.is_empty() && now.saturating_sub(*fetched_at_ms) <= PRICE_TTL_MS
        }) {
        Some((prices, fetched_at_ms)) => (prices, fetched_at_ms, None),
        None => {
            let (fetched, fetch_error) = fetch_prices(state, target, &account_id, admin_triggered).await;
            resolve_prices(prev_prices, fetched, fetch_error, now)
        }
    };

    match analytics {
        Ok((used, per_model)) => {
            let mut reading = build_reading(
                &target.provider,
                &target.connection_id,
                &target.name,
                &target.credential,
                Some(&account_id),
                used,
                per_model,
                prices.clone(),
                prices_at,
                now,
            );
            if let Some(note) = pricing_note {
                reading.note = format!("{} {note}", reading.note);
            }
            FetchOutcome {
                reading: Some(reading),
                error: None,
                prices: Some((prices, prices_at)),
                account_id: Some(account_id),
            }
        }
        Err(raw) => {
            let mut error = actionable_cf_error(&raw, Some(&account_id));
            if prices.is_empty() {
                if let Some(note) = pricing_note {
                    error = format!("{error} {note}");
                }
            }
            FetchOutcome {
                reading: None,
                error: Some(error),
                prices: Some((prices, prices_at)),
                account_id: Some(account_id),
            }
        }
    }
}

/// Refresh every covered connection (deduplicated by credential),
/// with bounded concurrency: dozens of accounts behind proxies must
/// not serialize. Installs happen after the fan-out, in completion
/// order. Returns how many readings were updated (success or
/// recorded error).
pub async fn refresh_all(state: &crate::state::AppState) -> usize {
    refresh_all_scoped(state, false).await
}

/// Refresh triggered by a management principal: an admin API key
/// refreshes only public, non-designated targets.
pub async fn refresh_all_for_principal(
    state: &crate::state::AppState,
    admin_triggered: bool,
) -> usize {
    refresh_all_scoped(state, admin_triggered).await
}

/// Execution-time re-gate for an admin-triggered target snapshot,
/// twin of `opencode_quota`'s: targets queue behind the bounded
/// fan-out, and an operator could designate, retarget internal,
/// rotate, disable or delete the row after collection. The fresh
/// row must still be public, non-designated, enabled, and identical
/// in every field the dial uses, extras headers included. A public
/// egress identity shared with a designated row is provider
/// routing, not the designated credential; internal egress is
/// refused. Re-run per dial and again before install.
fn admin_target_still_allowed(state: &crate::state::AppState, target: &Target) -> bool {
    let Some(conn) = state.provider_connections.get(&target.connection_id) else {
        return false;
    };
    conn.enabled
        && !conn.free_lane_account
        && !crate::server::admin::connection_dial_is_internal(state, &conn)
        && conn.provider == target.provider
        && conn.api_key.as_deref() == Some(target.key.as_str())
        && conn.proxy_url == target.proxy_url
        && state.provider_connections.extras(&conn.id).headers == target.headers
        && (if conn.name.is_empty() { &conn.id } else { &conn.name }) == &target.name
        && fetcher_for(&conn.provider, conn.base_url.as_deref()).is_some()
        && account_id_of(conn.account_id.as_deref(), conn.base_url.as_deref()) == target.account_id
}

async fn refresh_all_scoped(state: &crate::state::AppState, admin_triggered: bool) -> usize {
    use futures::stream::{self, StreamExt};
    init(&state.config.data_dir);
    let now = crate::usage_probe::now_ms();
    let targets = targets(state, admin_triggered);
    let results: Vec<(Target, Option<FetchOutcome>)> =
        stream::iter(targets.into_iter().map(|target| async move {
            if admin_triggered && !admin_target_still_allowed(state, &target) {
                return (target, None);
            }
            let outcome = fetch_one(state, &target, now, admin_triggered).await;
            (target, Some(outcome))
        }))
        .buffer_unordered(REFRESH_CONCURRENCY)
        .collect()
        .await;
    let mut updated = 0usize;
    for (target, outcome) in results {
        let Some(outcome) = outcome else {
            continue;
        };
        // Install-time re-gate: designation during the fetch must
        // not let an admin-triggered reading (or error) land, and
        // skipped installs do not count as updated.
        if admin_triggered && !admin_target_still_allowed(state, &target) {
            continue;
        }
        updated += 1;
        match outcome.reading {
            Some(reading) => {
                tracing::info!(
                    provider = %target.provider,
                    credential = %target.credential,
                    used_today = reading.used_today,
                    remaining_today = reading.remaining_today,
                    "upstream quota: cloudflare neurons"
                );
                install(reading);
            }
            None => {
                let error = outcome
                    .error
                    .unwrap_or_else(|| "upstream quota refresh failed".to_string());
                tracing::debug!(provider = %target.provider, credential = %target.credential, %error, "upstream quota refresh failed");
                install_refresh_error(
                    &target.credential,
                    &target.provider,
                    &target.connection_id,
                    &target.name,
                    outcome.account_id.as_deref(),
                    error,
                    outcome.prices,
                    now,
                );
            }
        }
    }
    updated
}

pub fn spawn_background(state: Arc<crate::state::AppState>, ttl_seconds: u64) {
    init(&state.config.data_dir);
    tokio::spawn(async move {
        let ttl = ttl_seconds.max(300);
        loop {
            refresh_all(&state).await;
            crate::sleep_wall(std::time::Duration::from_secs(ttl)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn admin_refresh_skips_internal_proxy_targets() {
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, proxy) in [
            ("c-in", "http://127.0.0.1:3128"),
            ("c-pub", "http://proxy.example.com:3128"),
        ] {
            state.provider_connections.upsert(ProviderConnection {
                id: id.into(),
                provider: "cloudflare-workers-ai".into(),
                name: id.into(),
                api_key: Some("cf-key-shared-123456".into()),
                proxy_url: Some(proxy.into()),
                enabled: true,
                ..Default::default()
            }).unwrap();
        }
        // Operator/background: one deduped target. Admin: internal
        // skipped before dedupe, public twin still refreshes.
        assert_eq!(targets(&state, false).len(), 1);
        let admin_targets = targets(&state, true);
        assert_eq!(admin_targets.len(), 1);
        assert_eq!(admin_targets[0].connection_id, "c-pub");
    }

    #[test]
    fn admin_refresh_skips_designated_targets() {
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
                    provider: "cloudflare-workers-ai".into(),
                    name: id.into(),
                    api_key: Some(key.into()),
                    enabled: true,
                    free_lane_account: designated,
                    ..Default::default()
                })
                .unwrap();
        }
        let operator_ids: Vec<String> = targets(&state, false)
            .iter()
            .map(|t| t.connection_id.clone())
            .collect();
        assert_eq!(operator_ids, ["c-des", "c-pub", "c-des-only"]);
        // Admin: designated skipped before dedupe; public twin of the
        // shared key still refreshes, designated-only key never dials.
        let admin_targets = targets(&state, true);
        let admin_ids: Vec<&str> = admin_targets
            .iter()
            .map(|t| t.connection_id.as_str())
            .collect();
        assert_eq!(admin_ids, ["c-twin", "c-pub"]);
        // Twin attribution by credential, as in opencode_quota.
        let operator_targets = targets(&state, false);
        assert_eq!(admin_targets[0].credential, operator_targets[0].credential);

        // Execution-time re-gate after designate / internal retarget /
        // delete refuses the stale snapshot.
        let target = &admin_targets[1];
        assert!(admin_target_still_allowed(&state, target));
        let mut row = state.provider_connections.get("c-pub").unwrap();
        row.free_lane_account = true;
        state.provider_connections.upsert(row.clone()).unwrap();
        assert!(!admin_target_still_allowed(&state, target));
        row.free_lane_account = false;
        row.proxy_url = Some("http://127.0.0.1:3128".into());
        state.provider_connections.upsert(row).unwrap();
        assert!(!admin_target_still_allowed(&state, target));
        state.provider_connections.remove("c-pub").unwrap();
        assert!(!admin_target_still_allowed(&state, target));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the anchor state is process-wide; hold it for the whole test
    async fn admin_refresh_designated_only_dials_nothing() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        use crate::server::providers_admin::ProviderConnection;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(ProviderConnection {
                id: "c-des".into(),
                provider: "cloudflare-workers-ai".into(),
                name: "c-des".into(),
                api_key: Some("key-designated".into()),
                enabled: true,
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(refresh_all_for_principal(&state, true).await, 0);
    }

    #[test]
    fn detection_by_provider_id_and_host() {
        assert!(fetcher_for("cloudflare-workers-ai", None).is_some());
        assert!(fetcher_for("openai-compatible-cf", Some("https://api.cloudflare.com/client/v4/accounts/x/ai/v1")).is_some());
        assert!(fetcher_for("openai", Some("https://api.openai.com/v1")).is_none());
        assert!(fetcher_for(
            "openai-compatible-cf",
            Some("https://api.cloudflare.com.evil.example/client/v4/accounts/x/ai/v1")
        )
        .is_none());
        assert!(fetcher_for("notcloudflare", None).is_none());
        assert!(fetcher_for("cloudflare-ai", None).is_some());
    }

    #[test]
    fn account_id_from_field_or_base_url() {
        assert_eq!(account_id_of(Some(" abc123 "), None).as_deref(), Some("abc123"));
        assert_eq!(
            account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/deadbeef/ai/v1")).as_deref(),
            Some("deadbeef")
        );
        assert_eq!(account_id_of(None, Some("https://api.cloudflare.com/client/v4/ai/v1")), None);
        assert_eq!(mask_account_id("deadbeef"), "…beef");
    }

    #[test]
    fn utc_day_math() {
        // 2026-12-18T11:00:00Z
        let ms = 1_797_591_600_000u128;
        assert_eq!(utc_date_string(ms), "2026-12-18");
        assert_eq!(next_utc_midnight_ms(ms), 1_797_638_400_000);
        assert_eq!(utc_date_string(0), "1970-01-01");
    }

    #[test]
    fn analytics_fixture_sums_per_model() {
        let body = json!({"data":{"viewer":{"accounts":[{"aiInferenceAdaptiveGroups":[
            {"dimensions":{"modelId":"@cf/zai-org/glm-4.7-flash"},"sum":{"totalNeurons":2029.33}},
            {"dimensions":{"modelId":"@cf/openai/gpt-oss-20b"},"sum":{"totalNeurons":2592.97}}
        ]}]}},"errors":null});
        let (total, per) = parse_cf_analytics(&body).unwrap();
        assert!((total - 4622.30).abs() < 0.01);
        assert_eq!(per[0].model, "@cf/openai/gpt-oss-20b");
    }

    #[test]
    fn analytics_permission_error_is_named() {
        let body = json!({"data":null,"errors":[{"message":"not authorized"}]});
        let err = parse_cf_analytics(&body).unwrap_err();
        assert!(err.contains("Account Analytics Read"), "{err}");
    }

    #[test]
    fn model_prices_convert_usd_to_neurons() {
        // Llama 3.1 8B fp8-fast: $0.045/M in, $0.384/M out on the pricing
        // page = 4,119 / 34,868 neurons per M.
        let body = json!({"success":true,"result":[
            {"name":"@cf/meta/llama-3.1-8b-instruct-fp8-fast","properties":[
                {"property_id":"context_window","value":"131072"},
                {"property_id":"price","value":[
                    {"unit":"per M input tokens","price":0.045,"currency":"USD"},
                    {"unit":"per M output tokens","price":0.384,"currency":"USD"}
                ]}
            ]},
            {"name":"@cf/example/image","properties":[
                {"property_id":"price","value":[{"unit":"per image","price":0.01,"currency":"USD"}]}
            ]}
        ]});
        let prices = parse_cf_model_prices(&body).unwrap();
        let llama = &prices[1];
        assert_eq!(llama.neurons_per_m_input_tokens, Some(4091.0)); // 0.045/0.000011
        assert_eq!(llama.neurons_per_m_output_tokens, Some(34909.0));
        // Typical request: 1k in + 500 out ≈ 4.09 + 17.45 neurons.
        let per = llama.est_neurons_per_request.unwrap();
        assert!((per - 21.55).abs() < 0.1, "{per}");
        assert_eq!(llama.est_requests_remaining(10_000.0), Some(464));
        // Non-token units stay unpriced, never guessed.
        assert_eq!(prices[0].est_neurons_per_request, None);
    }

    #[test]
    fn reading_clamps_remaining_and_headroom() {
        let r = build_reading("cloudflare-workers-ai", "c1", "cf", "fp", Some("deadbeef"), 12_000.0, vec![], vec![], 0, 1_797_591_600_000);
        assert_eq!(r.remaining_today, 0.0);
        assert_eq!(r.headroom, 0.0);
        assert_eq!(r.account_id_masked.as_deref(), Some("…beef"));
        assert_eq!(r.resets_at_ms, 1_797_638_400_000);
    }

    #[test]
    fn failed_refresh_keeps_last_good_reading_stale() {
        let now = crate::usage_probe::now_ms();
        let cred = format!("test-cred-{now}");
        install(build_reading("cloudflare-workers-ai", "c1", "cf", &cred, None, 100.0, vec![], vec![], now, now));
        install_error(&cred, "cloudflare-workers-ai", "c1", "cf", "boom".into(), now);
        let r = snapshot_for_credential(&cred).unwrap();
        assert!(r.stale);
        assert_eq!(r.used_today, 100.0);
        assert!(!r.fresh(now), "errored reading must not drive selection");
        // A second (and third) consecutive failure must not wipe the
        // trusted anchor: the numbers stay, only the error text moves.
        install_error(&cred, "cloudflare-workers-ai", "c1", "cf", "boom again".into(), now + 1_000);
        install_error(&cred, "cloudflare-workers-ai", "c1", "cf", "still down".into(), now + 2_000);
        let r = snapshot_for_credential(&cred).unwrap();
        assert!(r.stale);
        assert_eq!(r.error, "still down");
        assert_eq!(r.used_today, 100.0);
        assert_eq!(r.anchor_fetched_at_ms, now);
        assert_eq!(r.estimated_remaining_today, 9_900.0);
        assert!(r.estimated_fresh(now), "anchor+delta stays trusted across failures");
    }
    fn priced(model: &str, input: f64, output: f64) -> ModelPrice {
        ModelPrice {
            model: model.into(),
            neurons_per_m_input_tokens: Some(input),
            neurons_per_m_output_tokens: Some(output),
            ..Default::default()
        }
    }

    #[test]
    fn anchor_delta_covers_analytics_lag() {
        // Lag simulation: upstream anchors at 4,000 used; the gateway
        // then burns 1,500 neurons analytics cannot see yet. Estimated
        // remaining must reflect the burn, upstream remaining must not.
        let now = crate::usage_probe::now_ms();
        let key = format!("lag-key-{now}");
        let cred = crate::usage_probe::credential_id(&key);
        install(build_reading(
            "cloudflare-workers-ai", "c1", "cf", &cred, None, 4_000.0, vec![],
            vec![priced("@cf/meta/llama-3.1-8b-instruct-fp8-fast", 4_119.0, 34_868.0)],
            now, now,
        ));
        // Reported neurons win.
        record_local_usage(&key, "@cf/meta/llama-3.1-8b-instruct-fp8-fast", 0, 0, 0, 1_000.0, now);
        // Token x price estimate: 100k in + 10k out = 411.9 + 348.68.
        record_local_usage(&key, "@cf/meta/llama-3.1-8b-instruct-fp8-fast", 100_000, 10_000, 0, 0.0, now);
        // Unpriced model: counted, never guessed.
        record_local_usage(&key, "@cf/unknown/model", 100_000, 10_000, 0, 0.0, now);

        let r = snapshot_for_credential(&cred).unwrap();
        assert_eq!(r.upstream_remaining_today, 6_000.0);
        assert!((r.local_delta_neurons - 1_760.58).abs() < 0.01, "{}", r.local_delta_neurons);
        assert_eq!(r.lag_covered_neurons, r.local_delta_neurons);
        assert!((r.estimated_remaining_today - 4_239.42).abs() < 0.01);
        assert_eq!(r.local_delta_requests, 2);
        assert_eq!(r.local_delta_estimated_requests, 1);
        assert_eq!(r.local_unpriced_requests, 1);
        assert!(r.estimated_fresh(now));
        let h = headroom_for_key(Some(&key), now).unwrap();
        assert!((h - 0.423942).abs() < 0.0001, "{h}");
    }

    #[test]
    fn safety_margin_default_is_zero_squeeze() {
        assert_eq!(QUOTA_SAFETY_MARGIN_FRACTION, 0.0);
        assert_eq!(margin_adjusted_headroom(0.423942), 0.423942);
        assert_eq!(margin_adjusted_headroom(0.0), 0.0);
        assert_eq!(margin_adjusted_headroom(1.5), 1.0);
    }

    #[test]
    fn reconcile_never_double_counts_when_analytics_catches_up() {
        let now = crate::usage_probe::now_ms();
        let key = format!("reconcile-key-{now}");
        let cred = crate::usage_probe::credential_id(&key);
        install(build_reading("cloudflare-workers-ai", "c1", "cf", &cred, None, 4_000.0, vec![], vec![], now, now));
        record_local_usage(&key, "@cf/m", 0, 0, 0, 1_500.0, now);
        // Analytics catches up partially: anchor 5,000 (1,000 of the
        // delta now visible). Kept delta = 5,500 - 5,000 = 500.
        install(build_reading("cloudflare-workers-ai", "c1", "cf", &cred, None, 5_000.0, vec![], vec![], now, now));
        let r = snapshot_for_credential(&cred).unwrap();
        assert_eq!(r.local_delta_neurons, 500.0);
        assert_eq!(r.estimated_used_today, 5_500.0);
        // Analytics fully catches up and external usage appears:
        // anchor 6,200 > old estimate; delta drops to zero, estimate
        // follows upstream, never below it.
        install(build_reading("cloudflare-workers-ai", "c1", "cf", &cred, None, 6_200.0, vec![], vec![], now, now));
        let r = snapshot_for_credential(&cred).unwrap();
        assert_eq!(r.local_delta_neurons, 0.0);
        assert_eq!(r.estimated_used_today, 6_200.0);
        assert_eq!(r.estimated_remaining_today, 3_800.0);
    }

    #[test]
    fn anchor_persists_and_reloads_same_day() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let now = crate::usage_probe::now_ms();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        init(&dir);
        let key = format!("persist-key-{now}");
        let cred = crate::usage_probe::credential_id(&key);
        install(build_reading(
            "cloudflare-workers-ai", "c1", "cf", &cred, None, 2_000.0, vec![],
            vec![priced("@cf/m", 1_000.0, 1_000.0)], now, now,
        ));
        record_local_usage(&key, "@cf/m", 0, 0, 0, 250.0, now);
        save_anchors(true);
        let text = std::fs::read_to_string(dir.join("upstream-quota-anchors.json")).unwrap();
        assert!(!text.contains(&key), "anchor file must not contain the secret");
        let loaded: BTreeMap<String, Anchor> = serde_json::from_str(&text).unwrap();
        let a = &loaded[&cred];
        assert_eq!(a.anchor_used, 2_000.0);
        assert_eq!(a.local_delta_neurons, 250.0);
        assert_eq!(a.estimated_remaining(), 7_750.0);
    }

    #[test]
    fn account_id_from_ai_run_accounts_root_and_gateway_shapes() {
        // ai/run shape (model path after the account segment).
        assert_eq!(
            account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/deadbeef/ai/run/@cf/meta/llama")).as_deref(),
            Some("deadbeef")
        );
        // Accounts root, with trailing slash and query.
        assert_eq!(
            account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/deadbeef")).as_deref(),
            Some("deadbeef")
        );
        assert_eq!(
            account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/deadbeef/?x=1")).as_deref(),
            Some("deadbeef")
        );
        // AI Gateway host carries the account id after /v1/.
        assert_eq!(
            account_id_of(None, Some("https://gateway.ai.cloudflare.com/v1/deadbeef/my-gateway/workers-ai/@cf/meta/llama")).as_deref(),
            Some("deadbeef")
        );
        // A URL pasted into the explicit field still yields the id.
        assert_eq!(
            account_id_of(Some("https://api.cloudflare.com/client/v4/accounts/deadbeef/ai/run"), None).as_deref(),
            Some("deadbeef")
        );
        // Placeholders / missing-id shapes are no id at all, and a
        // placeholder explicit value falls through to the base URL.
        assert_eq!(account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/ai/v1")), None);
        assert_eq!(account_id_of(None, Some("https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1")), None);
        assert_eq!(
            account_id_of(Some("<account-id>"), Some("https://api.cloudflare.com/client/v4/accounts/deadbeef/ai/v1")).as_deref(),
            Some("deadbeef")
        );
    }

    #[test]
    fn error_classification_names_permission_and_account() {
        assert_eq!(classify_cf_error("no Cloudflare account id"), CfErrorKind::MissingAccountId);
        let missing = actionable_cf_error("no Cloudflare account id", None);
        assert!(missing.contains("accountId"), "{missing}");
        assert!(missing.contains("Account Analytics Read"), "{missing}");
        assert_eq!(actionable_cf_error(&missing, None), missing, "idempotent");

        let raw = "cloudflare analytics refused (token needs Account Analytics Read): not authorized";
        assert_eq!(classify_cf_error(raw), CfErrorKind::AnalyticsPermission);
        let refused = actionable_cf_error(raw, Some("deadbeefcafe"));
        assert!(refused.contains("missing the Account Analytics Read permission"), "{refused}");
        assert!(refused.contains("…cafe"), "masked account named: {refused}");
        assert!(refused.contains("not authorized"), "detail preserved: {refused}");
        assert!(!refused.contains("token needs Account Analytics Read):"), "no nested prefix: {refused}");
        assert_eq!(actionable_cf_error(&refused, Some("deadbeefcafe")), refused, "idempotent");

        assert_eq!(
            classify_cf_error("cloudflare returned HTTP 403: forbidden"),
            CfErrorKind::AnalyticsPermission
        );
        let pricing = "model pricing refused — the token may need Workers AI Read (cloudflare returned HTTP 403: x)";
        assert_eq!(classify_cf_error(pricing), CfErrorKind::Pricing);
        assert!(actionable_cf_error(pricing, Some("deadbeefcafe")).contains("Workers AI Read"));

        assert_eq!(classify_cf_error("request failed: timeout"), CfErrorKind::Other);
        let other = actionable_cf_error("request failed: timeout", Some("deadbeefcafe"));
        assert!(other.contains("Could not read Cloudflare daily neurons for account …cafe"), "{other}");
    }

    #[test]
    fn pricing_failure_keeps_previous_prices_and_the_reading() {
        let now = 1_797_591_600_000u128;
        let prev = vec![priced("@cf/old", 1_000.0, 2_000.0)];
        // Fetch failed: previous table and its timestamp survive, so
        // the next refresh retries instead of caching the failure.
        let (prices, prices_at, note) = resolve_prices(
            Some((prev.clone(), 123)),
            vec![],
            Some("model pricing refused".into()),
            now,
        );
        assert_eq!(prices.len(), 1);
        assert_eq!(prices[0].model, "@cf/old");
        assert_eq!(prices_at, 123);
        assert!(note.unwrap().contains("previously fetched prices"));
        // The analytics reading built on those prices is intact.
        let reading = build_reading(
            "cloudflare-workers-ai", "c1", "cf", "fp", Some("deadbeefcafe"),
            4_000.0, vec![], prices, prices_at, now,
        );
        assert_eq!(reading.used_today, 4_000.0);
        assert_eq!(reading.remaining_today, 6_000.0);
        assert_eq!(reading.model_prices.len(), 1);
        assert!(reading.error.is_empty());
        assert!(reading.fresh(now));

        // Fresh fetch wins; empty fetch keeps previous; partial fetch
        // with no previous is used but not timestamped as complete.
        let (prices, prices_at, note) =
            resolve_prices(Some((prev.clone(), 123)), vec![priced("@cf/new", 1.0, 1.0)], None, now);
        assert_eq!(prices[0].model, "@cf/new");
        assert_eq!(prices_at, now);
        assert!(note.is_none());
        let (prices, prices_at, _) = resolve_prices(Some((prev, 123)), vec![], None, now);
        assert_eq!(prices[0].model, "@cf/old");
        assert_eq!(prices_at, 123);
        let (prices, prices_at, note) = resolve_prices(
            None,
            vec![priced("@cf/partial", 1.0, 1.0)],
            Some("page 2 failed".into()),
            now,
        );
        assert_eq!(prices.len(), 1);
        assert_eq!(prices_at, 0);
        assert!(note.unwrap().contains("incomplete"));
        let (prices, prices_at, _) =
            resolve_prices(None, vec![], Some("refused".into()), now);
        assert!(prices.is_empty());
        assert_eq!(prices_at, 0);
    }

    #[test]
    fn local_fallback_math_and_reading_never_fakes_upstream() {
        assert_eq!(local_fallback_estimate(2_500.0), Some((2_500.0, 7_500.0, 0.75)));
        assert_eq!(local_fallback_estimate(12_000.0), Some((12_000.0, 0.0, 0.0)));
        assert_eq!(local_fallback_estimate(0.0), None);
        assert_eq!(local_fallback_estimate(-5.0), None);
        assert_eq!(local_fallback_estimate(f64::NAN), None);

        let now = 1_797_591_600_000u128;
        let anchor = Anchor {
            credential: "fp".into(),
            provider: "cloudflare-workers-ai".into(),
            connection_id: "c1".into(),
            connection_name: "cf".into(),
            account_id_masked: Some("…cafe".into()),
            day: utc_date_string(now),
            local_delta_neurons: 2_500.0,
            local_per_model: BTreeMap::from([("@cf/m".to_string(), 2_500.0)]),
            prices: vec![priced("@cf/m", 1_000.0, 1_000.0)],
            local_only: true,
            local_since_ms: now,
            ..Default::default()
        };
        let error = actionable_cf_error(
            "cloudflare analytics refused (token needs Account Analytics Read): not authorized",
            Some("deadbeefcafe"),
        );
        let r = local_fallback_reading(&anchor, error.clone(), now);
        assert!(r.local_only);
        assert_eq!(r.estimated_used_today, 2_500.0);
        assert_eq!(r.estimated_remaining_today, 7_500.0);
        assert_eq!(r.estimated_headroom, 0.75);
        // Upstream was never read: those fields stay zero.
        assert_eq!(r.used_today, 0.0);
        assert_eq!(r.upstream_used_today, 0.0);
        assert_eq!(r.upstream_remaining_today, 0.0);
        assert_eq!(r.anchor_fetched_at_ms, 0);
        assert_eq!(r.error, error);
        assert!(r.note.contains("Estimated from this gateway's recorded burn"), "{}", r.note);
        assert!(r.note.contains(&error), "error preserved in note: {}", r.note);
        assert_eq!(r.per_model_local_delta.len(), 1);
        assert!(r.estimated_fresh(now));
        assert!(!r.fresh(now), "errored reading is not a fresh upstream reading");

        // No recorded burn: no number, not a fake full allocation.
        let empty = Anchor { local_delta_neurons: 0.0, ..anchor.clone() };
        let r = local_fallback_reading(&empty, error, now);
        assert_eq!(r.estimated_remaining_today, 0.0);
        assert!(!r.estimated_fresh(now));
    }

    #[test]
    fn local_only_anchor_seeds_records_and_reconciles() {
        let now = crate::usage_probe::now_ms();
        let key = format!("local-only-key-{now}");
        let cred = crate::usage_probe::credential_id(&key);
        let error = actionable_cf_error(
            "cloudflare analytics refused (token needs Account Analytics Read): not authorized",
            Some("deadbeefcafe"),
        );
        // Analytics refused, pricing learned: seed the local anchor.
        install_refresh_error(
            &cred, "cloudflare-workers-ai", "c-local", "cf local",
            Some("deadbeefcafe"), error.clone(),
            Some((vec![priced("@cf/m", 1_000.0, 1_000.0)], now)), now,
        );
        let r = snapshot_for_credential(&cred).unwrap();
        assert!(r.local_only);
        assert_eq!(r.account_id_masked.as_deref(), Some("…cafe"));
        assert_eq!(r.estimated_remaining_today, 0.0, "no burn yet, no number");
        assert!(!r.estimated_fresh(now));
        assert!(r.error.contains("Account Analytics Read"), "{}", r.error);

        // Burn accumulates: reported neurons, then token x seeded price
        // (100k input x 1,000/M = 100 neurons).
        record_local_usage(&key, "@cf/m", 0, 0, 0, 2_500.0, now);
        record_local_usage(&key, "@cf/m", 100_000, 0, 0, 0.0, now);
        let r = snapshot_for_credential(&cred).unwrap();
        assert_eq!(r.local_delta_neurons, 2_600.0);
        assert_eq!(r.estimated_used_today, 2_600.0);
        assert_eq!(r.estimated_remaining_today, 7_400.0);
        assert_eq!(r.upstream_used_today, 0.0);
        assert!(r.estimated_fresh(now));
        assert!(r.note.contains("Estimated from this gateway"), "{}", r.note);
        assert!(r.note.contains("Account Analytics Read"), "{}", r.note);

        // Analytics recovers (2,000 visible): kept delta is only the
        // part analytics has not caught up with, prices survive an
        // empty table on the reading, and the estimate is unchanged.
        install(build_reading(
            "cloudflare-workers-ai", "c-local", "cf local", &cred,
            Some("deadbeefcafe"), 2_000.0, vec![], vec![], 0, now,
        ));
        let r = snapshot_for_credential(&cred).unwrap();
        assert!(!r.local_only);
        assert!(r.error.is_empty());
        assert_eq!(r.local_delta_neurons, 600.0);
        assert_eq!(r.estimated_remaining_today, 7_400.0);
        assert_eq!(r.model_prices.len(), 1, "seeded prices not wiped");
    }

    #[test]
    fn rollover_local_anchor_resets_day_keeps_prices() {
        let day1 = 1_797_591_600_000u128; // 2026-12-18T11:00:00Z
        let day2 = day1 + 86_400_000;
        let mut anchor = Anchor {
            day: utc_date_string(day1),
            local_delta_neurons: 500.0,
            local_delta_requests: 3,
            prices: vec![priced("@cf/m", 1_000.0, 1_000.0)],
            local_only: true,
            local_since_ms: day1,
            ..Default::default()
        };
        assert!(rollover_local_anchor(&mut anchor, day2));
        assert_eq!(anchor.day, "2026-12-19");
        assert_eq!(anchor.local_delta_neurons, 0.0);
        assert_eq!(anchor.local_delta_requests, 0);
        assert_eq!(anchor.prices.len(), 1);
        assert_eq!(anchor.local_since_ms, day2);
        // Upstream anchors do not roll over on their own.
        let mut upstream = Anchor { day: utc_date_string(day1), ..Default::default() };
        assert!(!rollover_local_anchor(&mut upstream, day2));
        assert_eq!(upstream.day, "2026-12-18");
    }

    #[test]
    fn corrupt_anchor_file_is_quarantined_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream-quota-anchors.json");
        std::fs::write(&path, "{nope").unwrap();
        assert!(load_anchor_file(&path).is_none());
        assert!(!path.exists(), "corrupt file must move aside");
        assert!(std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains("corrupt")));
        // Missing file is a plain first run, no quarantine noise.
        assert!(load_anchor_file(&path).is_none());
    }
}
