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

    /// URLs to GET in order: the primary, then any fallbacks tried when
    /// the primary answers an HTTP error or an unparseable payload.
    fn usage_urls(&self, base: &str) -> Vec<String> {
        vec![self.usage_url(base)]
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

/// OpenRouter: per-key cap plus the account's free-model counter.
///
/// `GET /api/v1/key` (legacy alias `/auth/key`, tried as a fallback)
/// answers for any regular key with the key's USD spending cap
/// (`limit`/`limit_remaining`/`limit_reset`, all `null` when no cap is
/// set), its usage amounts, `is_free_tier`, and the account-scoped
/// `free_model_daily_requests` counter. The previous probe read
/// `/api/v1/credits`, which regular keys cannot use (403) and which
/// reports a free account as a misleading $0 — so OpenRouter quota never
/// showed. The host is fixed rather than derived from the chat base
/// (`/api/v1` vs `/api/v1/chat/completions`).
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
        "https://openrouter.ai/api/v1/key".to_string()
    }

    fn usage_urls(&self, _base: &str) -> Vec<String> {
        vec![
            "https://openrouter.ai/api/v1/key".to_string(),
            "https://openrouter.ai/api/v1/auth/key".to_string(),
        ]
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        crate::opencode_quota::parse_openrouter_key(provider, url, body)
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
        matches!(provider, "siliconflow" | "siliconflow-cn" | "siliconflow-global")
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, base: &str) -> String {
        // CN and global platforms issue non-interchangeable keys; probe
        // the platform the connection's base points at.
        if host_of(base) == Some("api.siliconflow.com") {
            "https://api.siliconflow.com/v1/user/info".to_string()
        } else {
            "https://api.siliconflow.cn/v1/user/info".to_string()
        }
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
        let balance = json_num(object.get("balance"))?;
        Some(crate::opencode_quota::Usage {
            provider: "stepfun".to_string(),
            url: url.to_string(),
            fetched_at_ms: crate::opencode_quota::now_ms(),
            error: String::new(),
            balance: Some(balance),
            currency: Some(infer_currency(url).to_string()),
            ..Default::default()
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

/// Numeric field that may arrive as a JSON number or a numeric string.
/// Non-finite values are rejected: a vendor schema change must surface as
/// "not fetched", never as a NaN balance.
fn json_num(value: Option<&serde_json::Value>) -> Option<f64> {
    use serde_json::Value;
    let number = match value? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    number.is_finite().then_some(number)
}

/// Empty reading a probe parser fills in.
fn balance_reading(provider: &str, url: &str, balance: f64, currency: &str) -> crate::opencode_quota::Usage {
    crate::opencode_quota::Usage {
        provider: provider.to_string(),
        url: url.to_string(),
        fetched_at_ms: crate::opencode_quota::now_ms(),
        error: String::new(),
        balance: Some(balance),
        currency: Some(currency.to_string()),
        ..Default::default()
    }
}

/// Novita: prepaid balance in 1/10000 USD.
///
/// `GET https://api.novita.ai/openapi/v1/billing/balance/detail` answers a
/// regular key with `availableBalance` as a string counted in 1/10000 USD
/// (`"10000"` = $1.00), per Novita's API reference.
pub struct NovitaProbe;

impl UsageProbe for NovitaProbe {
    fn id(&self) -> &'static str {
        "novita"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "novita"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.novita.ai/openapi/v1/billing/balance/detail".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let raw = json_num(body.get("availableBalance"))?;
        Some(balance_reading(provider, url, raw / 10_000.0, "USD"))
    }
}

/// Hyperbolic: account credit balance in cents.
///
/// `GET https://api.hyperbolic.ai/v2/customer/balance` answers a regular
/// key with `{"balanceCents": 1234, "maxOverdraftCents": 0}`; credit is
/// 1:1 with USD. The host is fixed: the registry chat base still names the
/// retired `api.hyperbolic.xyz`.
pub struct HyperbolicProbe;

impl UsageProbe for HyperbolicProbe {
    fn id(&self) -> &'static str {
        "hyperbolic"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "hyperbolic"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.hyperbolic.ai/v2/customer/balance".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let cents = json_num(body.get("balanceCents"))?;
        Some(balance_reading(provider, url, cents / 100.0, "USD"))
    }
}

/// Venice: spendable balances on the rate-limits endpoint.
///
/// The billing balance endpoint needs an ADMIN key, but
/// `GET https://api.venice.ai/api/v1/api_keys/rate_limits` accepts an
/// INFERENCE key and reports `data.balances` (`USD`, `DIEM`,
/// `BUNDLED_CREDITS`, …). DIEM stakes $1 of daily inference per token and
/// bundled/earned credits are USD-denominated, so the spendable total is
/// their sum in USD.
pub struct VeniceProbe;

impl UsageProbe for VeniceProbe {
    fn id(&self) -> &'static str {
        "venice"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "venice"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.venice.ai/api/v1/api_keys/rate_limits".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let balances = body.get("data")?.get("balances")?;
        let mut total = 0.0;
        let mut seen = false;
        for field in ["USD", "DIEM", "BUNDLED_CREDITS", "EARNED_CREDITS"] {
            if let Some(amount) = json_num(balances.get(field)) {
                total += amount;
                seen = true;
            }
        }
        seen.then(|| balance_reading(provider, url, total, "USD"))
    }
}

/// Chutes: prepaid USD balance on the account endpoint.
///
/// `GET https://api.chutes.ai/users/me` answers a regular `cpk_` key with
/// a top-level `balance` in USD and no currency field, so USD is stamped.
pub struct ChutesProbe;

impl UsageProbe for ChutesProbe {
    fn id(&self) -> &'static str {
        "chutes"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "chutes"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.chutes.ai/users/me".to_string()
    }

    fn balance_currency(&self, _url: &str) -> Option<String> {
        Some("USD".to_string())
    }
}

/// Tavily: monthly plan credits left.
///
/// `GET https://api.tavily.com/usage` answers a regular key with
/// `account.plan_usage` / `account.plan_limit` (and per-key
/// `key.usage` / `key.limit`). The unit is search credits, not money, so
/// the reading is labelled `credits`; pay-as-you-go fields are ignored
/// because their unit is not documented.
pub struct TavilyProbe;

impl UsageProbe for TavilyProbe {
    fn id(&self) -> &'static str {
        "tavily"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "tavily"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.tavily.com/usage".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let remaining = |section: &str, used: &str, limit: &str| {
            let section = body.get(section)?;
            let used = json_num(section.get(used))?;
            let limit = json_num(section.get(limit))?;
            Some((limit - used).max(0.0))
        };
        let credits = remaining("account", "plan_usage", "plan_limit")
            .or_else(|| remaining("key", "usage", "limit"))?;
        Some(balance_reading(provider, url, credits, "credits"))
    }
}

/// inference.net: Inference Pass plan allowance windows.
///
/// `GET https://api.inference.net/v1/usage` answers a plan key with
/// `allowances[]` (`window: week|month`, `used_percent`, `status`,
/// `resets_at`). The shape stays `Balance` because the fetch dispatch
/// routes `Windowed` to the OpenCode-shaped parser; this parser fills the
/// weekly/monthly windows itself. A key without a plan gets a 404, which
/// surfaces as a fetch error rather than invented numbers.
pub struct InferenceNetProbe;

impl UsageProbe for InferenceNetProbe {
    fn id(&self) -> &'static str {
        "inference-net"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "inference-net"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.inference.net/v1/usage".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let allowances = body.get("allowances")?.as_array()?;
        let mut usage = crate::opencode_quota::Usage {
            provider: provider.to_string(),
            url: url.to_string(),
            fetched_at_ms: crate::opencode_quota::now_ms(),
            error: String::new(),
            ..Default::default()
        };
        for allowance in allowances {
            let Some(used_percent) = json_num(allowance.get("used_percent")) else {
                continue;
            };
            let status = match allowance.get("status").and_then(serde_json::Value::as_str) {
                Some("exhausted") => "rate-limited",
                Some("warning") => "warning",
                _ => "ok",
            };
            let window = crate::opencode_quota::Window {
                status: status.to_string(),
                used_percent,
                resets_at_ms: allowance
                    .get("resets_at")
                    .and_then(serde_json::Value::as_str)
                    .and_then(crate::opencode_quota::parse_iso_ms),
            };
            match allowance.get("window").and_then(serde_json::Value::as_str) {
                Some("week") => usage.weekly = Some(window),
                Some("month") => usage.monthly = Some(window),
                _ => {}
            }
        }
        (usage.weekly.is_some() || usage.monthly.is_some()).then_some(usage)
    }
}

/// AIML API: prepaid USD balance.
///
/// `GET https://api.aimlapi.com/v2/billing` answers a regular key with
/// `current_balance` and `currency` (USD).
pub struct AimlApiProbe;

impl UsageProbe for AimlApiProbe {
    fn id(&self) -> &'static str {
        "aimlapi"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "aimlapi"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.aimlapi.com/v2/billing".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let balance = json_num(body.get("current_balance"))?;
        let currency = body
            .get("currency")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("USD");
        Some(balance_reading(provider, url, balance, currency))
    }
}

/// Vercel AI Gateway: team credit balance.
///
/// `GET https://ai-gateway.vercel.sh/v1/credits` answers a gateway key
/// with `balance` and `total_used` as decimal strings in USD.
pub struct VercelAiGatewayProbe;

impl UsageProbe for VercelAiGatewayProbe {
    fn id(&self) -> &'static str {
        "vercel-ai-gateway"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "vercel-ai-gateway"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://ai-gateway.vercel.sh/v1/credits".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let balance = json_num(body.get("balance"))?;
        let mut usage = balance_reading(provider, url, balance, "USD");
        usage.usage_amount = json_num(body.get("total_used"));
        Some(usage)
    }
}

/// Xiaomi MiMo: prepaid account balance.
///
/// `GET https://api.xiaomimimo.com/v1/platform/balance` answers a regular
/// `sk-` key with `balance_infos[0].total_available` (cash + gift +
/// available credit) and its `currency`.
pub struct XiaomiMimoProbe;

impl UsageProbe for XiaomiMimoProbe {
    fn id(&self) -> &'static str {
        "xiaomi-mimo"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "xiaomi-mimo"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.xiaomimimo.com/v1/platform/balance".to_string()
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let info = body.get("balance_infos")?.as_array()?.first()?;
        let balance = json_num(info.get("total_available"))?;
        let currency = info
            .get("currency")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("CNY");
        Some(balance_reading(provider, url, balance, currency))
    }
}

/// Xiaomi MiMo Token Plan: period credits left.
///
/// `GET {plan-host}/v1/platform/token_plan` answers a dedicated `tp-` key
/// with `quota.remaining_credits`. The plan host is regional
/// (`token-plan-{cn,sgp,ams}.xiaomimimo.com`), so it is taken from the
/// registered base rather than fixed.
pub struct XiaomiMimoTokenPlanProbe;

impl UsageProbe for XiaomiMimoTokenPlanProbe {
    fn id(&self) -> &'static str {
        "xiaomi-mimo-token-plan"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "xiaomi-mimo-token-plan"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, base: &str) -> String {
        let base = base.trim();
        let origin = match base.split_once("://") {
            Some((scheme, rest)) => {
                let host = rest.split('/').next().unwrap_or(rest);
                format!("{scheme}://{host}")
            }
            None => "https://token-plan-sgp.xiaomimimo.com".to_string(),
        };
        format!("{origin}/v1/platform/token_plan")
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let credits = json_num(body.get("quota")?.get("remaining_credits"))?;
        Some(balance_reading(provider, url, credits, "credits"))
    }
}


/// Firecrawl: team credits left.
///
/// `GET https://api.firecrawl.dev/v2/team/credit-usage` (v1 alias as
/// fallback) answers a regular key with `data.remainingCredits` /
/// `data.planCredits`. This is also the Test-key endpoint: auth +
/// quota with no search spend, instead of a chat probe that 404s.
pub struct FirecrawlProbe;

impl UsageProbe for FirecrawlProbe {
    fn id(&self) -> &'static str {
        "firecrawl"
    }

    fn supports(&self, provider: &str) -> bool {
        provider == "firecrawl"
    }

    fn shape(&self) -> UsageShape {
        UsageShape::Balance
    }

    fn usage_url(&self, _base: &str) -> String {
        "https://api.firecrawl.dev/v2/team/credit-usage".to_string()
    }

    fn usage_urls(&self, base: &str) -> Vec<String> {
        vec![
            self.usage_url(base),
            "https://api.firecrawl.dev/v1/team/credit-usage".to_string(),
        ]
    }

    fn parse_balance(&self, provider: &str, url: &str, body: &serde_json::Value) -> Option<crate::opencode_quota::Usage> {
        let data = body.get("data").unwrap_or(body);
        let credits = json_num(data.get("remainingCredits"))
            .or_else(|| json_num(data.get("remaining_credits")))?;
        let mut usage = balance_reading(provider, url, credits, "credits");
        if let Some(plan) = json_num(data.get("planCredits")) {
            usage.usage_amount = Some((plan - credits).max(0.0));
        }
        Some(usage)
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
        &NovitaProbe,
        &HyperbolicProbe,
        &VeniceProbe,
        &ChutesProbe,
        &TavilyProbe,
        &InferenceNetProbe,
        &AimlApiProbe,
        &VercelAiGatewayProbe,
        &XiaomiMimoProbe,
        &XiaomiMimoTokenPlanProbe,
        &FirecrawlProbe,
    ];
    PROBES
}

/// The probe covering `provider`, if any. Classification only: callers
/// that will send a credential must use [`probe_for_host`].
pub fn probe_for(provider: &str) -> Option<&'static dyn UsageProbe> {
    // Catalog-created search connections keep the `-search` id
    // (tavily-search, firecrawl-search); the probe is the same.
    let canonical = provider.strip_suffix("-search").unwrap_or(provider);
    probes().iter().copied().find(|p| p.supports(canonical))
}

/// Base hosts a probe's credential may be sent for. Most probes hardcode
/// the official usage host, so a connection whose configured base points
/// elsewhere (custom gateway, relay, regional alias we do not know) must
/// not have its key sent to the official host: that key may belong to
/// the custom endpoint, not the provider. Exact parsed-host equality
/// only, mirroring the Cloudflare fetcher rule.
fn allowed_base_hosts(probe_id: &str) -> &'static [&'static str] {
    match probe_id {
        "opencode" => &["opencode.ai"],
        "openrouter" => &["openrouter.ai"],
        "deepseek" => &["api.deepseek.com"],
        "moonshot" => &["api.moonshot.ai", "api.moonshot.cn"],
        "siliconflow" => &["api.siliconflow.cn", "api.siliconflow.com"],
        "stepfun" => &["api.stepfun.com", "api.stepfun.ai"],
        "novita" => &["api.novita.ai"],
        "hyperbolic" => &["api.hyperbolic.xyz", "api.hyperbolic.ai"],
        "venice" => &["api.venice.ai"],
        "chutes" => &["llm.chutes.ai", "api.chutes.ai"],
        "tavily" => &["api.tavily.com"],
        "inference-net" => &["api.inference.net"],
        "aimlapi" => &["api.aimlapi.com"],
        "vercel-ai-gateway" => &["ai-gateway.vercel.sh"],
        "xiaomi-mimo" => &["api.xiaomimimo.com"],
        "firecrawl" => &["api.firecrawl.dev"],
        _ => &[],
    }
}

fn url_host(url: &str) -> Option<String> {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

/// The probe covering `provider` when the connection's configured base
/// proves the credential belongs to that provider. `None`/blank base
/// means the registry default applies, which is the official host.
/// A base-derived usage URL (StepFun, Xiaomi token-plan) passes when
/// its host equals the base host; fixed-host probes pass only for
/// their known official/regional base hosts.
pub fn probe_for_host(provider: &str, base: Option<&str>) -> Option<&'static dyn UsageProbe> {
    let probe = probe_for(provider)?;
    let Some(base) = base.map(str::trim).filter(|b| !b.is_empty()) else {
        return Some(probe);
    };
    let host = url_host(base)?;
    if allowed_base_hosts(probe.id()).contains(&host.as_str()) {
        return Some(probe);
    }
    // Base-derived probes (StepFun, Xiaomi token-plan) send the key
    // back to the configured host itself, where the operator already
    // sends inference, so host equality is sufficient there.
    if matches!(probe.id(), "stepfun" | "xiaomi-mimo-token-plan")
        && url_host(&probe.usage_url(base)).as_deref() == Some(host.as_str())
    {
        return Some(probe);
    }
    None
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
            ("novita", "novita"),
            ("hyperbolic", "hyperbolic"),
            ("venice", "venice"),
            ("chutes", "chutes"),
            ("tavily", "tavily"),
            ("aimlapi", "aimlapi"),
            ("vercel-ai-gateway", "vercel-ai-gateway"),
            ("xiaomi-mimo", "xiaomi-mimo"),
            ("xiaomi-mimo-token-plan", "xiaomi-mimo-token-plan"),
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
    fn search_suffix_ids_resolve_to_their_probe() {
        assert_eq!(probe_for("tavily-search").map(|p| p.id()), Some("tavily"));
        assert_eq!(
            probe_for("firecrawl-search").map(|p| p.id()),
            Some("firecrawl")
        );
    }

        #[test]
    fn probe_host_binding_refuses_custom_base() {
        // Official / regional bases pass; blank base = registry default.
        assert!(probe_for_host("openrouter", Some("https://openrouter.ai/api/v1")).is_some());
        assert!(probe_for_host("openrouter", None).is_some());
        assert!(probe_for_host("moonshot", Some("https://api.moonshot.ai/v1")).is_some());
        assert!(probe_for_host("chutes", Some("https://llm.chutes.ai/v1")).is_some());
        // Custom gateway / relay / lookalike: key must not go to official host.
        assert!(probe_for_host("openrouter", Some("https://my-gateway.example/v1")).is_none());
        assert!(probe_for_host("openrouter", Some("https://openrouter.ai.evil.example/v1")).is_none());
        assert!(probe_for_host("deepseek", Some("http://127.0.0.1:8080/v1")).is_none());
        // Base-derived probes answer on the configured host itself.
        assert!(probe_for_host("stepfun", Some("https://api.stepfun.com/v1")).is_some());
        assert!(probe_for_host("xiaomi-mimo-token-plan", Some("https://token-plan-sgp.xiaomimimo.com/v1")).is_some());
    }

#[test]
    fn probes_do_not_overlap() {
        for provider in [
            "opencode", "opencode-zen", "opencode-go", "openrouter", "deepseek",
            "moonshot", "moonshot-cn", "kimi", "siliconflow", "siliconflow-cn",
            "stepfun", "novita", "hyperbolic", "venice", "chutes", "tavily",
            "inference-net", "aimlapi", "vercel-ai-gateway", "xiaomi-mimo",
            "xiaomi-mimo-token-plan", "firecrawl",
        ] {
            let hits = probes().iter().filter(|p| p.supports(provider)).count();
            assert_eq!(hits, 1, "{provider} must match exactly one probe, saw {hits}");
        }
    }

    /// OpenRouter reads the per-key endpoint, never `/credits` (403 for
    /// regular keys, a fake $0 for free ones), with the legacy alias as
    /// the fallback. The host is fixed whatever chat base was registered.
    #[test]
    fn openrouter_probe_reads_the_key_endpoint_with_its_legacy_fallback() {
        let probe = probe_for("openrouter").expect("openrouter must have a probe");
        assert_eq!(
            probe.usage_url("https://openrouter.ai/api/v1/chat/completions"),
            "https://openrouter.ai/api/v1/key"
        );
        assert_eq!(
            probe.usage_urls("https://openrouter.ai/api/v1"),
            vec![
                "https://openrouter.ai/api/v1/key".to_string(),
                "https://openrouter.ai/api/v1/auth/key".to_string(),
            ]
        );
        // Firecrawl also carries a v1 fallback; every other probe has
        // exactly its one URL.
        assert_eq!(
            probe_for("firecrawl").unwrap().usage_urls("https://example.invalid/v1"),
            vec![
                "https://api.firecrawl.dev/v2/team/credit-usage".to_string(),
                "https://api.firecrawl.dev/v1/team/credit-usage".to_string(),
            ]
        );
        for other in probes()
            .iter()
            .filter(|p| !matches!(p.id(), "openrouter" | "firecrawl"))
        {
            assert_eq!(
                other.usage_urls("https://example.invalid/v1"),
                vec![other.usage_url("https://example.invalid/v1")],
                "{} must not gain a fallback URL",
                other.id()
            );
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

    /// Only StepFun (host decides) and Chutes (payload omits it) stamp a
    /// currency; the other balance probes keep whatever the payload says.
    #[test]
    fn only_stepfun_and_chutes_carry_a_stamped_currency() {
        for probe in probes() {
            let inferred = probe.balance_currency("https://api.stepfun.ai/v1/accounts");
            if matches!(probe.id(), "stepfun" | "chutes") {
                assert_eq!(inferred.as_deref(), Some("USD"), "{}", probe.id());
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
    /// Novita counts in 1/10000 USD, Hyperbolic in cents: both must land
    /// as plain USD, and a missing field is "not fetched", never zero.
    #[test]
    fn novita_and_hyperbolic_scale_to_usd() {
        let novita = probe_for("novita").expect("novita probe");
        assert_eq!(
            novita.usage_url("https://api.novita.ai/openai/v1"),
            "https://api.novita.ai/openapi/v1/billing/balance/detail"
        );
        let usage = novita
            .parse_balance("novita", "u", &serde_json::json!({"availableBalance": "123456"}))
            .expect("novita payload");
        assert_eq!(usage.balance, Some(12.3456));
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert!(novita.parse_balance("novita", "u", &serde_json::json!({})).is_none());

        let hyperbolic = probe_for("hyperbolic").expect("hyperbolic probe");
        assert_eq!(
            hyperbolic.usage_url("https://api.hyperbolic.xyz/v1"),
            "https://api.hyperbolic.ai/v2/customer/balance"
        );
        let usage = hyperbolic
            .parse_balance("hyperbolic", "u", &serde_json::json!({"balanceCents": 1234, "maxOverdraftCents": 0}))
            .expect("hyperbolic payload");
        assert_eq!(usage.balance, Some(12.34));
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert!(hyperbolic.parse_balance("hyperbolic", "u", &serde_json::json!({"balanceCents": "soon"})).is_none());
    }

    /// Venice sums the USD-denominated spendable balances an inference key
    /// can read; an empty balances object is not a zero reading.
    #[test]
    fn venice_sums_spendable_balances() {
        let probe = probe_for("venice").expect("venice probe");
        assert_eq!(
            probe.usage_url("https://api.venice.ai/api/v1"),
            "https://api.venice.ai/api/v1/api_keys/rate_limits"
        );
        let body = serde_json::json!({"data": {"accessPermitted": true, "balances": {
            "USD": 50.23, "DIEM": 100.023, "BUNDLED_CREDITS": 25
        }, "rateLimits": []}});
        let usage = probe.parse_balance("venice", "u", &body).expect("venice payload");
        assert!((usage.balance.expect("balance") - 175.253).abs() < 1e-9);
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert!(probe.parse_balance("venice", "u", &serde_json::json!({"data": {"balances": {}}})).is_none());
    }

    /// Chutes reports a bare USD `balance`; the shared parser reads it and
    /// the probe stamps the currency the payload omits.
    #[test]
    fn chutes_balance_is_stamped_usd() {
        let probe = probe_for("chutes").expect("chutes probe");
        assert_eq!(probe.usage_url("https://llm.chutes.ai/v1"), "https://api.chutes.ai/users/me");
        let usage = probe
            .parse_balance("chutes", "u", &serde_json::json!({"username": "someone", "balance": 12.34}))
            .expect("chutes payload");
        assert_eq!(usage.balance, Some(12.34));
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert!(probe.parse_balance("chutes", "u", &serde_json::json!({"username": "someone"})).is_none());
    }

    /// Tavily reports plan credits used/limit; the reading is credits
    /// left, labelled as credits rather than dressed up as USD.
    #[test]
    fn tavily_reports_plan_credits_left() {
        let probe = probe_for("tavily").expect("tavily probe");
        assert_eq!(probe.usage_url("https://api.tavily.com"), "https://api.tavily.com/usage");
        let body = serde_json::json!({
            "key": {"usage": 150, "limit": 1000},
            "account": {"current_plan": "Researcher", "plan_usage": 500, "plan_limit": 15000,
                        "paygo_usage": 10, "paygo_limit": 100}
        });
        let usage = probe.parse_balance("tavily", "u", &body).expect("tavily payload");
        assert_eq!(usage.balance, Some(14500.0));
        assert_eq!(usage.currency.as_deref(), Some("credits"));
        // Per-key numbers stand in when the account block is absent.
        let usage = probe
            .parse_balance("tavily", "u", &serde_json::json!({"key": {"usage": 150, "limit": 1000}}))
            .expect("tavily key payload");
        assert_eq!(usage.balance, Some(850.0));
        assert!(probe.parse_balance("tavily", "u", &serde_json::json!({})).is_none());
    }

    /// inference.net allowances land in the weekly/monthly windows, with
    /// `exhausted` mapped to the exhausted status routing gates on.
    #[test]
    fn inference_net_allowances_fill_windows() {
        let probe = probe_for("inference-net").expect("inference-net probe");
        assert_eq!(probe.usage_url("https://api.inference.net/v1"), "https://api.inference.net/v1/usage");
        let body = serde_json::json!({
            "object": "plan_usage",
            "allowances": [
                {"id": "usage", "window": "week", "used_percent": 42.5, "status": "ok",
                 "resets_at": "2026-12-01T00:00:00.000Z"},
                {"id": "usage", "window": "month", "used_percent": 100.0, "status": "exhausted",
                 "resets_at": "2027-01-01T00:00:00.000Z"}
            ]
        });
        let usage = probe.parse_balance("inference-net", "u", &body).expect("inference-net payload");
        let weekly = usage.weekly.expect("weekly window");
        assert_eq!(weekly.used_percent, 42.5);
        assert_eq!(weekly.status, "ok");
        assert!(weekly.resets_at_ms.is_some());
        let monthly = usage.monthly.expect("monthly window");
        assert!(monthly.exhausted());
        assert!(probe.parse_balance("inference-net", "u", &serde_json::json!({"allowances": []})).is_none());
    }

    /// AIML API, Vercel AI Gateway and Xiaomi MiMo each report a prepaid
    /// balance in their own envelope; all land as balance + currency.
    #[test]
    fn aiml_vercel_and_mimo_balances_parse() {
        let aiml = probe_for("aimlapi").expect("aimlapi probe");
        assert_eq!(aiml.usage_url("https://api.aimlapi.com/v1"), "https://api.aimlapi.com/v2/billing");
        let usage = aiml
            .parse_balance("aimlapi", "u", &serde_json::json!({"current_balance": 7.5, "currency": "USD"}))
            .expect("aiml payload");
        assert_eq!(usage.balance, Some(7.5));
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert!(aiml.parse_balance("aimlapi", "u", &serde_json::json!({})).is_none());

        let vercel = probe_for("vercel-ai-gateway").expect("vercel probe");
        assert_eq!(
            vercel.usage_url("https://ai-gateway.vercel.sh/v1"),
            "https://ai-gateway.vercel.sh/v1/credits"
        );
        let usage = vercel
            .parse_balance("vercel-ai-gateway", "u", &serde_json::json!({"balance": "12.34", "total_used": "56.78"}))
            .expect("vercel payload");
        assert_eq!(usage.balance, Some(12.34));
        assert_eq!(usage.currency.as_deref(), Some("USD"));
        assert_eq!(usage.usage_amount, Some(56.78));
        assert!(vercel.parse_balance("vercel-ai-gateway", "u", &serde_json::json!({})).is_none());

        let mimo = probe_for("xiaomi-mimo").expect("mimo probe");
        assert_eq!(
            mimo.usage_url("https://api.xiaomimimo.com/v1"),
            "https://api.xiaomimimo.com/v1/platform/balance"
        );
        let body = serde_json::json!({"object": "balance", "is_available": true, "balance_infos": [
            {"currency": "CNY", "cash_balance": "10.00", "gift_balance": "2.50",
             "frozen_balance": "0.00", "total_available": "12.50"}
        ]});
        let usage = mimo.parse_balance("xiaomi-mimo", "u", &body).expect("mimo payload");
        assert_eq!(usage.balance, Some(12.5));
        assert_eq!(usage.currency.as_deref(), Some("CNY"));
        assert!(mimo.parse_balance("xiaomi-mimo", "u", &serde_json::json!({"balance_infos": []})).is_none());

        let plan = probe_for("xiaomi-mimo-token-plan").expect("mimo token plan probe");
        assert_eq!(
            plan.usage_url("https://token-plan-sgp.xiaomimimo.com/v1"),
            "https://token-plan-sgp.xiaomimimo.com/v1/platform/token_plan"
        );
        let usage = plan
            .parse_balance("xiaomi-mimo-token-plan", "u", &serde_json::json!({"quota": {"remaining_credits": 8500000}}))
            .expect("mimo token plan payload");
        assert_eq!(usage.balance, Some(8500000.0));
        assert_eq!(usage.currency.as_deref(), Some("credits"));
        assert!(plan.parse_balance("xiaomi-mimo-token-plan", "u", &serde_json::json!({})).is_none());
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
    crate::time::now_ms_u128()
}
