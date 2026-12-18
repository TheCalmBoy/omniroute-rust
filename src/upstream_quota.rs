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
//! Secrets: the token is used as a bearer header and never logged,
//! stored in a reading, or returned. Readings key on the credential
//! fingerprint ([`crate::usage_probe::credential_id`]).

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};

pub const CF_FREE_NEURONS_PER_DAY: f64 = 10_000.0;
/// $0.011 per 1,000 neurons.
pub const CF_USD_PER_NEURON: f64 = 0.000_011;
/// A reading older than this is stale for selection (still shown, marked).
pub const FRESH_MS: u128 = 30 * 60_000;
/// Model pricing changes rarely; cache it far longer than usage.
pub const PRICE_TTL_MS: u128 = 6 * 3_600_000;
/// Assumed shape of one "typical request" for remaining-request estimates.
pub const EST_INPUT_TOKENS: f64 = 1_000.0;
pub const EST_OUTPUT_TOKENS: f64 = 500.0;

#[derive(Debug, Clone, Default, Serialize)]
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

    /// Whole typical requests the remaining neurons could still buy.
    pub fn est_requests_remaining(&self, remaining_neurons: f64) -> Option<u64> {
        let per = self.est_neurons_per_request.filter(|p| *p > 0.0)?;
        Some((remaining_neurons.max(0.0) / per).floor() as u64)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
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
    pub used_today: f64,
    pub remaining_today: f64,
    /// 0..=1 of the daily allocation still unused (clamped).
    pub headroom: f64,
    pub resets_at_ms: u128,
    pub fetched_at_ms: u128,
    pub prices_fetched_at_ms: u128,
    pub stale: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub per_model_usage: Vec<ModelUsage>,
    pub model_prices: Vec<ModelPrice>,
    /// Analytics lag warning / plan caveat for the dashboard to show.
    pub note: String,
}

impl QuotaReading {
    pub fn fresh(&self, now: u128) -> bool {
        self.error.is_empty()
            && self.fetched_at_ms > 0
            && now.saturating_sub(self.fetched_at_ms) <= FRESH_MS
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
    let p = provider.to_ascii_lowercase();
    let by_id = matches!(
        p.as_str(),
        "cloudflare" | "cloudflare-workers-ai" | "workers-ai" | "cf-workers-ai"
    ) || p.contains("cloudflare");
    let by_host = base_url
        .map(|b| b.to_ascii_lowercase().contains("api.cloudflare.com"))
        .unwrap_or(false);
    (by_id || by_host).then(|| &fetchers()[0])
}

/// Account id from an explicit field, else from a base URL shaped
/// `https://api.cloudflare.com/client/v4/accounts/{id}/ai/v1`.
pub fn account_id_of(explicit: Option<&str>, base_url: Option<&str>) -> Option<String> {
    if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    let base = base_url?;
    let after = base.split("/accounts/").nth(1)?;
    let id = after.split('/').next()?.trim();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .then(|| id.to_string())
}

pub fn mask_account_id(id: &str) -> String {
    let tail: String = id.chars().rev().take(4).collect::<String>().chars().rev().collect();
    format!("…{tail}")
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
        headroom: (remaining / CF_FREE_NEURONS_PER_DAY).clamp(0.0, 1.0),
        resets_at_ms: next_utc_midnight_ms(now),
        fetched_at_ms: now,
        prices_fetched_at_ms,
        stale: false,
        error: String::new(),
        per_model_usage,
        model_prices,
        note: "Cloudflare analytics lag real usage by hours; used_today is a floor. \
               Free allocation is 10,000 neurons/day resetting 00:00 UTC; Workers Paid \
               bills overage instead of stopping."
            .into(),
    }
}

// --- Cache (fail-soft: an error keeps the last good reading, marked) ---

fn cache() -> &'static RwLock<BTreeMap<String, Arc<QuotaReading>>> {
    static CACHE: OnceLock<RwLock<BTreeMap<String, Arc<QuotaReading>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub fn install(reading: QuotaReading) {
    cache()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(reading.credential.clone(), Arc::new(reading));
}

pub fn snapshot_all() -> Vec<Arc<QuotaReading>> {
    cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect()
}

pub fn snapshot_for_credential(credential: &str) -> Option<Arc<QuotaReading>> {
    cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .cloned()
}

/// Selection signal: fresh upstream headroom for this credential, if any.
/// Callers take `min(local_headroom, this)` — upstream can only lower
/// headroom, never raise it past user limits or learned cooldowns.
pub fn headroom_for_key(api_key: Option<&str>, now: u128) -> Option<f64> {
    let key = api_key.filter(|k| !k.trim().is_empty())?;
    let reading = snapshot_for_credential(&crate::usage_probe::credential_id(key))?;
    reading.fresh(now).then_some(reading.headroom)
}

/// Record a failed refresh without losing the last good numbers.
pub fn install_error(credential: &str, provider: &str, connection_id: &str, name: &str, error: String, now: u128) {
    let mut guard = cache().write().unwrap_or_else(|e| e.into_inner());
    match guard.get(credential) {
        Some(prev) if prev.error.is_empty() => {
            let mut stale = (**prev).clone();
            stale.stale = true;
            stale.error = error;
            guard.insert(credential.to_string(), Arc::new(stale));
        }
        _ => {
            guard.insert(
                credential.to_string(),
                Arc::new(QuotaReading {
                    fetcher: "cloudflare-workers-ai".into(),
                    provider: provider.into(),
                    connection_id: connection_id.into(),
                    connection_name: name.into(),
                    credential: credential.into(),
                    unit: "neurons".into(),
                    allocation_per_day: CF_FREE_NEURONS_PER_DAY,
                    fetched_at_ms: now,
                    stale: true,
                    error,
                    ..Default::default()
                }),
            );
        }
    }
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
}

fn targets(state: &crate::state::AppState) -> Vec<Target> {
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
) -> Result<Value, String> {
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
            reqwest::Client::builder()
                .redirect(crate::upstream::executor::same_origin_redirect_policy())
                .connect_timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|e| format!("http client: {e}"))?,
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

async fn fetch_one(state: &crate::state::AppState, target: &Target, now: u128) -> Result<QuotaReading, String> {
    let account_id = target.account_id.clone().ok_or_else(|| {
        "no Cloudflare account id: set the connection accountId or use a base URL like \
         https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1"
            .to_string()
    })?;
    let query = json!({
        "query": "query($accountTag:String!,$date:String!){viewer{accounts(filter:{accountTag:$accountTag}){aiInferenceAdaptiveGroups(limit:1000,filter:{date:$date}){sum{totalNeurons} dimensions{modelId}}}}}",
        "variables": {"accountTag": account_id, "date": utc_date_string(now)},
    });
    let analytics = call(
        state,
        target,
        reqwest::Method::POST,
        "https://api.cloudflare.com/client/v4/graphql",
        Some(query),
    )
    .await?;
    let (used, per_model) = parse_cf_analytics(&analytics)?;

    // Pricing: reuse the cached table inside its TTL.
    let prev = snapshot_for_credential(&target.credential);
    let (prices, prices_at) = match prev.as_ref().filter(|p| {
        !p.model_prices.is_empty() && now.saturating_sub(p.prices_fetched_at_ms) <= PRICE_TTL_MS
    }) {
        Some(p) => (p.model_prices.clone(), p.prices_fetched_at_ms),
        None => {
            let mut all = Vec::new();
            for page in 1..=10u32 {
                let url = format!(
                    "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/models/search?per_page=100&page={page}"
                );
                let body = call(state, target, reqwest::Method::GET, &url, None).await?;
                let batch = parse_cf_model_prices(&body)?;
                let n = batch.len();
                all.extend(batch);
                if n < 100 {
                    break;
                }
            }
            all.sort_by(|a, b| a.model.cmp(&b.model));
            all.dedup_by(|a, b| a.model == b.model);
            (all, now)
        }
    };

    Ok(build_reading(
        &target.provider,
        &target.connection_id,
        &target.name,
        &target.credential,
        Some(&account_id),
        used,
        per_model,
        prices,
        prices_at,
        now,
    ))
}

/// Refresh every covered connection (deduplicated by credential).
/// Returns how many readings were updated (success or recorded error).
pub async fn refresh_all(state: &crate::state::AppState) -> usize {
    let now = crate::usage_probe::now_ms();
    let mut updated = 0;
    for target in targets(state) {
        match fetch_one(state, &target, now).await {
            Ok(reading) => {
                tracing::info!(
                    provider = %target.provider,
                    credential = %target.credential,
                    used_today = reading.used_today,
                    remaining_today = reading.remaining_today,
                    "upstream quota: cloudflare neurons"
                );
                install(reading);
            }
            Err(error) => {
                tracing::debug!(provider = %target.provider, credential = %target.credential, %error, "upstream quota refresh failed");
                install_error(&target.credential, &target.provider, &target.connection_id, &target.name, error, now);
            }
        }
        updated += 1;
    }
    updated
}

pub fn spawn_background(state: Arc<crate::state::AppState>, ttl_seconds: u64) {
    tokio::spawn(async move {
        let ttl = ttl_seconds.max(300);
        loop {
            refresh_all(&state).await;
            tokio::time::sleep(std::time::Duration::from_secs(ttl)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_by_provider_id_and_host() {
        assert!(fetcher_for("cloudflare-workers-ai", None).is_some());
        assert!(fetcher_for("openai-compatible-cf", Some("https://api.cloudflare.com/client/v4/accounts/x/ai/v1")).is_some());
        assert!(fetcher_for("openai", Some("https://api.openai.com/v1")).is_none());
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
    }
}
