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
    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        crate::opencode_quota::parse_balance(provider, url, body).map(|mut usage| {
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
        crate::opencode_quota::usage_url(base)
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
    fn parse_account(body: &serde_json::Value, url: &str) -> Option<crate::opencode_quota::Usage> {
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
        Some(crate::opencode_quota::Usage {
            provider: "stepfun".to_string(),
            url: url.to_string(),
            fetched_at_ms: crate::opencode_quota::now_ms(),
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

    fn parse_balance(&self, _provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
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

/// The current reading for one credential, if the probe has recorded one.
pub fn snapshot_for(credential: &str) -> Option<std::sync::Arc<crate::opencode_quota::Usage>> {
    // The readings live in opencode_quota's per-credential map; this module
    // only fingerprints credentials, so it forwards rather than keeping a
    // second copy that would drift.
    crate::opencode_quota::snapshot_for(credential)
}


/// Wall clock in ms.
pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
