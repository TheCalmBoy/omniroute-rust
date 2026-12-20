//! Automatic base-URL discovery for the free-provider catalog.
//!
//! The catalog seed rows state *who claims to be free*, not where their
//! API lives: in TS OmniRoute the endpoint sits in the per-provider
//! registry, which the baseline generator never read, so most baseline
//! providers shipped without a `baseUrl`. This module fills that gap
//! from named sources only — a candidate is never guessed from a
//! hostname pattern:
//!
//! 1. own registry (`src/registry.rs` static entries),
//! 2. TS OmniRoute provider registry (`baseUrl`/`baseUrls`/`modelsUrl`/
//!    `executor`, MIT),
//! 3. mnfst `data.json` `baseUrl` (CC0, already the sync source),
//! 4. catalog evidence mining (an `evidenceUrls` entry ending in
//!    `/models` implies its root),
//! 5. models.dev `api.json` `provider.api`.
//!
//! Normalisation strips only known chat suffixes (`/chat/completions`,
//! `/messages`, `/responses`) to get the API root. Nonstandard
//! endpoints (web/CLI session executors, templated URLs) are classified
//! `executor`, never flattened into a fake OpenAI root: a base URL
//! alone cannot onboard them. Conflicts resolve by source trust order;
//! losing candidates stay in provenance as alternates.
//!
//! Verification is one unauthenticated `GET {root}/models` (or the
//! source's `modelsUrl`) — no key, no chat request — skipped for
//! ToS-avoid and executor kinds and for non-public URLs. A failed probe
//! lowers confidence and is shown; it never silently drops a sourced
//! candidate (onboarding probing with the operator's key remains
//! truth). Confidence: high = >=2 sources agree or probe
//! verified/auth-required; medium = single registry source; low =
//! single third-party listing.
//!
//! Refresh rides the existing opt-in catalog sync: discovery results
//! become overlay entries in the preview diff (see
//! `free_catalog_sync`), never a silent write. `tools/free-catalog/
//! generate.py` mirrors these sources for the shipped baseline; keep
//! the two implementations' tables (nested TS paths, executor hints,
//! ToS-avoid reasons) in sync.

use serde_json::Value;
use std::collections::BTreeMap;

use crate::free_catalog::{
    BaseUrlAlternate, BaseUrlProbe, BaseUrlProvenance, CatalogProvider,
};

/// TS OmniRoute provider registry, raw file base (MIT).
pub const TS_REGISTRY_RAW_BASE: &str =
    "https://raw.githubusercontent.com/cheaper-inference/OmniRoute/main/open-sse/config/providers/registry";
/// TS OmniRoute provider registry, human evidence link base.
pub const TS_REGISTRY_EVIDENCE_BASE: &str =
    "https://github.com/cheaper-inference/OmniRoute/blob/main/open-sse/config/providers/registry";
/// models.dev provider directory (MIT data).
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";
pub const MODELS_DEV_EVIDENCE_URL: &str = "https://models.dev/api.json";
pub const MNFST_EVIDENCE_URL: &str = "https://github.com/mnfst/awesome-free-llm-apis";
/// Where the ToS-avoid verdicts come from when no provider terms URL
/// is cited by the source.
pub const TS_TOS_EVIDENCE_URL: &str =
    "https://github.com/cheaper-inference/OmniRoute/blob/main/open-sse/config/freeTierCatalog.ts";

/// Providers whose endpoint is a web/CLI session executor, not an
/// OpenAI-compatible root (prototype run 2026-12-19). `agy` has no
/// literal endpoint at all (shared const + urlBuilder + OAuth).
pub const EXECUTOR_ONLY_IDS: &[&str] = &[
    "agy",
    "duckduckgo-web",
    "huggingchat",
    "kiro",
    "muse-spark-web",
    "t3-web",
    "vertex",
];

/// TS registry directory differs from the catalog id for these.
const TS_NESTED_PATHS: &[(&str, &str)] = &[
    ("alibaba-cn", "alibaba/cn"),
    ("agnes-cn", "agnes/cn"),
    ("glm-cn", "glm/cn"),
    ("siliconflow-cn", "siliconflow"),
];

/// Endpoint substrings that mark a nonstandard executor endpoint.
const EXECUTOR_HINTS: &[&str] = &[
    "duckchat",
    "generateAssistantResponse",
    "aiplatform.googleapis.com/v1/projects",
];

const CHAT_SUFFIXES: &[&str] = &["/chat/completions", "/messages", "/responses"];

/// Why each catalogued ToS-`avoid` provider is avoid, with the source
/// for the claim. DuckDuckGo cites its own terms; the rest are bare
/// verdicts in TS `FREE_TIER_TOS` (no provider terms URL cited there),
/// so the reason says exactly that instead of inventing terms text.
/// Mirrored in `tools/free-catalog/generate.py` (`TOS_AVOID_REASONS`).
pub fn tos_avoid_reason(provider_id: &str) -> Option<(&'static str, &'static str)> {
    let ts = TS_TOS_EVIDENCE_URL;
    Some(match provider_id {
        "duckduckgo-web" => (
            "Duck.ai terms prohibit automated querying, developing or offering AI services, and circumventing rate limits/safeguards, and there is no public API; routing duckchat through this gateway is exactly the prohibited use.",
            "https://duckduckgo.com/duckai/privacy-terms",
        ),
        "muse-spark-web" => (
            "Web-session integration (meta.ai), not a public API. TS OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms prohibit routing through a self-hosted proxy or forbid non-personal use.",
            ts,
        ),
        "t3-web" => (
            "Web-session integration (t3.chat), not a public API. TS OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms prohibit routing through a self-hosted proxy or forbid non-personal use.",
            ts,
        ),
        "agy" => (
            "Antigravity CLI OAuth session integration, not a public API. TS OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms prohibit routing through a self-hosted proxy or forbid non-personal use.",
            ts,
        ),
        "kiro" => (
            "Kiro/CodeWhisperer IDE session endpoint, not a public API. TS OmniRoute FREE_TIER_TOS classifies it avoid: providers whose terms prohibit routing through a self-hosted proxy or forbid non-personal use.",
            ts,
        ),
        "iflytek" | "nlpcloud" | "ai21" => (
            "TS OmniRoute FREE_TIER_TOS classifies it avoid (terms prohibit routing through a self-hosted proxy or forbid non-personal use); the source cites no provider terms URL, so this verdict is catalog-sourced, not independently verified.",
            ts,
        ),
        _ => return None,
    })
}

/// Does onboarding this provider need a dedicated executor rather than
/// a base URL + key? Only the known web/CLI session executors: a
/// provenance `kind: "executor"` alone can also mean a templated URL
/// the operator completes (Cloudflare `{account_id}`), which is the
/// `requiresBaseUrl` state, not executor-only.
pub fn requires_executor(provider: &CatalogProvider) -> bool {
    EXECUTOR_ONLY_IDS.contains(&provider.id.as_str())
}

/// One sourced endpoint candidate, before trust-order selection.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    /// `own-registry` | `ts-registry` | `mnfst` | `catalog-evidence` |
    /// `models.dev`.
    pub source: String,
    /// URL exactly as the source stated it.
    pub raw: String,
    /// Normalised API root (or the executor endpoint itself).
    pub root: String,
    /// `api-root` | `executor`.
    pub kind: String,
    pub evidence_url: Option<String>,
    pub models_url: Option<String>,
}

/// Normalise a stated URL to `(root, kind)`. Only http(s) URLs count;
/// only known chat suffixes are stripped; executor hints and templated
/// (`{project}`-style) URLs classify as `executor` untouched.
pub fn normalise(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches('/');
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    if url.contains('{') || EXECUTOR_HINTS.iter().any(|hint| url.contains(hint)) {
        return Some((url.to_string(), "executor".to_string()));
    }
    for suffix in CHAT_SUFFIXES {
        if let Some(root) = url.strip_suffix(suffix) {
            return Some((root.to_string(), "api-root".to_string()));
        }
    }
    Some((url.to_string(), "api-root".to_string()))
}

fn candidate(source: &str, raw: &str, evidence_url: Option<String>) -> Option<Candidate> {
    let (root, kind) = normalise(raw)?;
    Some(Candidate {
        source: source.to_string(),
        raw: raw.trim().trim_end_matches('/').to_string(),
        root,
        kind,
        evidence_url,
        models_url: None,
    })
}

/// Source 1: this gateway's own static registry.
pub fn own_registry_candidate(provider_id: &str) -> Option<Candidate> {
    let entry = crate::registry::static_registry()
        .iter()
        .find(|e| e.id == provider_id)?;
    candidate("own-registry", &entry.base_url, Some("src/registry.rs".to_string()))
}

/// TS registry directory for a catalog id (nested paths resolved).
pub fn ts_registry_path(provider_id: &str) -> &str {
    TS_NESTED_PATHS
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, path)| *path)
        .unwrap_or(provider_id)
}

/// What one TS registry `index.ts` states about a provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TsRegistryEntry {
    pub candidate: Option<Candidate>,
    pub executor: Option<String>,
    pub format: Option<String>,
    pub auth_type: Option<String>,
    /// Documented anonymous credential (AI Horde), when stated.
    pub anonymous_api_key: Option<String>,
}

/// Quoted strings (`"…"`, `'…'`, `` `…` ``) in a text fragment, in
/// order. Template literals keep their `${…}` for const expansion.
fn quoted_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if !matches!(ch, '"' | '\'' | '`') {
            continue;
        }
        let mut value = String::new();
        let mut escaped = false;
        for (_, c) in chars.by_ref() {
            if escaped {
                value.push(c);
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == ch {
                break;
            } else {
                value.push(c);
            }
        }
        let _ = start;
        out.push(value);
    }
    out
}

/// `const NAME = "value"` declarations (for template expansion).
fn ts_consts(text: &str) -> BTreeMap<String, String> {
    let mut consts = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("const ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Some(first) = quoted_strings(value).into_iter().next() {
            consts.insert(name.to_string(), first);
        }
    }
    consts
}

fn expand_consts(url: &str, consts: &BTreeMap<String, String>) -> String {
    let mut out = url.to_string();
    for (name, value) in consts {
        out = out.replace(&format!("${{{name}}}"), value);
    }
    out
}

/// First `name: "value"` string field in a TS object literal.
fn ts_field(text: &str, name: &str, consts: &BTreeMap<String, String>) -> Option<String> {
    let needle = format!("{name}:");
    let mut search_from = 0;
    while let Some(pos) = text[search_from..].find(&needle) {
        let start = search_from + pos;
        // The field name must not be the tail of a longer identifier.
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if before_ok {
            let rest = text[start + needle.len()..].trim_start();
            if rest.starts_with(['"', '\'', '`']) {
                if let Some(value) = quoted_strings(rest).into_iter().next() {
                    return Some(expand_consts(&value, consts));
                }
            }
        }
        search_from = start + needle.len();
    }
    None
}

/// All `baseUrl`/`baseUrls` values in a TS registry file, consts
/// expanded, http(s) only, in file order. Spread/shared-const arrays
/// (`baseUrls: [...SHARED]`) yield nothing — that is the `agy` case,
/// classified executor via its `executor` field instead.
fn ts_base_urls(text: &str, consts: &BTreeMap<String, String>) -> Vec<String> {
    let mut urls = Vec::new();
    for name in ["baseUrls", "baseUrl"] {
        let needle = format!("{name}:");
        let mut search_from = 0;
        while let Some(pos) = text[search_from..].find(&needle) {
            let start = search_from + pos;
            let before_ok = text[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            search_from = start + needle.len();
            if !before_ok {
                continue;
            }
            let rest = text[start + needle.len()..].trim_start();
            let fragment = if let Some(array) = rest.strip_prefix('[') {
                match array.find(']') {
                    Some(end) => &array[..end],
                    None => array,
                }
            } else {
                rest
            };
            for value in quoted_strings(fragment) {
                let expanded = expand_consts(&value, consts);
                if expanded.starts_with("http") && !urls.contains(&expanded) {
                    urls.push(expanded);
                }
                if !rest.starts_with('[') {
                    break; // single-value field: first string only
                }
            }
        }
        if !urls.is_empty() {
            break;
        }
    }
    urls
}

/// Source 2: parse one TS OmniRoute registry `index.ts`.
pub fn parse_ts_registry(text: &str, evidence_url: &str) -> TsRegistryEntry {
    let consts = ts_consts(text);
    let executor = ts_field(text, "executor", &consts);
    let models_url = ts_field(text, "modelsUrl", &consts)
        .filter(|u| u.starts_with("http"));
    let mut entry = TsRegistryEntry {
        candidate: None,
        executor: executor.clone(),
        format: ts_field(text, "format", &consts),
        auth_type: ts_field(text, "authType", &consts),
        anonymous_api_key: ts_field(text, "anonymousApiKey", &consts),
    };
    if let Some(raw) = ts_base_urls(text, &consts).into_iter().next() {
        if let Some(mut cand) = candidate("ts-registry", &raw, Some(evidence_url.to_string())) {
            // A named executor with a plain chat-completions URL is
            // still an OpenAI root (header/auth quirks only); only a
            // nonstandard endpoint is executor-only.
            let plain_chat = raw
                .trim_end_matches('/')
                .ends_with("/chat/completions")
                || raw.trim_end_matches('/').ends_with("/messages");
            if cand.kind == "api-root"
                && !plain_chat
                && executor
                    .as_deref()
                    .is_some_and(|e| !matches!(e, "default" | "openai"))
            {
                cand.kind = "executor".to_string();
            }
            cand.models_url = models_url;
            entry.candidate = Some(cand);
        }
    }
    entry
}

/// Source 3: mnfst `data.json` baseUrls, keyed by catalog provider id
/// via the caller's name mapping (the sync module owns `MNFST_IDS`).
pub fn mnfst_candidates(
    data: &Value,
    id_for_name: impl Fn(&str) -> String,
) -> BTreeMap<String, Candidate> {
    let mut out = BTreeMap::new();
    for entry in data.get("providers").and_then(Value::as_array).into_iter().flatten() {
        let (Some(name), Some(base_url)) = (
            entry.get("name").and_then(Value::as_str),
            entry.get("baseUrl").and_then(Value::as_str),
        ) else {
            continue;
        };
        if let Some(cand) = candidate("mnfst", base_url, Some(MNFST_EVIDENCE_URL.to_string())) {
            out.insert(id_for_name(name), cand);
        }
    }
    out
}

/// Source 5: models.dev `api.json` `provider.api`, keyed by id.
pub fn models_dev_candidates(data: &Value) -> BTreeMap<String, Candidate> {
    let mut out = BTreeMap::new();
    if let Some(providers) = data.as_object() {
        for (id, provider) in providers {
            if let Some(api) = provider.get("api").and_then(Value::as_str) {
                if let Some(cand) =
                    candidate("models.dev", api, Some(MODELS_DEV_EVIDENCE_URL.to_string()))
                {
                    out.insert(id.clone(), cand);
                }
            }
        }
    }
    out
}

/// Source 4: an evidence URL ending in `/models` implies its root.
pub fn evidence_candidate(provider: &CatalogProvider) -> Option<Candidate> {
    for url in &provider.evidence_urls {
        let trimmed = url.trim().trim_end_matches('/');
        if let Some(root) = trimmed.strip_suffix("/models") {
            if root.starts_with("http") {
                return Some(Candidate {
                    source: "catalog-evidence".to_string(),
                    raw: trimmed.to_string(),
                    root: root.to_string(),
                    kind: "api-root".to_string(),
                    evidence_url: Some(trimmed.to_string()),
                    models_url: Some(trimmed.to_string()),
                });
            }
        }
    }
    None
}

/// The discovery verdict for one provider: endpoint (absent only for
/// executor-only providers with no literal URL), provenance, and any
/// documented anonymous credential.
#[derive(Clone, Debug, PartialEq)]
pub struct Discovery {
    pub provider_id: String,
    pub base_url: Option<String>,
    pub provenance: BaseUrlProvenance,
    pub anonymous_api_key: Option<String>,
}

/// Select the winning candidate (input is in trust order), score
/// confidence, and keep losing roots as alternates. With no candidate
/// at all, a named TS executor (or a known executor-only id) still
/// yields an executor verdict with no URL — the honest state is
/// "executor required", not "operator must supply a base URL".
pub fn choose(
    provider: &CatalogProvider,
    candidates: Vec<Candidate>,
    executor_hint: Option<&str>,
    probe: Option<BaseUrlProbe>,
    verified_at: Option<i64>,
) -> Option<Discovery> {
    let mut chosen = candidates
        .iter()
        .find(|c| c.kind == "api-root")
        .or_else(|| candidates.first())
        .cloned();
    // A templated candidate extending the chosen root (Cloudflare:
    // TS states the dynamic prefix `.../accounts`, mnfst the full
    // `.../accounts/{account_id}/ai/run`) is the honest endpoint:
    // the prefix alone would onboard a broken root, the template
    // tells the operator exactly what to complete.
    if let Some(root) = chosen.as_ref().filter(|c| !c.raw.contains('{')) {
        if let Some(templated) = candidates.iter().find(|c| {
            c.kind == "executor"
                && c.raw.contains('{')
                && c.raw.starts_with(&format!("{}/", root.root))
        }) {
            chosen = Some(templated.clone());
        }
    }
    let Some(chosen) = chosen else {
        if executor_hint.is_some() || EXECUTOR_ONLY_IDS.contains(&provider.id.as_str()) {
            return Some(Discovery {
                provider_id: provider.id.clone(),
                base_url: None,
                provenance: BaseUrlProvenance {
                    source: "ts-registry".to_string(),
                    confidence: "medium".to_string(),
                    verified_at: None,
                    kind: "executor".to_string(),
                    evidence_url: Some(format!(
                        "{TS_REGISTRY_EVIDENCE_BASE}/{}/index.ts",
                        ts_registry_path(&provider.id)
                    )),
                    probe: Some(BaseUrlProbe {
                        outcome: "skipped".to_string(),
                        status: None,
                    }),
                    alternates: Vec::new(),
                },
                anonymous_api_key: None,
            });
        }
        return None;
    };

    let agreeing_sources: Vec<&str> = candidates
        .iter()
        .filter(|c| c.root == chosen.root && c.kind == chosen.kind)
        .map(|c| c.source.as_str())
        .collect();
    let probe_outcome = probe.as_ref().map(|p| p.outcome.as_str());
    let confidence = if agreeing_sources.len() >= 2
        || matches!(probe_outcome, Some("verified-models" | "auth-required"))
    {
        "high"
    } else if matches!(chosen.source.as_str(), "own-registry" | "ts-registry") {
        "medium"
    } else {
        "low"
    };
    let mut alternates: Vec<BaseUrlAlternate> = Vec::new();
    for cand in &candidates {
        if cand.root != chosen.root
            && !alternates
                .iter()
                .any(|a| a.source == cand.source && a.root == cand.root)
        {
            alternates.push(BaseUrlAlternate {
                source: cand.source.clone(),
                root: cand.root.clone(),
                kind: cand.kind.clone(),
            });
        }
    }
    Some(Discovery {
        provider_id: provider.id.clone(),
        base_url: Some(chosen.root.clone()),
        provenance: BaseUrlProvenance {
            source: chosen.source.clone(),
            confidence: confidence.to_string(),
            verified_at: if probe_outcome == Some("skipped") {
                None
            } else {
                verified_at
            },
            kind: chosen.kind.clone(),
            evidence_url: chosen.evidence_url.clone(),
            probe,
            alternates,
        },
        anonymous_api_key: None,
    })
}

/// Classify one unauthenticated probe response.
pub fn classify_probe(status: u16, body: &str) -> BaseUrlProbe {
    let outcome = match status {
        200..=299 => {
            let models = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|doc| {
                    doc.get("data")
                        .and_then(Value::as_array)
                        .map(|data| data.len())
                })
                .unwrap_or(0);
            if models > 0 {
                "verified-models"
            } else {
                "responds-200"
            }
        }
        401 | 403 => "auth-required",
        other => return BaseUrlProbe {
            outcome: format!("http-{other}"),
            status: Some(other),
        },
    };
    BaseUrlProbe {
        outcome: outcome.to_string(),
        status: Some(status),
    }
}

/// One unauthenticated `GET {root}/models` (or the source's
/// `modelsUrl`). No key, no chat request. Non-public URLs (a local
/// registry endpoint) are skipped, never probed.
pub async fn probe_candidate(candidate: &Candidate) -> BaseUrlProbe {
    let skipped = || BaseUrlProbe {
        outcome: "skipped".to_string(),
        status: None,
    };
    if candidate.kind != "api-root" {
        return skipped();
    }
    let url = candidate
        .models_url
        .clone()
        .unwrap_or_else(|| format!("{}/models", candidate.root.trim_end_matches('/')));
    if crate::server::providers_admin::validate_base_url(
        &url,
        crate::server::providers_admin::SsrfPolicy::PublicOnly,
    )
    .is_err()
    {
        return skipped();
    }
    let client = crate::model_catalog::client_for(&url);
    let response = client
        .get(&url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("omniroute-rust/", env!("CARGO_PKG_VERSION")),
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await;
    match response {
        Ok(response) => {
            let status = response.status().as_u16();
            let body =
                crate::upstream::executor::read_response_text_capped(response, 64 * 1024)
                    .await
                    .unwrap_or_default();
            classify_probe(status, &body)
        }
        Err(_) => BaseUrlProbe {
            outcome: "unreachable".to_string(),
            status: None,
        },
    }
}

async fn fetch_text(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
) -> Result<Option<String>, String> {
    let response = client
        .get(url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("omniroute-rust/", env!("CARGO_PKG_VERSION")),
        )
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("fetch {url}: HTTP {}", response.status()));
    }
    let text = crate::upstream::executor::read_response_text_capped(response, limit)
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    Ok(Some(text))
}

/// Run the full pipeline for `providers`: fetch TS registry +
/// models.dev (mnfst data is the caller's, already fetched for sync),
/// merge candidates in trust order, probe chosen api-roots (skipping
/// ToS-avoid and executor kinds), and return verdicts by provider id.
/// Source failures degrade to warnings — discovery enriches the sync
/// preview, it never blocks it.
pub async fn discover_all(
    providers: &[CatalogProvider],
    mnfst_data: Option<&Value>,
    mnfst_id_for_name: impl Fn(&str) -> String + Sync,
) -> (BTreeMap<String, Discovery>, Vec<String>) {
    use futures::stream::{self, StreamExt};

    let mut warnings = Vec::new();
    let mnfst = mnfst_data
        .map(|data| mnfst_candidates(data, &mnfst_id_for_name))
        .unwrap_or_default();

    let client = crate::model_catalog::client_for(MODELS_DEV_URL);
    let models_dev = match fetch_text(
        &client,
        MODELS_DEV_URL,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await
    {
        Ok(Some(text)) => match serde_json::from_str::<Value>(&text) {
            Ok(doc) => models_dev_candidates(&doc),
            Err(e) => {
                warnings.push(format!("models.dev discovery source unavailable: {e}"));
                BTreeMap::new()
            }
        },
        Ok(None) => BTreeMap::new(),
        Err(e) => {
            warnings.push(format!("models.dev discovery source unavailable: {e}"));
            BTreeMap::new()
        }
    };

    // TS registry files, bounded concurrency; a 404 just means the
    // provider is not in the TS registry (mnfst/manual-only entries).
    let provider_ids: Vec<String> = providers.iter().map(|p| p.id.clone()).collect();
    let ts_results: Vec<(String, Result<Option<TsRegistryEntry>, String>)> =
        stream::iter(provider_ids.into_iter().map(|id| {
            let client = client.clone();
            async move {
                let path = ts_registry_path(&id);
                let url = format!("{TS_REGISTRY_RAW_BASE}/{path}/index.ts");
                let evidence = format!("{TS_REGISTRY_EVIDENCE_BASE}/{path}/index.ts");
                let result = fetch_text(&client, &url, 4 * 1024 * 1024)
                    .await
                    .map(|text| text.map(|t| parse_ts_registry(&t, &evidence)));
                (id, result)
            }
        }))
        .buffer_unordered(16)
        .collect()
        .await;
    let mut ts_by_id: BTreeMap<String, TsRegistryEntry> = BTreeMap::new();
    let mut ts_errors = 0usize;
    for (id, result) in ts_results {
        match result {
            Ok(Some(entry)) => {
                ts_by_id.insert(id, entry);
            }
            Ok(None) => {}
            Err(_) => ts_errors += 1,
        }
    }
    if ts_errors > 0 {
        warnings.push(format!(
            "TS registry discovery source failed for {ts_errors} provider(s); continuing with the remaining sources"
        ));
    }

    // Assemble candidates in trust order and pick the probe target.
    struct Pending {
        provider: CatalogProvider,
        candidates: Vec<Candidate>,
        executor_hint: Option<String>,
        anonymous_api_key: Option<String>,
        probe_target: Option<Candidate>,
    }
    let mut pending: Vec<Pending> = Vec::new();
    for provider in providers {
        let mut candidates: Vec<Candidate> = Vec::new();
        if let Some(cand) = own_registry_candidate(&provider.id) {
            candidates.push(cand);
        }
        let ts = ts_by_id.get(&provider.id);
        if let Some(cand) = ts.and_then(|t| t.candidate.clone()) {
            candidates.push(cand);
        }
        if let Some(cand) = mnfst.get(&provider.id) {
            candidates.push(cand.clone());
        }
        if let Some(cand) = evidence_candidate(provider) {
            candidates.push(cand);
        }
        if let Some(cand) = models_dev.get(&provider.id) {
            candidates.push(cand.clone());
        }
        let probe_target = candidates
            .iter()
            .find(|c| c.kind == "api-root")
            .filter(|_| provider.tos.as_deref() != Some("avoid"))
            .cloned();
        pending.push(Pending {
            provider: provider.clone(),
            candidates,
            executor_hint: ts.and_then(|t| t.executor.clone()),
            anonymous_api_key: ts.and_then(|t| t.anonymous_api_key.clone()),
            probe_target,
        });
    }

    let verified_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .ok();
    let probe_jobs: Vec<(String, Option<Candidate>)> = pending
        .iter()
        .map(|item| (item.provider.id.clone(), item.probe_target.clone()))
        .collect();
    let probes: Vec<(String, BaseUrlProbe)> = stream::iter(probe_jobs.into_iter().map(|(id, target)| {
        async move {
            let probe = match &target {
                Some(candidate) => probe_candidate(candidate).await,
                None => BaseUrlProbe {
                    outcome: "skipped".to_string(),
                    status: None,
                },
            };
            (id, probe)
        }
    }))
    .buffer_unordered(16)
    .collect()
    .await;
    let probe_by_id: BTreeMap<String, BaseUrlProbe> = probes.into_iter().collect();

    let mut discoveries = BTreeMap::new();
    for item in pending {
        let probe = probe_by_id.get(&item.provider.id).cloned();
        if let Some(mut discovery) = choose(
            &item.provider,
            item.candidates,
            item.executor_hint.as_deref(),
            probe,
            verified_at,
        ) {
            discovery.anonymous_api_key = item.anonymous_api_key;
            discoveries.insert(item.provider.id.clone(), discovery);
        }
    }
    (discoveries, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str) -> CatalogProvider {
        CatalogProvider {
            id: id.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn normalise_strips_only_known_chat_suffixes() {
        assert_eq!(
            normalise("https://api.example.com/v1/chat/completions"),
            Some(("https://api.example.com/v1".into(), "api-root".into()))
        );
        assert_eq!(
            normalise("https://api.example.com/v1/messages/"),
            Some(("https://api.example.com/v1".into(), "api-root".into()))
        );
        assert_eq!(
            normalise("https://api.example.com/v1"),
            Some(("https://api.example.com/v1".into(), "api-root".into()))
        );
        // Executor endpoints are classified, never flattened.
        assert_eq!(
            normalise("https://duck.ai/duckchat/v1/chat"),
            Some(("https://duck.ai/duckchat/v1/chat".into(), "executor".into()))
        );
        assert_eq!(
            normalise("https://us-central1-aiplatform.googleapis.com/v1/projects/{project}"),
            Some((
                "https://us-central1-aiplatform.googleapis.com/v1/projects/{project}".into(),
                "executor".into()
            ))
        );
        assert_eq!(normalise("not-a-url"), None);
        assert_eq!(normalise("ftp://example.com/v1"), None);
    }

    #[test]
    fn ts_registry_parsing_expands_consts_and_classifies_executors() {
        let text = r#"
            const API_ROOT = "https://api.example.com";
            export const exampleProvider = {
              id: "example",
              baseUrl: `${API_ROOT}/v1/chat/completions`,
              modelsUrl: "https://api.example.com/v1/models",
              anonymousApiKey: "0000000000",
            };
        "#;
        let entry = parse_ts_registry(text, "evidence");
        let cand = entry.candidate.unwrap();
        assert_eq!(cand.root, "https://api.example.com/v1");
        assert_eq!(cand.kind, "api-root");
        assert_eq!(cand.models_url.as_deref(), Some("https://api.example.com/v1/models"));
        assert_eq!(entry.anonymous_api_key.as_deref(), Some("0000000000"));

        // Nested-path provider shape: baseUrls array.
        let text = r#"export const p = { baseUrls: ["https://a.example.com/v1", "https://b.example.com/v1"] };"#;
        let entry = parse_ts_registry(text, "evidence");
        assert_eq!(entry.candidate.unwrap().root, "https://a.example.com/v1");

        // Named executor + nonstandard endpoint: executor-only.
        let text = r#"export const p = { executor: "duckduckgo-web", baseUrl: "https://duck.ai/duckchat/v1/chat" };"#;
        let entry = parse_ts_registry(text, "evidence");
        assert_eq!(entry.candidate.unwrap().kind, "executor");

        // Named executor + plain chat URL: still an OpenAI root.
        let text = r#"export const p = { executor: "quirky", baseUrl: "https://api.example.com/v1/chat/completions" };"#;
        let entry = parse_ts_registry(text, "evidence");
        assert_eq!(entry.candidate.unwrap().kind, "api-root");

        // Shared-const spread (agy): no literal candidate, executor hint kept.
        let text = r#"export const p = { executor: "antigravity", baseUrls: [...SHARED_BASE_URLS], authType: "oauth" };"#;
        let entry = parse_ts_registry(text, "evidence");
        assert!(entry.candidate.is_none());
        assert_eq!(entry.executor.as_deref(), Some("antigravity"));
    }

    #[test]
    fn choose_resolves_conflicts_by_trust_and_keeps_alternates() {
        let own = candidate("own-registry", "https://api.example.com/v1", None).unwrap();
        let dev = candidate("models.dev", "https://api.example.com", None).unwrap();
        let discovery = choose(
            &provider("example"),
            vec![own, dev],
            None,
            Some(BaseUrlProbe { outcome: "auth-required".into(), status: Some(401) }),
            Some(1_700_000_000),
        )
        .unwrap();
        assert_eq!(discovery.base_url.as_deref(), Some("https://api.example.com/v1"));
        assert_eq!(discovery.provenance.source, "own-registry");
        assert_eq!(discovery.provenance.confidence, "high", "probe auth-required");
        assert_eq!(discovery.provenance.verified_at, Some(1_700_000_000));
        assert_eq!(discovery.provenance.alternates.len(), 1);
        assert_eq!(discovery.provenance.alternates[0].source, "models.dev");

        // Two agreeing sources are high even without a probe.
        let ts = candidate("ts-registry", "https://api.example.com/v1/chat/completions", None).unwrap();
        let mn = candidate("mnfst", "https://api.example.com/v1", None).unwrap();
        let discovery = choose(&provider("example"), vec![ts, mn], None, None, None).unwrap();
        assert_eq!(discovery.provenance.confidence, "high");

        // Single third-party listing is low; single registry is medium.
        let dev = candidate("models.dev", "https://api.example.com/v1", None).unwrap();
        let discovery = choose(&provider("example"), vec![dev], None, None, None).unwrap();
        assert_eq!(discovery.provenance.confidence, "low");
        let ts = candidate("ts-registry", "https://api.example.com/v1", None).unwrap();
        let discovery = choose(&provider("example"), vec![ts], None, None, None).unwrap();
        assert_eq!(discovery.provenance.confidence, "medium");
    }

    #[test]
    fn choose_executor_only_and_unknown() {
        // agy: no candidate, executor hint -> executor verdict, no URL.
        let discovery = choose(&provider("agy"), vec![], Some("antigravity"), None, None).unwrap();
        assert!(discovery.base_url.is_none());
        assert_eq!(discovery.provenance.kind, "executor");

        // Truly unknown provider: no verdict, never a guessed URL.
        assert!(choose(&provider("mystery"), vec![], None, None, None).is_none());

        // Executor candidate beats nothing, api-root beats executor.
        let exec = candidate("ts-registry", "https://duck.ai/duckchat/v1/chat", None).unwrap();
        let discovery = choose(&provider("duckduckgo-web"), vec![exec], None, None, None).unwrap();
        assert_eq!(discovery.provenance.kind, "executor");
        assert!(requires_executor(&CatalogProvider {
            id: "duckduckgo-web".into(),
            base_url_provenance: Some(discovery.provenance.clone()),
            ..Default::default()
        }));
    }

    #[test]
    fn choose_templated_url_beats_dynamic_prefix() {
        // Cloudflare shape: TS dynamic prefix vs mnfst templated URL.
        let ts = candidate(
            "ts-registry",
            "https://api.cloudflare.com/client/v4/accounts",
            None,
        )
        .unwrap();
        let mn = candidate(
            "mnfst",
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run",
            None,
        )
        .unwrap();
        let discovery = choose(&provider("cloudflare-ai"), vec![ts, mn], None, None, None).unwrap();
        assert_eq!(
            discovery.base_url.as_deref(),
            Some("https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run")
        );
        assert_eq!(discovery.provenance.kind, "executor");
        // Templated != executor-only: operator completes the URL.
        assert!(!requires_executor(&provider("cloudflare-ai")));
        assert!(requires_executor(&provider("duckduckgo-web")));
    }

    #[test]
    fn evidence_mining_and_probe_classification() {
        let mut p = provider("bee");
        p.evidence_urls = vec![
            "https://example.com/pricing".into(),
            "https://api.example.com/v1/models".into(),
        ];
        let cand = evidence_candidate(&p).unwrap();
        assert_eq!(cand.root, "https://api.example.com/v1");
        assert_eq!(cand.source, "catalog-evidence");

        assert_eq!(
            classify_probe(200, r#"{"data":[{"id":"m1"}]}"#).outcome,
            "verified-models"
        );
        assert_eq!(classify_probe(200, "<html>hi</html>").outcome, "responds-200");
        assert_eq!(classify_probe(401, "").outcome, "auth-required");
        assert_eq!(classify_probe(404, "").outcome, "http-404");
    }

    #[test]
    fn tos_avoid_reasons_cover_the_catalogued_avoid_set() {
        for id in [
            "duckduckgo-web", "muse-spark-web", "agy", "iflytek", "kiro", "nlpcloud",
            "t3-web", "ai21",
        ] {
            let (reason, evidence) = tos_avoid_reason(id).unwrap_or_else(|| panic!("{id}"));
            assert!(!reason.is_empty() && evidence.starts_with("https://"), "{id}");
        }
        assert!(tos_avoid_reason("groq").is_none());
    }
}
