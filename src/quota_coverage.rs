//! Upstream quota coverage: every provider the gateway knows, classified
//! by whether its quota can be read automatically.
//!
//! The table is the audit result, kept honest by tests: every id in
//! `static_registry()` plus the free-catalog baseline must appear exactly
//! once, `Wired` ids must resolve a probe or fetcher, and non-wired ids
//! must not. Adding a provider without classifying it fails the build's
//! tests instead of silently leaving a quota gap.
//!
//! Classes:
//!  * `Wired` — a [`crate::usage_probe`] probe or
//!    [`crate::upstream_quota`] fetcher reads it with a normal inference key.
//!  * `AdminKeyOnly` — usage/balance exists but needs an admin,
//!    management, org or cloud-IAM credential; never wired to inference keys.
//!  * `NoKnownEndpoint` — no documented quota/balance endpoint a normal
//!    key can read (console-only, spend-only, headers-only, or a transport
//!    the probe fetcher cannot speak; the reason says which when known).
//!  * `LocalOrExecutor` — local server or keyless/web executor; no account
//!    quota exists to read.
//!  * `OAuthSubscription` — subscription/OAuth plan; quota lives behind
//!    the plan account, not an inference key.

/// How a provider's upstream quota can (or cannot) be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaCoverage {
    Wired,
    AdminKeyOnly,
    NoKnownEndpoint,
    LocalOrExecutor,
    OAuthSubscription,
}

/// One classified provider id.
pub struct CoverageEntry {
    pub provider: &'static str,
    pub coverage: QuotaCoverage,
    pub reason: &'static str,
}

const fn entry(provider: &'static str, coverage: QuotaCoverage, reason: &'static str) -> CoverageEntry {
    CoverageEntry { provider, coverage, reason }
}

/// The classification table, grouped by class, ids sorted within a group.
pub static COVERAGE: &[CoverageEntry] = &[
    // Wired (22)
    entry("aimlapi", QuotaCoverage::Wired, "billing balance probe"),
    entry("chutes", QuotaCoverage::Wired, "account balance probe"),
    entry("cloudflare-ai", QuotaCoverage::Wired, "upstream quota fetcher (neurons)"),
    entry("deepseek", QuotaCoverage::Wired, "prepaid balance probe"),
    entry("firecrawl", QuotaCoverage::Wired, "credit-usage probe"),
    entry("hyperbolic", QuotaCoverage::Wired, "balance probe (cents)"),
    entry("inference-net", QuotaCoverage::Wired, "plan allowance windows probe"),
    entry("kimi", QuotaCoverage::Wired, "Moonshot balance probe"),
    entry("novita", QuotaCoverage::Wired, "balance probe (1/10000 USD)"),
    entry("opencode", QuotaCoverage::Wired, "windowed subscription probe"),
    entry("opencode-go", QuotaCoverage::Wired, "windowed subscription probe"),
    entry("opencode-zen", QuotaCoverage::Wired, "windowed subscription probe"),
    entry("openrouter", QuotaCoverage::Wired, "per-key cap + free counter probe"),
    entry("siliconflow", QuotaCoverage::Wired, "account balance probe"),
    entry("siliconflow-cn", QuotaCoverage::Wired, "account balance probe"),
    entry("siliconflow-global", QuotaCoverage::Wired, "account balance probe (global platform)"),
    entry("stepfun", QuotaCoverage::Wired, "prepaid account probe"),
    entry("tavily", QuotaCoverage::Wired, "plan credits probe"),
    entry("venice", QuotaCoverage::Wired, "rate-limits balances probe"),
    entry("vercel-ai-gateway", QuotaCoverage::Wired, "credits probe"),
    entry("xiaomi-mimo", QuotaCoverage::Wired, "platform balance probe"),
    entry("xiaomi-mimo-token-plan", QuotaCoverage::Wired, "token plan credits probe"),
    // AdminKeyOnly (16)
    entry("anthropic", QuotaCoverage::AdminKeyOnly, "usage/cost Admin API requires an admin key"),
    entry("codestral", QuotaCoverage::AdminKeyOnly, "Mistral Admin API requires an admin key"),
    entry("databricks", QuotaCoverage::AdminKeyOnly, "usage/billing via workspace/account admin APIs"),
    entry("deepinfra", QuotaCoverage::AdminKeyOnly, "billing endpoints need billing:read scope, not on inference keys"),
    entry("exa", QuotaCoverage::AdminKeyOnly, "credits/usage on team-management API needs a service key"),
    entry("huggingface", QuotaCoverage::AdminKeyOnly, "org usage needs Enterprise org + billing-read token"),
    entry("minimax", QuotaCoverage::AdminKeyOnly, "documented balance endpoint requires MINIMAX_ADMIN_API_KEY"),
    entry("minimax-cn", QuotaCoverage::AdminKeyOnly, "documented balance endpoint requires MINIMAX_ADMIN_API_KEY"),
    entry("mistral", QuotaCoverage::AdminKeyOnly, "usage/spend Admin API requires an admin key (Enterprise)"),
    entry("openai", QuotaCoverage::AdminKeyOnly, "usage/costs APIs require an admin key"),
    entry("requesty", QuotaCoverage::AdminKeyOnly, "balance via Management API needs an admin-permissions key"),
    entry("scaleway", QuotaCoverage::AdminKeyOnly, "consumption via cloud IAM/billing credentials, not the inference key"),
    entry("snowflake", QuotaCoverage::AdminKeyOnly, "usage/billing via account admin views, not the inference key"),
    entry("vertex", QuotaCoverage::AdminKeyOnly, "usage/billing via GCP IAM + Cloud Billing, not the inference key"),
    entry("writer", QuotaCoverage::AdminKeyOnly, "consumption API needs org id + usage-permission key"),
    entry("xai", QuotaCoverage::AdminKeyOnly, "balance needs a Management API key + team id"),
    // OAuthSubscription (12)
    entry("agy", QuotaCoverage::OAuthSubscription, "Antigravity alias, subscription OAuth"),
    entry("antigravity", QuotaCoverage::OAuthSubscription, "Google Cloud Code subscription OAuth"),
    entry("bailian-coding-plan", QuotaCoverage::OAuthSubscription, "Bailian coding plan subscription"),
    entry("codex", QuotaCoverage::OAuthSubscription, "ChatGPT/Codex subscription OAuth"),
    entry("command-code", QuotaCoverage::OAuthSubscription, "Command Code subscription plan"),
    entry("factory", QuotaCoverage::OAuthSubscription, "Factory/Droid subscription plan"),
    entry("kiro", QuotaCoverage::OAuthSubscription, "Kiro/CodeWhisperer subscription"),
    entry("ollama-cloud", QuotaCoverage::OAuthSubscription, "Ollama Cloud subscription tiers"),
    entry("qoder", QuotaCoverage::OAuthSubscription, "Qoder coding subscription"),
    entry("qwen-cloud-token-plan", QuotaCoverage::OAuthSubscription, "Qwen token plan subscription"),
    entry("volcengine-agent-plan", QuotaCoverage::OAuthSubscription, "Volcengine agent plan subscription"),
    entry("volcengine-coding-plan", QuotaCoverage::OAuthSubscription, "Volcengine coding plan subscription"),
    // LocalOrExecutor (15)
    entry("aihorde", QuotaCoverage::LocalOrExecutor, "keyless executor"),
    entry("duckduckgo-web", QuotaCoverage::LocalOrExecutor, "keyless web executor"),
    entry("g4f-gemini", QuotaCoverage::LocalOrExecutor, "keyless executor lane"),
    entry("g4f-groq", QuotaCoverage::LocalOrExecutor, "keyless executor lane"),
    entry("g4f-nvidia", QuotaCoverage::LocalOrExecutor, "keyless executor lane"),
    entry("g4f-ollama", QuotaCoverage::LocalOrExecutor, "keyless executor lane"),
    entry("g4f-pollinations", QuotaCoverage::LocalOrExecutor, "keyless executor lane"),
    entry("huggingchat", QuotaCoverage::LocalOrExecutor, "web chat executor"),
    entry("kilocode", QuotaCoverage::LocalOrExecutor, "keyless executor"),
    entry("llm7", QuotaCoverage::LocalOrExecutor, "keyless executor"),
    entry("lmstudio", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("muse-spark-web", QuotaCoverage::LocalOrExecutor, "cookie web executor"),
    entry("ollama", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("9router", QuotaCoverage::LocalOrExecutor, "local gateway"),
    entry("cliproxyapi", QuotaCoverage::LocalOrExecutor, "local gateway"),
    entry("docker-model-runner", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("lemonade", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("llama-cpp", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("llamafile", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("mlx-gemma", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("mlx-qwen", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("oobabooga", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("triton", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("vllm", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("xinference", QuotaCoverage::LocalOrExecutor, "local server"),
    entry("ovhcloud", QuotaCoverage::LocalOrExecutor, "keyless executor"),
    entry("t3-web", QuotaCoverage::LocalOrExecutor, "cookie web executor"),
    // NoKnownEndpoint (156)
    entry("100milionseek", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("agentrouter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("agnes", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("agnes-cn", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("ai21", QuotaCoverage::NoKnownEndpoint, "console only; no balance API"),
    entry("aihubmix", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("ainative", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("aion", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("alibaba", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("alibaba-cn", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("ant-ling", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("anyapi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("api-airforce", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("arcee-ai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("axforge", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("bai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("baichuan", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("baidu", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("baseten", QuotaCoverage::NoKnownEndpoint, "usage summary needs date range, spend only, no balance"),
    entry("bazaarlink", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("bee-heossi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("bigmodel", QuotaCoverage::NoKnownEndpoint, "coding-plan quota monitor is undocumented and wants raw-key auth"),
    entry("blackbox", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("bluesminds", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("brave", QuotaCoverage::NoKnownEndpoint, "quota only in response headers, X-Subscription-Token auth"),
    entry("byteplus", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("bytez", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("cerebras", QuotaCoverage::NoKnownEndpoint, "console usage only; no quota API"),
    entry("charm-hyper", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("chenzk", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("clod", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("cohere", QuotaCoverage::NoKnownEndpoint, "dashboard billing only; no usage endpoint"),
    entry("coze", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("crazyrouter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("crof", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dahl", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dashscope", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dgrid", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dify", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dit", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("doubao", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("dreamprompting", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("empiriolabs", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("featherless-ai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("fireworks", QuotaCoverage::NoKnownEndpoint, "billing summary needs account discovery + range, spend only, no balance"),
    entry("free-ai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("freeaiapikey", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("freemodel-dev", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("freetheai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("friendliai", QuotaCoverage::NoKnownEndpoint, "team cost/usage needs personal key + range, spend only"),
    entry("galadriel", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("gemini", QuotaCoverage::NoKnownEndpoint, "AI Studio quota is console-only for API keys"),
    entry("gigachat", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("gitlawb", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("gitlawb-gmi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("gizmo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("glm", QuotaCoverage::NoKnownEndpoint, "coding-plan quota monitor is undocumented and wants raw-key auth"),
    entry("glm-cn", QuotaCoverage::NoKnownEndpoint, "coding-plan quota monitor is undocumented and wants raw-key auth"),
    entry("glm-paas", QuotaCoverage::NoKnownEndpoint, "coding-plan quota monitor is undocumented and wants raw-key auth"),
    entry("gonka-broker", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("gonkarouter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("groq", QuotaCoverage::NoKnownEndpoint, "console/Prometheus only; normal key gets rate-limit headers"),
    entry("hanzo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("heroku", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("iflytek", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("inception", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("inferbase", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("infron", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("inpherio", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("internlm", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("jamaibase", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("jina", QuotaCoverage::NoKnownEndpoint, "balance only via dashboard endpoint with the key in the query string; probe transport is Bearer header"),
    entry("kenari", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("kie", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("kilo-gateway", QuotaCoverage::NoKnownEndpoint, "balance only via undocumented profile endpoint, dashboard otherwise"),
    entry("kiosapi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("lambda-ai", QuotaCoverage::NoKnownEndpoint, "hosted inference winding down; no balance endpoint"),
    entry("leonardo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("liquid", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("llamagate", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("llm-kiwi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("longcat", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("lucidity", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("meganova-ai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("meldport", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("merkium", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("meta-llama", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("miapi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("mixlayer", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("modal", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("modelscope", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("monsterapi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("morph", QuotaCoverage::NoKnownEndpoint, "account usage is spend-only outside Ultra allowance"),
    entry("nabh-cloud", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("naga-ac", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nanogpt", QuotaCoverage::NoKnownEndpoint, "balance endpoint is POST + x-api-key; probe transport is GET Bearer"),
    entry("nara", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("navy", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nebius", QuotaCoverage::NoKnownEndpoint, "usage payload/balance semantics not verified in official docs"),
    entry("nlpcloud", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nous-research", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nscale", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nube", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("nvidia", QuotaCoverage::NoKnownEndpoint, "no usage/quota API; rate limits only"),
    entry("onomeo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("openadapter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("opper", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("orcarouter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("perplexity", QuotaCoverage::NoKnownEndpoint, "credit balance is console-only"),
    entry("perplexity-agent", QuotaCoverage::NoKnownEndpoint, "credit balance is console-only"),
    entry("pioneer", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("plamo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("plugsky", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("pollinations", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("predibase", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("publicai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("qianfan", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("qiniu", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("qwen-cloud", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("regolo", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("reka", QuotaCoverage::NoKnownEndpoint, "dashboard billing only; no balance endpoint"),
    entry("rewind", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("routeway", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("runcrate", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("sambanova", QuotaCoverage::NoKnownEndpoint, "no quota API; rate-limit headers only"),
    entry("sarvam", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("sealion", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("sensenova", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("septor", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("serper", QuotaCoverage::NoKnownEndpoint, "credits endpoint needs X-API-KEY header; probe transport is Bearer"),
    entry("sparkdesk", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("sumopod", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("synap", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("synthetic", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("tabitoken", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("tencent", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("tinyfish", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal key; search/fetch limits are rate-based"),
    entry("together", QuotaCoverage::NoKnownEndpoint, "billing usage is beta/org-enabled, spend only, no balance"),
    entry("token-kiosk", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("tokenharbor", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("tokenrouter", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("typhoon", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("uc-direct", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("uncloseai", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("upstage", QuotaCoverage::NoKnownEndpoint, "console credits only; no balance endpoint"),
    entry("v0-vercel", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("vaaya", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("volcengine", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("wafer", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("wandb", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("x5lab", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("xkiro", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("yi", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("zai", QuotaCoverage::NoKnownEndpoint, "coding-plan quota monitor is undocumented and wants raw-key auth"),
    entry("zenmux", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("zro", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
    entry("zylo-api", QuotaCoverage::NoKnownEndpoint, "no known quota/balance endpoint for a normal inference key"),
];

/// The classification of `provider`, if it is a known registry/catalog id.
pub fn coverage_for(provider: &str) -> Option<&'static CoverageEntry> {
    COVERAGE.iter().find(|e| e.provider == provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn known_ids() -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = crate::registry::static_registry()
            .iter()
            .map(|e| e.id.clone())
            .collect();
        ids.extend(crate::free_catalog::baseline().providers.iter().map(|p| p.id.clone()));
        ids
    }

    /// Every registry/catalog provider is classified exactly once: a new
    /// provider cannot slip in unclassified, and a removed one cannot
    /// leave a stale row behind.
    #[test]
    fn every_known_provider_is_classified_exactly_once() {
        let known = known_ids();
        let mut classified = BTreeSet::new();
        for e in COVERAGE {
            assert!(classified.insert(e.provider.to_string()), "{} classified twice", e.provider);
            assert!(!e.reason.is_empty(), "{} needs a reason", e.provider);
        }
        let unclassified: Vec<_> = known.difference(&classified).collect();
        let stale: Vec<_> = classified.difference(&known).collect();
        assert!(unclassified.is_empty(), "unclassified providers: {unclassified:?}");
        assert!(stale.is_empty(), "classified ids that no longer exist: {stale:?}");
    }

    /// `Wired` means a probe or fetcher actually resolves; every other
    /// class must have neither, so the table cannot claim coverage that
    /// is not there (or hide coverage that is).
    #[test]
    fn wired_ids_resolve_and_others_do_not() {
        for e in COVERAGE {
            let wired = crate::usage_probe::probe_for(e.provider).is_some()
                || crate::upstream_quota::fetcher_for(e.provider, None).is_some();
            match e.coverage {
                QuotaCoverage::Wired => assert!(wired, "{} is Wired but resolves no probe/fetcher", e.provider),
                _ => assert!(!wired, "{} is {:?} but resolves a probe/fetcher", e.provider, e.coverage),
            }
        }
    }
}
