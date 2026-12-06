//! Which providers can report real upstream usage, and how to ask them.
//!
//! Two shapes exist in the wild and both must be supported:
//!
//!  * **windowed** — the subscription reports rolling/weekly/monthly windows as
//!    a percentage used (OpenCode). Routing can gate on an exhausted window.
//!  * **balance** — a prepaid account reports money left (`total_credits -
//!    total_usage`, `/user/balance`). There is no reset time; the account simply
//!    stops working when it hits zero.
//!
//! A provider's *credential* is the unit that carries the subscription: two
//! provider ids registered with the same key share one quota, so readings are
//! stored and presented per credential rather than per provider id.
//!
//! Adding a provider is one [`UsageProbe`] implementation plus an entry in
//! [`probes`] — the dashboard picks it up automatically.

use std::sync::{Arc, OnceLock, RwLock};

/// How long a reading stays fresh.
pub const FRESH_MS: u128 = 900_000;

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

/// Last known usage of one credential, plus where it came from.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Usage {
    pub provider: String,
    pub url: String,
    pub fetched_at_ms: u128,
    pub error: String,
    /// Prepaid balance reported by providers that work this way (OpenRouter,
    /// DeepSeek, Moonshot, SiliconFlow, StepFun). `None` for windowed
    /// subscriptions.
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

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Readings per *credential*, keyed by [`credential_id`].
///
/// A subscription belongs to a key, not to a provider id: the same key
/// registered under two provider names reports one quota, so the dashboard
/// groups by this id and one upstream request per key is enough.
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
    per_credential()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(credential.to_string(), Arc::new(usage));
}

/// Every credential reading taken so far, in stable key order.
pub fn snapshot_all() -> std::collections::BTreeMap<String, Arc<Usage>> {
    per_credential()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// The reading for one credential, if any.
pub fn snapshot_for(credential: &str) -> Option<Arc<Usage>> {
    per_credential()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(credential)
        .cloned()
}

/// Forget every reading (tests, re-keying).
pub fn clear() {
    per_credential()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn parse_window(value: &serde_json::Value) -> Option<Window> {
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
        .unwrap_or(0.0)
        .clamp(0.0, 100.0);
    let resets_at_ms = object
        .get("resetsAt")
        .or_else(|| object.get("resets_at"))
        .and_then(|v| v.as_str())
        .and_then(parse_iso_ms);
    Some(Window { status, used_percent, resets_at_ms })
}

/// Parse the `usage` envelope; `None` when the payload carries no window at all.
pub fn parse_usage(provider: &str, url: &str, body: &serde_json::Value) -> Option<Usage> {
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
        balance: None,
        currency: None,
        rolling,
        weekly,
        monthly,
    })
}

/// Parse a balance-style payload into a [`Usage`].
///
/// Vendors disagree on both the shape and the field names, so this accepts the
/// documented spellings rather than one exact path:
///
///  * OpenRouter `{"data":{"total_credits":10,"total_usage":9.57}}` → difference
///  * DeepSeek  `{"balance_infos":[{"total_balance":"12.34","currency":"CNY"}]}`
///  * Moonshot  `{"data":{"available_balance":12.34}}`
///  * SiliconFlow `{"data":{"balance":"12.34"}}`
///
/// A payload that yields no number returns `None`, so an unexpected vendor page
/// (an HTML error, a schema change) surfaces as "not fetched" instead of `0`.
pub fn parse_balance(provider: &str, url: &str, body: &serde_json::Value) -> Option<Usage> {
    use serde_json::Value;
    let num = |v: Option<&Value>| -> Option<f64> {
        match v? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    };
    let data = body.get("data").unwrap_or(body);

    let direct = num(data.get("balance"))
        .or_else(|| num(data.get("available_balance")))
        .or_else(|| num(data.get("total_balance")))
        .or_else(|| num(body.get("balance")))
        .or_else(|| {
            body.get("balance_infos")
                .and_then(|b| b.as_array())
                .and_then(|a| a.iter().find_map(|e| num(e.get("total_balance"))))
        });

    // Grant minus spend (OpenRouter).
    let granted = num(data.get("total_credits"));
    let spent = num(data.get("total_usage"));
    let from_grant = match (granted, spent) {
        (Some(g), Some(s)) => Some(g - s),
        _ => None,
    };

    let balance = direct.or(from_grant)?;
    let currency = body
        .get("balance_infos")
        .and_then(|b| b.as_array())
        .and_then(|a| a.first())
        .and_then(|e| e.get("currency"))
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .or_else(|| data.get("currency").and_then(|c| c.as_str()).map(str::to_string))
        .or_else(|| (granted.is_some() || spent.is_some()).then(|| "USD".to_string()));

    Some(Usage {
        provider: provider.to_string(),
        url: url.to_string(),
        fetched_at_ms: now_ms(),
        error: String::new(),
        balance: Some(balance),
        currency,
        rolling: None,
        weekly: None,
        monthly: None,
    })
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
    // days from civil (Howard Hinnant's algorithm)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u128::try_from(secs).ok().map(|s| s.saturating_mul(1000))
}

/// How an upstream reports usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageShape {
    /// Rolling/weekly/monthly windows, as a percentage already used.
    Windowed,
    /// A prepaid balance: money left, or money spent out of a grant.
    Balance,
}

impl UsageShape {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Windowed => "windowed",
            Self::Balance => "balance",
        }
    }
}

/// One family of providers that share a usage endpoint.
pub trait UsageProbe: Send + Sync {
    /// Stable id used as the grouping key in the dashboard response.
    fn id(&self) -> &'static str;

    /// Does this probe cover `provider`?
    fn supports(&self, provider: &str) -> bool;

    /// What kind of numbers this endpoint returns.
    fn shape(&self) -> UsageShape;

    /// URL to GET, given the provider's resolved base URL.
    fn usage_url(&self, base: &str) -> String;

    /// Fetch and decode this probe's payload.
    ///
    /// Default: GET `usage_url` with a bearer token and dispatch on `shape()`.
    /// A vendor with a non-JSON or differently-framed response overrides this.
    fn fetch<'a>(
        &'a self,
        client: &'a reqwest::Client,
        provider: &'a str,
        base: &'a str,
        key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Usage, String>> + Send + 'a>> {
        Box::pin(async move {
            let url = self.usage_url(base);
            let response = client
                .get(&url)
                .header("authorization", format!("Bearer {key}"))
                .header("accept", "application/json")
                .header("user-agent", "omniroute-rust")
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            let status = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            if !(200..300).contains(&status) {
                return Err(format!(
                    "usage endpoint returned HTTP {status}: {}",
                    text.chars().take(200).collect::<String>()
                ));
            }
            let body: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("invalid JSON: {e}"))?;
            match self.shape() {
                UsageShape::Windowed => parse_usage(provider, &url, &body)
                    .ok_or_else(|| "usage payload carried no window".to_string()),
                UsageShape::Balance => self
                    .parse_balance(provider, &url, &body)
                    .ok_or_else(|| "payload carried no balance".to_string()),
            }
        })
    }

    /// The currency a balance must be reported in, when the endpoint does not
    /// say (`None` = take it from the payload).
    ///
    /// StepFun's accounts API returns no currency field, so the platform host
    /// decides. Every other balance probe gets it from the payload.
    fn balance_currency(&self, _url: &str) -> Option<String> {
        None
    }

    /// Parse a balance payload. Probes whose endpoint needs its own parser
    /// (StepFun's account envelope) override this; the default is the shared
    /// multi-vendor balance parser, stamped with [`Self::balance_currency`].
    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<Usage> {
        crate::usage_probe::parse_balance(provider, url, body).map(|mut usage| {
            if let Some(currency) = self.balance_currency(url) {
                usage.currency = Some(currency);
            }
            usage
        })
    }
}

/// The OpenCode subscription tiers.
///
/// `opencode`, `opencode-zen` and `opencode-go` all authenticate against the
/// same account pool and answer from `/usage` on the Go base. Live-checked
/// 2026-10-27: a Zen key returns the same payload shape as a Go key, and two
/// connections holding the same key report identical numbers — which is exactly
/// why the dashboard merges them.
pub struct OpencodeProbe;

impl UsageProbe for OpencodeProbe {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn supports(&self, provider: &str) -> bool {
        matches!(provider, "opencode" | "opencode-zen" | "opencode-go")
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Windowed
    }

    fn usage_url(&self, base: &str) -> String {
        format!("{}/usage", base.trim_end_matches('/'))
    }
}

/// OpenRouter: prepaid credits.
///
/// Live-checked 2026-10-27 — `{"data":{"total_credits":10,"total_usage":9.57}}`,
/// so the balance is the difference. The host is fixed rather than derived from
/// the chat base (`/api/v1` vs `/api/v1/chat/completions`).
pub struct OpenRouterProbe;

impl UsageProbe for OpenRouterProbe {
    fn id(&self) -> &'static str {
        "openrouter"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "openrouter"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://openrouter.ai/api/v1/credits".to_string()
    }
}

/// DeepSeek: prepaid balance.
///
/// `GET /user/balance` answers 401 without a key (endpoint exists) and returns
/// `{"balance_infos":[{"total_balance":"12.34","currency":"CNY"}]}`.
pub struct DeepSeekProbe;

impl UsageProbe for DeepSeekProbe {
    fn id(&self) -> &'static str {
        "deepseek"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "deepseek"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.deepseek.com/user/balance".to_string()
    }
}

/// Moonshot / Kimi: `{"data":{"available_balance":12.34,...}}`.
pub struct MoonshotProbe;

impl UsageProbe for MoonshotProbe {
    fn id(&self) -> &'static str {
        "moonshot"
    }

    fn supports(&self, provider: &str) -> bool {
        matches!(provider, "moonshot" | "moonshot-cn" | "kimi")
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.moonshot.cn/v1/users/me/balance".to_string()
    }
}

/// SiliconFlow: `{"data":{"balance":"12.34","totalBalance":"..."}}`.
pub struct SiliconFlowProbe;

impl UsageProbe for SiliconFlowProbe {
    fn id(&self) -> &'static str {
        "siliconflow"
    }

    fn supports(&self, provider: &str) -> bool {
        matches!(provider, "siliconflow" | "siliconflow-cn")
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.siliconflow.cn/v1/user/info".to_string()
    }
}

/// StepFun: prepaid account balance.
///
/// `GET {base}/v1/accounts` answers
/// `{"object":"account","type":"prepaid","balance":5.0,"total_cash_balance":0.0,
/// "total_voucher_balance":5.0}` — no currency field, so the platform host
/// decides: international keys (`api.stepfun.ai`) are USD, China-platform keys
/// CNY.
pub struct StepFunProbe;

/// `USD` for the international host, `CNY` for the China platform (the
/// accounts API itself carries no currency).
fn infer_currency(url: &str) -> &'static str {
    let is_international = host_of(url) == Some("api.stepfun.ai");
    if is_international {
        "USD"
    } else {
        "CNY"
    }
}

/// Hostname of an absolute URL (everything between the scheme and the first
/// path separator, port or `?`), without `std`'s URL crate.
fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let rest = rest.split_once('@').map_or(rest, |(_userinfo, host)| host);
    let end = rest
        .find(['/', ':', '?', '#'])
        .unwrap_or(rest.len());
    let host = &rest[..end];
    (!host.is_empty()).then_some(host)
}

impl StepFunProbe {
    /// Parse an account payload. `None` when it is not an account response
    /// with a numeric (or numeric-string) balance — an unexpected vendor page
    /// must surface as "not fetched" rather than a zero balance.
    fn parse_account(body: &serde_json::Value, url: &str) -> Option<Usage> {
        use serde_json::Value;

        let object = body.as_object()?;
        if object.get("object").and_then(Value::as_str) != Some("account") {
            return None;
        }
        let balance = match object.get("balance")? {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse::<f64>().ok(),
            _ => None,
        }?;
        Some(Usage {
            provider: "stepfun".to_string(),
            url: url.to_string(),
            fetched_at_ms: now_ms(),
            error: String::new(),
            balance: Some(balance),
            currency: Some(infer_currency(url).to_string()),
            rolling: None,
            weekly: None,
            monthly: None,
        })
    }
}

impl UsageProbe for StepFunProbe {
    fn id(&self) -> &'static str {
        "stepfun"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "stepfun"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    /// The chat base may arrive as `.../v1`, `.../v1/chat/completions`, a bare
    /// host, or with a trailing slash; all resolve to `{base}/v1/accounts`.
    fn usage_url(&self, base: &str) -> String {
        let base = base.trim();
        let base = base.strip_suffix('/').unwrap_or(base);
        let base = base.strip_suffix("/chat/completions").unwrap_or(base);
        if base.ends_with("/v1") {
            format!("{base}/accounts")
        } else {
            format!("{base}/v1/accounts")
        }
    }

    fn balance_currency(&self, url: &str) -> Option<String> {
        Some(infer_currency(url).to_string())
    }

    fn parse_balance(&self, _provider: &str, url: &str, body: &serde_json::Value) -> Option<Usage> {
        Self::parse_account(body, url)
    }
}

/// Every probe the gateway knows about.
///
/// Order matters only for grouping; [`probes_do_not_overlap`] keeps each
/// provider matching exactly one.
pub fn probes() -> &'static [&'static dyn UsageProbe] {
    static PROBES: &[&dyn UsageProbe] = &[
        &OpencodeProbe,
        &OpenRouterProbe,
        &DeepSeekProbe,
        &MoonshotProbe,
        &SiliconFlowProbe,
        &StepFunProbe,
    ];
    PROBES
}

/// The probe covering `provider`, if any.
pub fn probe_for(provider: &str) -> Option<&'static dyn UsageProbe> {
    probes().iter().copied().find(|p| p.supports(provider))
}

/// Refresh every connected credential's reading through its probe.
///
/// Deduplicated by key: a subscription registered under several provider ids is
/// one quota and is fetched once. Returns how many readings were taken.
pub async fn refresh_credentials(state: &crate::state::AppState, client: &reqwest::Client) -> usize {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut updated = 0usize;
    for conn in state.provider_connections.all_unmasked() {
        if !conn.enabled {
            continue;
        }
        let Some(probe) = probe_for(&conn.provider) else {
            continue;
        };
        let Some(key) = conn.api_key.clone().filter(|k| !k.trim().is_empty()) else {
            continue;
        };
        let credential = credential_id(&key);
        if !seen.insert(credential.clone()) {
            continue;
        }
        let base = conn
            .base_url
            .clone()
            .filter(|b| !b.trim().is_empty())
            .or_else(|| state.base_url_for(&state.registry, &conn.provider))
            .unwrap_or_default();
        let usage = match probe.fetch(client, &conn.provider, &base, &key).await {
            Ok(usage) => usage,
            Err(error) => Usage {
                provider: conn.provider.clone(),
                url: probe.usage_url(&base),
                fetched_at_ms: now_ms(),
                error,
                ..Default::default()
            },
        };
        if usage.error.is_empty() {
            tracing::info!(
                provider = %conn.provider,
                balance = ?usage.balance,
                rolling = ?usage.rolling.as_ref().map(|w| w.used_percent),
                weekly = ?usage.weekly.as_ref().map(|w| w.used_percent),
                monthly = ?usage.monthly.as_ref().map(|w| w.used_percent),
                "usage probe: reading stored"
            );
        } else {
            tracing::debug!(
                provider = %conn.provider,
                error = %usage.error,
                "usage probe: reading failed"
            );
        }
        install_for(&credential, usage);
        updated += 1;
    }
    updated
}

/// Stable, non-reversible id for a credential.
///
/// Readings are keyed by this instead of the raw key: the dashboard needs to
/// know *which connections share a quota*, not what the secret is, and a
/// fingerprint cannot leak one.
pub fn credential_id(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    hasher.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_opencode_probe_covers_every_opencode_alias() {
        let probe = probe_for("opencode-go").expect("go tier");
        assert_eq!(probe.id(), "opencode");
        assert_eq!(probe.shape(), UsageShape::Windowed);
        for alias in ["opencode", "opencode-zen", "opencode-go"] {
            assert!(probe.supports(alias), "{alias} must be covered");
        }
    }

    /// Balance reporters must be distinguishable: the dashboard renders
    /// "12.34 USD" or "62% used" depending on this.
    #[test]
    fn balance_probes_are_marked_as_such() {
        for (provider, id) in [
            ("openrouter", "openrouter"),
            ("deepseek", "deepseek"),
            ("moonshot", "moonshot"),
            ("siliconflow", "siliconflow"),
        ] {
            let probe = probe_for(provider).unwrap_or_else(|| panic!("{provider} must have a probe"));
            assert_eq!(probe.id(), id);
            assert_eq!(probe.shape(), UsageShape::Balance, "{provider}");
        }
    }

    /// A provider whose usage we cannot read must not advertise a probe; the
    /// dashboard then falls back to manual values instead of inventing numbers.
    #[test]
    fn providers_without_an_endpoint_have_no_probe() {
        for provider in [
            "openai-compatible-local",
            "openai-compatible-dev-one-blog-top",
            "qwen-cloud-token-plan",
            "groq",
            "mistral",
        ] {
            assert!(probe_for(provider).is_none(), "{provider} must not advertise usage");
        }
    }

    /// Each provider resolves to exactly one probe, never two.
    #[test]
    fn probes_do_not_overlap() {
        for provider in [
            "opencode", "opencode-zen", "opencode-go", "openrouter", "deepseek",
            "moonshot", "moonshot-cn", "kimi", "siliconflow", "siliconflow-cn",
            "stepfun",
        ] {
            let hits = probes().iter().filter(|p| p.supports(provider)).count();
            assert_eq!(hits, 1, "{provider} must match exactly one probe, saw {hits}");
        }
    }

    /// StepFun reads a prepaid account balance (`GET {base}/v1/accounts`).
    #[test]
    fn stepfun_probe_is_a_balance_reporter() {
        let probe = probe_for("stepfun").expect("stepfun must have a probe");
        assert_eq!(probe.id(), "stepfun");
        assert_eq!(probe.shape(), UsageShape::Balance);
        // The registry stores the chat path as the base; the probe strips it.
        assert_eq!(
            probe.usage_url("https://api.stepfun.com/v1/chat/completions"),
            "https://api.stepfun.com/v1/accounts"
        );
    }

    /// The chat base (`.../v1`), the bare host, and a trailing slash all
    /// resolve to the same accounts endpoint.
    #[test]
    fn stepfun_accounts_url_accepts_every_base_form() {
        let cases = [
            ("https://api.stepfun.com/v1/chat/completions", "https://api.stepfun.com/v1/accounts"),
            ("https://api.stepfun.com/v1", "https://api.stepfun.com/v1/accounts"),
            ("https://api.stepfun.com/v1/", "https://api.stepfun.com/v1/accounts"),
            ("https://api.stepfun.ai", "https://api.stepfun.ai/v1/accounts"),
            ("https://api.stepfun.com", "https://api.stepfun.com/v1/accounts"),
        ];
        for (base, expected) in cases {
            let got = StepFunProbe.usage_url(base);
            assert_eq!(got, expected, "base {base}");
        }
    }

    /// The accounts API returns no currency, so it is inferred from the host:
    /// international (`api.stepfun.ai`) keys are USD, China-platform keys CNY.
    #[test]
    fn stepfun_currency_follows_the_platform_host() {
        assert_eq!(infer_currency("https://api.stepfun.ai/v1/accounts"), "USD");
        assert_eq!(infer_currency("https://api.stepfun.com/v1/accounts"), "CNY");
        assert_eq!(infer_currency("https://api.stepfun.com"), "CNY");
    }

    /// A numeric balance (f64 or string) is reported as money left.
    #[test]
    fn stepfun_account_payload_yields_a_balance() {
        let url = "https://api.stepfun.ai/v1/accounts";
        for balance in [serde_json::json!(5.0), serde_json::json!("5.00")] {
            let body = serde_json::json!({
                "object": "account",
                "type": "prepaid",
                "balance": balance,
                "total_cash_balance": 0.0,
                "total_voucher_balance": 5.0
            });
            let usage = StepFunProbe::parse_account(&body, &url).expect("account payload");
            assert_eq!(usage.balance, Some(5.0));
            assert_eq!(usage.currency.as_deref(), Some("USD"));
            assert!(usage.error.is_empty());
        }
    }

    /// A response that is not an account payload (HTML error, schema change,
    /// missing balance) must surface as "not fetched", never as a zero balance.
    #[test]
    fn stepfun_non_account_payload_is_an_error() {
        let url = "https://api.stepfun.com/v1/accounts";
        let bodies = [
            serde_json::json!({"object": "account"}),
            serde_json::json!({"object": "account", "balance": "soon"}),
            serde_json::json!({"balance": 5.0}),
            serde_json::json!([]),
        ];
        for body in bodies {
            let usage = StepFunProbe::parse_account(&body, url);
            assert!(usage.is_none(), "body {body}");
        }
    }

    /// Only StepFun infers a currency from the URL; the other balance probes
    /// keep whatever the payload says.
    #[test]
    fn only_stepfun_carries_a_url_inferred_currency() {
        for probe in probes() {
            let inferred = probe.balance_currency("https://api.stepfun.ai/v1/accounts");
            if probe.id() == "stepfun" {
                assert_eq!(inferred.as_deref(), Some("USD"));
            } else {
                assert_eq!(inferred, None, "{} must not infer a currency", probe.id());
            }
        }
    }

    /// The fingerprint must be stable (so it can key a map across refreshes) and
    /// must not carry the secret.
    #[test]
    fn credential_ids_are_stable_and_opaque() {
        let key = "example-credential-value";
        let id = credential_id(key);
        assert_eq!(id, credential_id(key), "the same key must hash the same way");
        assert_ne!(id, credential_id("example-credential-valuE"));
        assert_eq!(id.len(), 16);
        assert!(!id.contains("example-credential"), "the fingerprint must not embed the key");
    }
}
