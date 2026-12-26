//! Shared gateway state (single instance behind `Arc` in the axum server).

use crate::config::Config;
use crate::errors::ApiError;
use crate::registry::Registry;
use crate::router::circuit::CircuitStore;
use crate::router::rate::RateLimiter;
use crate::upstream::egress::{EgressThrottles, ProxyPool};
use crate::upstream::executor::UpstreamClient;
use std::sync::RwLock;

/// One account of a provider: a single credential pair plus the identity the
/// dashboard shows.
///
/// A provider may carry several accounts. Routing still keys on
/// `provider/model`, but *which* credential serves the request is now a
/// per-request decision (round-robin over accounts, skipping any account whose
/// own cooldown is running). Each account keeps its own failure state so one
/// exhausted key cannot park its siblings.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountCredential {
    /// Managed connection id (`conn-…`). Empty for a config/env credential.
    pub connection_id: String,
    /// Operator-visible name; falls back to the connection id.
    pub name: String,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub api_type: Option<String>,
    /// `_omnirouteForceResponsesUpstream` — serve this connection over the
    /// native `/responses` surface even when `api_type` would pick chat.
    pub force_responses_upstream: Option<bool>,
    /// Optional sanitized custom chat path (`psd.chatPath` parity) for
    /// compatible-family accounts. Applied by `build_upstream_request`.
    pub chat_path: Option<String>,
    /// Optional proxy egress for this account (`http://`, `socks5://` or
    /// `socks5h://`; see `crate::upstream::egress::Egress`). A proxy
    /// tunnels this account's traffic through it, which moves the account onto that
    /// exit's upstream quota bucket. `None` keeps the direct dial this gateway
    /// has always used.
    pub proxy_url: Option<String>,
    /// Operator-designated free account (see
    /// `ProviderConnection::free_lane_account`): the only managed
    /// credentials the OpenCode free lane may impersonate with.
    pub free_lane_account: bool,
}

impl std::fmt::Debug for AccountCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountCredential")
            .field("connection_id", &self.connection_id)
            .field("name", &self.name)
            .field("has_api_key", &self.api_key.is_some())
            .field("base_url", &self.base_url)
            .field(
                "proxy_url",
                &self
                    .proxy_url
                    .as_deref()
                    .map(crate::upstream::egress::mask_proxy_url),
            )
            .finish_non_exhaustive()
    }
}

impl AccountCredential {
    /// Circuit-store key for this account. `provider` alone would let one
    /// exhausted key park every sibling, which is exactly the bug this type
    /// exists to avoid.
    pub fn circuit_key(&self, provider: &str) -> String {
        if self.connection_id.is_empty() {
            provider.to_string()
        } else {
            format!("{provider}#{}", self.connection_id)
        }
    }

    /// Quota-tracker account key for this account: the bare connection id,
    /// which is what the dashboard's per-account overrides, usage rows, and
    /// reset all key on (the tracker already namespaces counters by
    /// provider). An unmanaged credential has no connection id, so the
    /// provider id stands in — the same key dispatch uses when no managed
    /// accounts exist, so the two never share a counter.
    pub fn quota_key(&self, provider: &str) -> String {
        if self.connection_id.is_empty() {
            provider.to_string()
        } else {
            self.connection_id.clone()
        }
    }

    /// How the dashboard/log should refer to this account.
    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.connection_id.is_empty() {
            self.connection_id.clone()
        } else {
            "default".to_string()
        }
    }
}

/// Bounded route label for ops aggregation: resource-id passthroughs
/// (`batches/{id}`, `files/{id}/content`, `videos/{id}`,
/// `uploads/{id}/parts`, with or without the `/v1/` prefix) collapse
/// the caller-supplied id to `{id}`. Without this every distinct
/// file/batch/video/upload id minted its own endpoint/model label in
/// the request log, history and `/v1/stats` route table — unbounded
/// cardinality (and the raw id persisted as a metric label). Only a
/// known literal suffix survives; anything else is dropped rather
/// than carried into the label. All other routes pass through.
pub fn route_label(route: &str) -> String {
    let (prefix, rest) = match route.strip_prefix("/v1/") {
        Some(rest) => ("/v1/", rest),
        None => ("", route),
    };
    let mut parts = rest.split('/');
    let resource = parts.next().unwrap_or("");
    if !matches!(resource, "batches" | "files" | "videos" | "uploads") {
        return route.to_string();
    }
    let Some(id) = parts.next().filter(|id| !id.is_empty()) else {
        return route.to_string();
    };
    // Literal sub-routes, not ids: video creation must not merge
    // into the per-video poll route.
    if resource == "videos" && id == "generations" {
        return route.to_string();
    }
    match parts.next() {
        Some(suffix @ ("content" | "cancel" | "parts" | "complete")) if parts.next().is_none() => {
            format!("{prefix}{resource}/{{id}}/{suffix}")
        }
        _ => format!("{prefix}{resource}/{{id}}"),
    }
}

/// [`route_label`] for a `provider/<surface>` model label: the
/// passthrough label is `provider/files/{id}` etc., so the resource
/// is the second segment, not the first. Labels whose second segment
/// is not a resource-id surface pass through unchanged.
pub fn model_label(label: &str) -> String {
    match label.split_once('/') {
        Some((provider, rest)) => {
            let templated = route_label(rest);
            if templated == rest {
                label.to_string()
            } else {
                format!("{provider}/{templated}")
            }
        }
        None => label.to_string(),
    }
}

/// One request-log entry (dashboard/logs view).
#[derive(Debug, Clone, serde::Serialize)]
pub struct RequestLogEntry {
    /// Stable row identity (`<boot_ms>-<seq>`, or the import source key
    /// for imported rows): the same value in the ring, the durable
    /// history and every `/v1/logs` page, so a client can key rows and
    /// dedupe across polls. Assigned by `log_request`; empty only on
    /// rows constructed outside that funnel (tests, legacy shapes).
    #[serde(default)]
    pub id: String,
    pub ts_ms: u128,
    /// The model string the *client* asked for. When it named a combo this
    /// is the combo's name, not a model — the one that actually served is
    /// `routed_model`.
    pub model: String,
    /// The combo this request resolved through, when it resolved through one.
    #[serde(default)]
    pub combo: Option<String>,
    /// True once the writer has asserted what `combo` means — including
    /// "none": a plain `provider/model` request has no combo. Without this,
    /// a fresh `combo: None` row is indistinguishable from one written before
    /// the field existed, and the legacy model-based match would attribute
    /// plain traffic to whichever combo happens to name that model.
    #[serde(default)]
    pub combo_known: bool,
    /// The concrete `provider/model` that served the request, distinct from
    /// `model` whenever a combo was involved.
    #[serde(default)]
    pub routed_model: Option<String>,
    pub provider: Option<String>,
    /// The account (connection name) that served the request, when the provider
    /// carries managed accounts. Without it an idle account is invisible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Display name of the dashboard API key that authenticated the caller
    /// (or the static master key). This is the downstream requester, not the
    /// upstream provider account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    /// Dashboard API-key id that admitted the request, for spend
    /// attribution and `noLog`. Internal: never serialized to the log API
    /// or history (the display name above is the public identity).
    #[serde(skip)]
    pub api_key_id: Option<String>,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub client_ip: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    pub tokens_saved: i64,
    pub compressed: bool,
    /// real upstream usage (0 when the provider reported none)
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    /// Prompt tokens the provider billed as a cache read. 0 means the provider
    /// reported no caching for this request (or does not report it at all) —
    /// the dashboard renders that as "—", never as "zero cached".
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Prompt tokens this request wrote into the provider's cache.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Reasoning tokens, already included in `completion_tokens`.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Provider-reported neurons (Cloudflare), 0 when not reported.
    #[serde(default)]
    pub neurons: f64,
    /// true when the client asked for a stream
    #[serde(default)]
    pub stream: bool,
    /// Why this account was selected (smart-selection reason code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_reason: Option<String>,
    /// Whether the serving attempt was a fallback: an earlier candidate
    /// in the chain was skipped, gated or failed, a sibling account or
    /// free-lane credential rotated in, or the same candidate was
    /// retried/probed before this attempt served. `None` = unknown
    /// (legacy/imported rows, passthrough surfaces, nothing served) —
    /// never rendered as `false`. Serialized in `/v1/logs` rows only
    /// when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fallback: Option<bool>,
    /// Inbound correlation id (`x-request-id` / minted `req_...`):
    /// the same value the client saw in the response header/error
    /// body and the access log line. Empty on imported/legacy rows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
}

/// Cumulative counters for one `(combo, routed model)` pair.
///
/// The request log is a 500-entry ring: once more traffic than that has passed,
/// older rows rotate out and anything derived from a snapshot silently stops
/// counting them. These counters are appended to on every write and never
/// truncated, so the combo-health page reports a true cumulative figure for the
/// lifetime of the process.
#[derive(Debug, Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ModelAggregate {
    pub requests: u64,
    pub errors: u64,
    /// Sum of `latency_ms`, so the average survives ring rotation too.
    pub latency_total: u64,
}

impl ModelAggregate {
    fn record(&mut self, status: u16, latency_ms: u64) {
        self.requests = self.requests.saturating_add(1);
        if status >= 400 {
            self.errors = self.errors.saturating_add(1);
        }
        self.latency_total = self.latency_total.saturating_add(latency_ms);
    }
}

/// Token usage reported by an upstream provider.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenUsage {
    pub prompt: u64,
    pub completion: u64,
    /// Prompt tokens the provider served from its own cache, billed cheaper
    /// than fresh input. OpenAI reports `usage.prompt_tokens_details.cached_tokens`,
    /// Anthropic `usage.cache_read_input_tokens`, Gemini
    /// `usageMetadata.cachedContentTokenCount`. Zero when the provider does not
    /// report caching, which is why every reader treats 0 as "not reported".
    pub cache_read: u64,
    /// Prompt tokens written into the provider's cache by this request.
    /// Only Anthropic reports it (`usage.cache_creation_input_tokens`).
    pub cache_write: u64,
    /// Reasoning tokens, a subset of `completion` on reasoning models
    /// (`usage.completion_tokens_details.reasoning_tokens`).
    pub reasoning: u64,
    /// Provider-reported metered units for this response (Cloudflare
    /// Workers AI `usage.neurons`). 0 = not reported.
    pub neurons: f64,
}

impl TokenUsage {
    pub fn is_zero(&self) -> bool {
        self.prompt == 0 && self.completion == 0
    }
}

/// Pull usage out of any provider's response shape.
///
/// The cache counters ride along with the totals: a provider that reports
/// caching puts them in a nested object, and dropping them here is what kept
/// the dashboard from showing a cache column.
fn sanitize_usage(mut u: TokenUsage) -> TokenUsage {
    // Sub-counters cannot exceed their totals; neurons are finite and
    // non-negative. A fabricated/partial usage must not poison sums.
    u.cache_read = u.cache_read.min(u.prompt);
    u.cache_write = u.cache_write.min(u.prompt);
    u.reasoning = u.reasoning.min(u.completion);
    if !u.neurons.is_finite() || u.neurons < 0.0 {
        u.neurons = 0.0;
    }
    u.neurons = u.neurons.min(1e12);
    u
}

pub fn usage_from_value(v: &serde_json::Value) -> TokenUsage {
    sanitize_usage(usage_from_value_raw(v))
}

fn usage_from_value_raw(v: &serde_json::Value) -> TokenUsage {
    // Coerce float/string usage some providers emit, clamp negatives and
    // absurd magnitudes: discarding a float usage under-billed ~59x, and
    // a verbatim u64::MAX poisoned every aggregate it touched.
    let num = |x: &serde_json::Value| -> u64 {
        const MAX_USAGE_TOKENS: u64 = 100_000_000;
        let value = x
            .as_u64()
            .or_else(|| x.as_i64().map(|i| i.max(0) as u64))
            .or_else(|| {
                x.as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f as u64)
            })
            .or_else(|| {
                x.as_str()
                    .and_then(|text| text.trim().parse::<f64>().ok())
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f as u64)
            })
            .unwrap_or(0);
        value.min(MAX_USAGE_TOKENS)
    };
    let get =
        |obj: &serde_json::Value, key: &str| num(obj.get(key).unwrap_or(&serde_json::Value::Null));
    // openai / openai-compatible
    if let Some(u) = v.get("usage") {
        let prompt = get(u, "prompt_tokens");
        let completion = get(u, "completion_tokens");
        if prompt > 0 || completion > 0 {
            let details = u
                .get("prompt_tokens_details")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let comp_details = u
                .get("completion_tokens_details")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            // DeepSeek reports cache hits at the top level of `usage` rather than
            // inside `prompt_tokens_details`, and it is the provider this gateway
            // sees most traffic from, so accept both spellings.
            let cached = get(&details, "cached_tokens").max(get(u, "prompt_cache_hit_tokens"));
            return TokenUsage {
                prompt,
                completion,
                cache_read: cached,
                cache_write: get(&details, "cache_creation_tokens"),
                reasoning: get(&comp_details, "reasoning_tokens"),
                neurons: u.get("neurons").and_then(|n| n.as_f64()).unwrap_or(0.0),
            };
        }
        // anthropic naming: input_tokens is the *fresh* leg only; cache
        // reads/writes are additional prompt tokens. Prompt must carry
        // all three or quota under-counts and cost_usd (which subtracts
        // cache_read from prompt) under-bills the fresh leg too.
        let input = get(u, "input_tokens");
        let output = get(u, "output_tokens");
        if input > 0 || output > 0 {
            let cache_read = get(u, "cache_read_input_tokens");
            let cache_write = get(u, "cache_creation_input_tokens");
            return TokenUsage {
                prompt: input.saturating_add(cache_read).saturating_add(cache_write),
                completion: output,
                cache_read,
                cache_write,
                reasoning: 0,
                neurons: 0.0,
            };
        }
        // Transcription duration usage: seconds are the billed unit.
        // They land in prompt (the only input-side field the log has)
        // so the call is visible instead of logging 0/0.
        let seconds = get(u, "seconds");
        if seconds > 0 {
            return TokenUsage {
                prompt: seconds,
                completion: 0,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                neurons: 0.0,
            };
        }
        // total-only usage: attribute it all to prompt rather than
        // discarding a real charge.
        let total = get(u, "total_tokens");
        if total > 0 {
            return TokenUsage {
                prompt: total,
                completion: 0,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                neurons: 0.0,
            };
        }
    }
    // Rerank billed units (Cohere-style meta.billed_units): search
    // units are the billed quantity; same prompt-field rationale as
    // transcription seconds above.
    if let Some(units) = v.pointer("/meta/billed_units") {
        let search = get(units, "search_units");
        let input = get(units, "input_tokens");
        let output = get(units, "output_tokens");
        if search > 0 || input > 0 || output > 0 {
            return TokenUsage {
                prompt: if input > 0 { input } else { search },
                completion: output,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                neurons: 0.0,
            };
        }
    }
    // gemini
    if let Some(u) = v.get("usageMetadata") {
        let prompt = get(u, "promptTokenCount");
        let completion = get(u, "candidatesTokenCount");
        if prompt > 0 || completion > 0 {
            // Thinking tokens are billed output Gemini reports outside
            // candidatesTokenCount; completion must include them.
            let thoughts = get(u, "thoughtsTokenCount");
            return TokenUsage {
                prompt,
                completion: completion.saturating_add(thoughts),
                cache_read: get(u, "cachedContentTokenCount"),
                cache_write: 0,
                reasoning: thoughts,
                neurons: 0.0,
            };
        }
    }
    TokenUsage::default()
}

/// Capacity of the in-memory audit ring. The durable copy is the audit
/// table in `<data_dir>/history.db`; the ring is only the recent window the
/// dashboard reads, so occupancy against this cap says how much of that
/// window is currently retained in memory — not how much history exists.
pub const AUDIT_LOG_CAPACITY: usize = 500;

/// One management action, for the audit page.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AuditEntry {
    pub ts_ms: u128,
    pub action: String,
    pub detail: String,
    pub ok: bool,
    /// Credential class that performed the action (`operator-session`,
    /// `master-key`, `admin-key:<name>`, `api-key:<name>`, `anonymous`,
    /// `system` for non-request callers). Empty on rows written before
    /// actor tracking existed.
    #[serde(default)]
    pub actor: String,
    /// Peer IP of the request that performed the action (the TCP peer,
    /// never a forwarded-for header a caller can forge). Empty when
    /// unknown / pre-tracking rows.
    #[serde(default)]
    pub ip: String,
    /// Inbound correlation id of the management request, joining the
    /// audit row to the access log / error body. Empty for system
    /// actions and pre-tracking rows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
}

tokio::task_local! {
    /// `(actor, ip)` of the request currently being served, set by the
    /// router middleware so every `audit()` call inside a handler is
    /// attributed without threading headers through each call site.
    pub static AUDIT_ACTOR: (String, String);
}

/// Live runtime view of one provider connection.
#[derive(Debug, Clone)]
pub struct ProviderRuntime {
    pub id: String,
    pub format: String,
    pub has_key: bool,
    pub in_flight: u64,
    pub cooldown_ms: u64,
    pub cooldown_reason: Option<String>,
    /// "account" (circuit) or "account-model" (learned gate).
    pub cooldown_scope: Option<String>,
    pub cooldown_model: Option<String>,
    pub cooling_accounts: usize,
    pub account_count: usize,
}

/// Everything the handlers need, one instance.
pub struct AppState {
    pub config: Config,
    pub registry: Registry,
    pub circuits: CircuitStore,
    pub rate: RateLimiter,
    pub upstream: UpstreamClient,
    pub oauth: crate::oauth::OAuthRuntime,
    /// gateway boot time (uptime / dashboard)
    pub started_at: std::time::Instant,
    /// runtime-mutable compression settings (dashboard edits; boot source = toml/env)
    pub compression_config: std::sync::RwLock<crate::compression::CompressionConfig>,
    request_log: std::sync::Mutex<std::collections::VecDeque<RequestLogEntry>>,
    /// Short-TTL cache for expensive dashboard aggregate responses
    /// (usage analytics / provider stats over the full durable history).
    /// Key -> (stored at, serialised JSON body). Serialised bytes, not
    /// a Value tree: a cache hit used to clone the whole tree
    /// (analytics body ~110KB, tree several times that) per request.
    pub dashboard_cache:
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, bytes::Bytes)>>,
    /// Serialised `/v1/models` bodies per key scope, with their own
    /// byte budget. Separate from `dashboard_cache` by construction:
    /// sharing one map let a 947-byte analytics aggregate evict the
    /// 14 MB models body (dashboard budget is 4 MiB total), forcing
    /// a full rebuild on the next picker poll (batch-2 G5).
    pub models_cache: std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Arc<crate::server::models::ModelsCacheEntry>>,
    >,
    /// Single-flight lock for models rebuilds: one rebuild runs, the
    /// rest wait and share its bytes. Without it a TTL expiry under
    /// 32 concurrent pickers rebuilt 32 times (~200 MB HWM).
    pub models_rebuild_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// Total models rebuilds this process (diagnostics + the
    /// single-flight test's oracle).
    pub models_build_count: std::sync::atomic::AtomicU64,
    /// Bumped on every models-cache invalidation so a rebuild that
    /// started before the invalidation cannot reinsert stale bytes.
    pub models_cache_generation: std::sync::atomic::AtomicU64,
    /// Operator model aliases (`model-aliases.json`); consulted first by
    /// every model-string parse.
    pub model_aliases: crate::server::model_aliases::ModelAliasStore,
    /// management-action audit ring (parity: audit-log page), cap 500
    audit_log: std::sync::Mutex<std::collections::VecDeque<AuditEntry>>,
    /// Cumulative `(combo, routed model)` counters, appended on every request
    /// write and never rotated out (see [`ModelAggregate`]).
    pub model_aggregates:
        std::sync::Mutex<std::collections::HashMap<(String, String), ModelAggregate>>,
    /// Snapshot file + debounce state for `model_aggregates`.
    aggregates_file: std::path::PathBuf,
    aggregates_save: std::sync::Mutex<(bool, u64)>,
    pub request_log_total: std::sync::atomic::AtomicU64,
    pub request_log_failures: std::sync::atomic::AtomicU64,
    /// dashboard auth (session tokens + password hash + change handler)
    pub auth: crate::server::security::AuthStore,
    /// Durable daily request history (see `crate::history`). Appends one line per
    /// completed request; never blocks the request path.
    pub history: crate::history::HistoryWriter,
    /// dashboard-issued API keys
    pub api_keys: crate::server::security::ApiKeyStore,
    /// secret-redaction config + counters (`$DATA_DIR/secret-redaction.json`)
    pub secret_redaction: crate::server::secret_redaction::SecretRedactionStore,
    /// managed provider connections (dashboard CRUD, persisted)
    pub provider_connections: crate::server::providers_admin::ProviderConnectionStore,
    /// proxy registry (`$DATA_DIR/proxies.json`): stored exits, the
    /// per-provider assignment and the gateway-wide upstream chain. Reads are
    /// masked; only [`crate::upstream::egress::EgressPlan`] sees the
    /// credentials, because it is the layer that dials.
    pub proxies: crate::server::proxies_admin::ProxyStore,
    /// dashboard-managed combos (merged over config combos)
    pub combos: crate::server::combos_admin::ComboStore,
    /// per-provider quota overrides for the quota page
    pub quota_overrides: crate::server::combos_admin::QuotaStore,
    /// operator model-capability overrides, applied last in
    /// `capabilities_for_model`
    pub capability_overrides: crate::server::capability_overrides::CapabilityOverrideStore,
    /// Operator-customised provider model-id prefixes over the catalogue
    /// defaults (`cf/model`); consulted by every model-string parse.
    pub provider_prefixes: crate::server::provider_prefixes::ProviderPrefixStore,
    /// gateway-wide system prompt injected into every chat request
    system_prompt: RwLock<Option<String>>,
    /// runtime credential overlays (managed connections) consulted first
    pub credentials_overlay:
        std::sync::RwLock<std::collections::HashMap<String, crate::config::ProviderCredentials>>,
    /// Managed accounts per provider, in stable (file) order. This is the pool a
    /// request draws its credential from; `credentials_overlay` stays as the
    /// "last writer wins" single-credential view for the paths that still want
    /// exactly one (probes, diagnostics).
    pub account_pools: std::sync::RwLock<std::collections::HashMap<String, Vec<AccountCredential>>>,
    /// Per-provider cursor for account round-robin (a global cursor
    /// mis-rotated when providers/filtered pools interleaved).
    account_cursors: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    /// Egress pool: adopted account pins + one cached reqwest `Client` per
    /// pin. Resolved per dispatch by [`ProxyPool::resolve`] (required pin
    /// or direct) and fail-closed: an unavailable *required* exit returns
    /// `503 EGRESS_ERROR_CODE` rather than silently dialling direct.
    pub proxy_pool: std::sync::RwLock<ProxyPool>,
    /// Per-egress throttle: the bucket key is the exit address,
    /// not the credential (parity: `opencodeEgressThrottle.ts`).
    pub egress_throttles: std::sync::RwLock<EgressThrottles>,
    /// Operator-configured per-account budgets (requests/tokens over rolling or
    /// fixed windows). Boot source: `$DATA_DIR/quota-limits.json`; a missing
    /// file means no limits, which makes every account `Allowed` and leaves the
    /// dispatch path unchanged.
    pub quota: crate::router::quota::QuotaTracker,
    /// Smart 429 handling: learned interval estimates, per-key+model
    /// cooldowns (persisted), pacing/selection state.
    pub ratelimit: crate::router::ratelimit::SmartRateLimiter,
    /// Cache-aware affinity pins + selection stats (persisted, hash-keyed).
    pub selection: crate::router::selection::SelectionStore,
    /// Runtime selection config (dashboard settings group `selection`,
    /// loaded at boot, refreshed on settings PATCH/POST).
    pub selection_config: std::sync::RwLock<crate::router::selection::SelectionConfig>,
    /// Persisted dashboard settings document (`settings.json`), loaded at
    /// boot and refreshed on every settings PATCH/POST. A formerly-inert
    /// group is only honoured once the operator has explicitly edited
    /// it (`live_groups`); a pristine or pre-migration document must not
    /// override boot config (env/toml) with built-in defaults.
    pub settings: std::sync::RwLock<crate::server::settings::Settings>,
    /// Resolved built-in free-lane opt-in (env pin > persisted setting >
    /// grandfathered prior use > off). Recomputed on every settings
    /// refresh; every free-lane egress/routing gate reads this, never the
    /// raw setting, so the verdict cannot drift between surfaces.
    pub free_lane_opt_in: std::sync::RwLock<crate::opencode_free::FreeLaneOptIn>,
    /// Single-flight gate for state-replacing applies (backup restore /
    /// sqlite import) on THIS gateway instance. It must not be a
    /// process-wide static: parallel tests each run their own gateway
    /// with its own data dir, and a global gate made one test's restore
    /// answer a sibling's with 409 in_progress — the recurring
    /// one-green-one-red CI failure. Two applies on the same instance
    /// still conflict, which is the operator-facing contract.
    pub backup_apply: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Upstream timeouts actually in force for a dispatch: the live
/// settings document's `provider_defaults` when present, else boot config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveTimeouts {
    pub request_ms: u64,
    pub connect_ms: u64,
    pub stream_idle_ms: u64,
    pub heartbeat_ms: u64,
}

/// Selection config with the proxy-defaults sticky window folded in:
/// once `proxy_defaults` is live and its sticky window is positive, that
/// window is how long a session stays pinned to its account — exactly
/// the affinity-pin TTL. A sticky window of 0 means "no Routing
/// override" (the dashboard's own wording), so the selection group's
/// affinity TTL stands: editing Routing (e.g. only the strategy) must
/// not silently kill affinity pins. Disabling pinning is the selection
/// group's `affinity_ttl_seconds = 0`.
pub fn effective_selection_config(
    settings: &crate::server::settings::Settings,
) -> crate::router::selection::SelectionConfig {
    let mut config = settings.selection.clone();
    if settings.group_live("proxy_defaults")
        && settings.proxy_defaults.sticky_session_window_seconds > 0
    {
        config.affinity_ttl_seconds = settings.proxy_defaults.sticky_session_window_seconds;
    }
    config
}

const MAX_AGGREGATES: usize = 4096;
const AGGREGATES_SAVE_THROTTLE_MS: u64 = 5_000;
const AUDIT_RETENTION_DAYS: u64 = crate::history::AUDIT_RETENTION_DAYS;

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedAggregate {
    combo: String,
    model: String,
    #[serde(flatten)]
    aggregate: ModelAggregate,
}

/// Semantic restore validation for `model-aggregates.json`.
pub fn validate_aggregates_document(text: &str) -> Result<(), String> {
    serde_json::from_str::<Vec<PersistedAggregate>>(text)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Load cumulative aggregates. The snapshot file is the source of truth
/// once it exists (history is never re-added, so no double-counting);
/// only a first boot with no snapshot seeds from durable history (30d),
/// migrating installs that predate the snapshot. Corrupt snapshot is
/// quarantined and reseeded from history rather than zeroed.
fn load_model_aggregates(
    file: &std::path::Path,
    history: &crate::history::HistoryWriter,
) -> std::collections::HashMap<(String, String), ModelAggregate> {
    if let Ok(text) = crate::read_regular_file_to_string(file) {
        match serde_json::from_str::<Vec<PersistedAggregate>>(&text) {
            Ok(rows) => {
                return rows
                    .into_iter()
                    .take(MAX_AGGREGATES)
                    .map(|r| ((r.combo, r.model), r.aggregate))
                    .collect();
            }
            Err(error) => {
                let quarantine =
                    file.with_extension(format!("json.corrupt-{}", crate::router::quota::now_ms()));
                let _ = std::fs::rename(file, &quarantine);
                tracing::warn!(%error, quarantined = %quarantine.display(),
                    "model aggregates corrupt; quarantined, reseeding from history");
            }
        }
    }
    let mut map: std::collections::HashMap<(String, String), ModelAggregate> =
        std::collections::HashMap::new();
    // Streamed, not materialized: a first boot over an imported
    // 30-day history must not build a Vec of every record just to
    // fold it into aggregates.
    history.for_each_recent(AUDIT_RETENTION_DAYS, &mut |record| {
        if record.combo_known {
            if let (Some(combo), Some(model)) = (&record.combo, &record.routed_model) {
                let key = (combo.clone(), model.clone());
                if map.len() < MAX_AGGREGATES || map.contains_key(&key) {
                    map.entry(key)
                        .or_default()
                        .record(record.status, record.latency_ms);
                }
            }
        }
    });
    map
}

/// Restore the newest audit entries from the durable store (SQLite, or
/// legacy JSONL in fallback) into the ring, oldest first.
fn load_audit_log(
    history: &crate::history::HistoryWriter,
) -> std::collections::VecDeque<AuditEntry> {
    history
        .audit_recent(AUDIT_LOG_CAPACITY)
        .into_iter()
        .rev()
        .collect()
}

impl AppState {
    pub fn build(config: Config) -> Self {
        let auth_handle = {
            let data_dir = config.data_dir.clone();
            let admin_password = config.admin_password.clone();
            std::thread::spawn(move || {
                if crate::read_only_mode() {
                    crate::server::security::AuthStore::new_read_only(&data_dir)
                } else {
                    crate::server::security::AuthStore::new(&data_dir, admin_password)
                }
            })
        };
        let connection_store =
            crate::server::providers_admin::ProviderConnectionStore::new(&config.data_dir);
        let managed_connections = connection_store.all_unmasked();
        let registry = (*config.effective_registry()).clone();

        // Re-register dashboard-created compatible providers on boot. Without
        // this, a connection works until the first live PATCH/POST registers
        // it, then becomes an unknown provider after a service restart.
        for c in &managed_connections {
            if c.effective_custom_kind().is_some() {
                // A connection saved with a placeholder base is refused at
                // save time; if one slipped through (e.g. hand-edited store),
                // still do not register it so it can never serve the public
                // default for the family.
                if let Some(base) = c.base_url.as_deref() {
                    if !crate::config::is_usable_base_url(base) {
                        tracing::warn!(
                            provider = %c.provider,
                            id = %c.id,
                            base_url = %crate::redact_url_for_log(base),
                            "skipping managed connection: placeholder baseUrl"
                        );
                        continue;
                    }
                }
                let mut models = c.model_list.clone();
                models.extend(c.synced_models.clone());
                let base = c.base_url.clone().filter(|b| !b.trim().is_empty());
                registry.register_dynamic_with(
                    &c.provider,
                    base,
                    c.api_type.clone(),
                    c.chat_path.clone(),
                    models,
                    crate::registry::DynamicFlags {
                        requires_plain_string_content: c.requires_plain_string_content,
                        custom_kind: c.effective_custom_kind(),
                    },
                );
            }
        }

        // dashboard-managed connection overlays (consulted before config creds)
        let mut credential_overlays = std::collections::HashMap::new();
        let mut account_pools: std::collections::HashMap<String, Vec<AccountCredential>> =
            std::collections::HashMap::new();
        for c in &managed_connections {
            if !c.enabled {
                continue;
            }
            let mut model_list = c.model_list.clone();
            model_list.extend(c.synced_models.clone());
            account_pools
                .entry(c.provider.clone())
                .or_default()
                .push(AccountCredential {
                    connection_id: c.id.clone(),
                    name: c.name.clone(),
                    api_key: c.api_key.clone(),
                    base_url: if crate::registry::is_cloudflare_ai(&c.provider) {
                        crate::registry::cloudflare_ai_base(
                            c.base_url.as_deref(),
                            c.account_id.as_deref(),
                        )
                        .or_else(|| c.base_url.clone())
                    } else {
                        c.base_url.clone()
                    },
                    api_type: c.api_type.clone(),
                    force_responses_upstream: c.force_responses_upstream,
                    chat_path: c.chat_path.clone(),
                    proxy_url: c.proxy_url.clone(),
                    free_lane_account: c.free_lane_account,
                });
            let cred = crate::config::ProviderCredentials {
                api_key: c.api_key.clone(),
                base_url: c.base_url.clone(),
                api_type: c.api_type.clone(),
                force_responses_upstream: c.force_responses_upstream,
                chat_path: c.chat_path.clone(),
                model_list,
                enabled: Some(true),
                requires_plain_string_content: false,
                allow_internal: c.allow_internal,
            };
            // First account wins: managed_connections is in priority/file
            // order, and refresh_account_pool likewise overlays accounts[0].
            // Last-wins here made the boot overlay a different account
            // than the first live refresh would pick.
            credential_overlays
                .entry(c.provider.clone())
                .or_insert(cred);
        }
        let upstream = UpstreamClient::new(&config);
        let mut proxy_pool = ProxyPool::new(config.connect_timeout_ms, config.request_timeout_ms);
        let mut egress_throttles =
            EgressThrottles::new(60, crate::config::DEFAULT_RATE_MIN_INTERVAL_MS);
        let circuits = CircuitStore::with_limits(config.rate_concurrent_requests);
        let rate = RateLimiter::with_limits(config.rate_rpm, config.rate_min_interval_ms);
        let compression = config.compression.clone();
        // No lrc_dump_dir defaulting at boot: a persisted
        // `lrc_dump = true` with no directory was the old inert
        // default, and inventing a directory here would silently
        // start writing elided tool content to disk on upgrade.
        // The directory is defaulted only when the operator
        // explicitly enables dump via POST /v1/compression.
        let api_key_store = if crate::read_only_mode() {
            crate::server::security::ApiKeyStore::new_read_only(&config.data_dir)
        } else {
            crate::server::security::ApiKeyStore::new(&config.data_dir)
        };
        let settings_doc =
            crate::server::settings_store::SettingsStore::new(&config.data_dir).load();
        // An operator-designated free-lane account is explicit prior use,
        // like spent budget/session evidence on disk.
        let free_lane_prior_use = managed_connections
            .iter()
            .any(|c| c.enabled && c.free_lane_account)
            || crate::opencode_free::prior_use_evidence(
                &config.data_dir,
                &config.opencode_free_session_memo_file,
            );
        let free_lane_opt_in = crate::opencode_free::resolve_opt_in(
            config.opencode_free_enabled,
            settings_doc.free_lane.enabled,
            free_lane_prior_use,
        );
        crate::opencode_free::set_background_enabled(
            free_lane_opt_in.enabled && config.opencode_free_auto_update,
        );
        if settings_doc.group_live("runtime_limits") {
            let rl = &settings_doc.runtime_limits;
            rate.set_limits(rl.rate_rpm, rl.rate_min_interval_ms);
            circuits.set_concurrency_limit(rl.rate_concurrent_requests);
            egress_throttles.set_limits(rl.rate_rpm, rl.rate_min_interval_ms);
        }
        // Durable history. Disabled rather than fatal when the data dir is not
        // writable: a gateway must start even if history cannot be kept.
        // Retention precedence: live settings log_retention, then env,
        // then the built-in default. A pre-migration document's stored
        // retention was inert and must not prune history on upgrade.
        let history_retention_days = if settings_doc.group_live("log_retention") {
            u64::from(settings_doc.log_retention.max_age_days).max(1)
        } else {
            config
                .history_retention_days
                .unwrap_or(crate::history::DEFAULT_RETENTION_DAYS)
        };
        let history = if crate::read_only_mode() {
            crate::history::HistoryWriter::start_read_only(
                config.data_dir.clone(),
                history_retention_days,
            )
        } else {
            crate::history::HistoryWriter::start(config.data_dir.clone(), history_retention_days)
        };
        let data_dir_for_stores = config.data_dir.clone();
        // Quota limits are read once at boot; the file is the only source, so an
        // installation without one keeps the tracker inert (every check returns
        // `Allowed`).
        let quota = crate::router::quota::QuotaTracker::load(&data_dir_for_stores);
        let ratelimit = crate::router::ratelimit::SmartRateLimiter::new(Some(&data_dir_for_stores));
        let selection = crate::router::selection::SelectionStore::new(Some(&data_dir_for_stores));
        let selection_config = effective_selection_config(&settings_doc);
        if settings_doc.group_live("provider_defaults") {
            let d = &settings_doc.provider_defaults;
            upstream.set_timeouts(d.connect_timeout_ms, d.request_timeout_ms);
            proxy_pool.set_timeouts(d.connect_timeout_ms, d.request_timeout_ms);
        }
        let quota_overrides = crate::server::combos_admin::QuotaStore::new(&data_dir_for_stores);
        // Operator quota cutoffs are real per-account rpm caps in the
        // tracker (see QuotaTracker::set_provider_cutoffs), from boot.
        quota.set_provider_cutoffs(quota_overrides.cutoffs());
        let aggregates_file = data_dir_for_stores.join("model-aggregates.json");
        let model_aggregates = load_model_aggregates(&aggregates_file, &history);
        let audit_log = load_audit_log(&history);
        let auth_store = auth_handle
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e));
        Self {
            config,
            registry,
            circuits,
            rate,
            upstream,
            oauth: Default::default(),
            started_at: std::time::Instant::now(),
            compression_config: std::sync::RwLock::new(compression),
            request_log: std::sync::Mutex::new(std::collections::VecDeque::new()),
            dashboard_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            models_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            models_rebuild_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            models_build_count: std::sync::atomic::AtomicU64::new(0),
            models_cache_generation: std::sync::atomic::AtomicU64::new(0),
            audit_log: std::sync::Mutex::new(audit_log),
            model_aggregates: std::sync::Mutex::new(model_aggregates),
            aggregates_file,
            aggregates_save: std::sync::Mutex::new((false, 0)),
            request_log_total: std::sync::atomic::AtomicU64::new(0),
            request_log_failures: std::sync::atomic::AtomicU64::new(0),
            auth: auth_store,
            history,
            api_keys: api_key_store,
            secret_redaction: crate::server::secret_redaction::SecretRedactionStore::new(
                &data_dir_for_stores,
            ),
            provider_connections: connection_store,
            proxies: crate::server::proxies_admin::ProxyStore::new(&data_dir_for_stores),
            combos: crate::server::combos_admin::ComboStore::new(&data_dir_for_stores),
            quota_overrides,
            capability_overrides: crate::server::capability_overrides::CapabilityOverrideStore::new(
                &data_dir_for_stores,
            ),
            provider_prefixes: crate::server::provider_prefixes::ProviderPrefixStore::new(
                &data_dir_for_stores,
            ),
            model_aliases: crate::server::model_aliases::ModelAliasStore::new(&data_dir_for_stores),
            system_prompt: RwLock::new(load_custom_system_prompt(&data_dir_for_stores)),
            credentials_overlay: std::sync::RwLock::new(credential_overlays),
            account_pools: std::sync::RwLock::new(account_pools),
            account_cursors: std::sync::Mutex::new(std::collections::HashMap::new()),
            proxy_pool: std::sync::RwLock::new(proxy_pool),
            egress_throttles: std::sync::RwLock::new(egress_throttles),
            quota,
            ratelimit,
            selection,
            selection_config: std::sync::RwLock::new(selection_config),
            settings: std::sync::RwLock::new(settings_doc),
            free_lane_opt_in: std::sync::RwLock::new(free_lane_opt_in),
            backup_apply: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Parse a model string against the live prefix registry: custom
    /// prefixes, static aliases, catalogue defaults, and dynamic
    /// registry ids (`openai-compatible-*`) all resolve as the provider.
    /// This is the one parse every request entry point must use, so a
    /// prefix the dashboard displays is a prefix that routes.
    pub fn parse_model(&self, input: &str) -> crate::model::ParsedModel {
        // Operator aliases win over every other resolution: that is what
        // they are for. The `[1m]` suffix rides through the rewrite.
        let (base, extended) = crate::model::strip_context_window_suffix(input);
        if let Some(target) = self.model_aliases.resolve(&base) {
            let rewritten = if extended {
                format!("{target}[1m]")
            } else {
                target
            };
            let mut parsed = self.parse_model_unaliased(&rewritten);
            parsed.is_alias = true;
            return parsed;
        }
        self.parse_model_unaliased(input)
    }

    fn parse_model_unaliased(&self, input: &str) -> crate::model::ParsedModel {
        crate::model::parse_model_resolved(input, |token| {
            self.provider_prefixes
                .resolve(token)
                .or_else(|| self.registry.contains(token).then(|| token.to_string()))
                .or_else(|| {
                    let known = crate::server::provider_prefixes::known_provider_ids(self);
                    self.provider_prefixes.resolve_dynamic(token, &known)
                })
        })
    }

    /// Resolve a bare provider token (header form, no `/model`) through
    /// the same registry; unknown tokens pass through unchanged.
    pub fn resolve_provider_token(&self, token: &str) -> String {
        if let Some(provider) = self.provider_prefixes.resolve(token) {
            return provider;
        }
        if self.registry.contains(token) {
            return token.to_string();
        }
        let known = crate::server::provider_prefixes::known_provider_ids(self);
        self.provider_prefixes
            .resolve_dynamic(token, &known)
            .unwrap_or_else(|| token.to_string())
    }

    /// Test constructor: no env dependency, optional explicit data dir.
    pub fn new(config: Config) -> Self {
        Self::build(config)
    }

    pub fn for_tests(
        combos: Vec<crate::config::ComboConfig>,
        data_dir: Option<std::path::PathBuf>,
    ) -> Self {
        use crate::config::*;
        let config = Config {
            host: "127.0.0.1".into(),
            port: 0,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            // One directory per state: a fixed shared path let a test read the
            // roster, budget and credentials an earlier run had persisted there,
            // so free-model ranking depended on machine history.
            data_dir: data_dir.unwrap_or_else(|| {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                std::env::temp_dir().join(format!(
                    "omniroute-rust-tests-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ))
            }),
            api_key: None,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
            connect_timeout_ms: CONNECT_TIMEOUT_MS,
            stream_idle_timeout_ms: STREAM_IDLE_TIMEOUT_MS,
            heartbeat_ms: SSE_HEARTBEAT_INTERVAL_MS,
            readiness_timeout_ms: STREAM_READINESS_TIMEOUT_MS,
            readiness_max_timeout_ms: STREAM_READINESS_MAX_TIMEOUT_MS,
            disconnect_grace_ms: DISCONNECT_GRACE_MS,
            rate_rpm: DEFAULT_RATE_RPM,
            rate_min_interval_ms: DEFAULT_RATE_MIN_INTERVAL_MS,
            rate_concurrent_requests: DEFAULT_RATE_CONCURRENCY,
            rate_max_wait_ms: DEFAULT_RATE_MAX_WAIT_MS,
            rate_auto_enable_api_key_providers: true,
            compression: crate::compression::CompressionConfig::default(),
            thinking_mode: "passthrough".into(),
            thinking_budget: None,
            strip_historical_reasoning: true,
            model_catalog_auto_update: false,
            model_catalog_ttl_hours: 24,
            model_catalog_url: crate::model_catalog::CATALOG_URL.to_string(),
            free_catalog_sync_url: crate::free_catalog_sync::MNFST_DATA_URL.to_string(),
            opencode_free_enabled: Some(true),
            opencode_free_auto_update: false,
            opencode_free_ttl_seconds: crate::opencode_free::DEFAULT_REFRESH_SECONDS,
            opencode_free_url: crate::opencode_free::ZEN_BASE_URL.to_string(),
            opencode_free_credential_mode: crate::opencode_free_budget::CredentialMode::Auto,
            opencode_free_daily_limit_per_account:
                crate::opencode_free_budget::DEFAULT_DAILY_LIMIT_PER_ACCOUNT,
            opencode_free_daily_limit_public:
                crate::opencode_free_budget::DEFAULT_DAILY_LIMIT_PUBLIC,
            opencode_free_learned_limit: true,
            opencode_free_learned_limit_ttl_days:
                crate::opencode_free_budget::DEFAULT_LEARNED_LIMIT_TTL_DAYS,
            opencode_free_max_in_flight_per_account:
                crate::opencode_free_budget::DEFAULT_MAX_IN_FLIGHT_PER_ACCOUNT,
            opencode_free_session_fallback: true,
            opencode_free_session_memo_file: crate::opencode_free::SESSION_FILE.to_string(),
            opencode_free_learned_min_samples:
                crate::opencode_free_budget::DEFAULT_LEARNED_MIN_SAMPLES,
            opencode_free_short_quota_cooldown_secs:
                crate::opencode_free_budget::DEFAULT_SHORT_QUOTA_COOLDOWN_SECS,
            opencode_free_proxy_pool: Vec::new(),
            opencode_free_max_proxy_exits: crate::opencode_free_egress::DEFAULT_MAX_PROXY_EXITS,
            opencode_free_proxy_cooldown_secs:
                crate::opencode_free_egress::DEFAULT_PROXY_COOLDOWN_SECS,
            opencode_quota_auto_update: false,
            opencode_quota_ttl_seconds: 300,
            provider_sync_auto_update: false,
            provider_sync_ttl_seconds: crate::config::DEFAULT_PROVIDER_SYNC_TTL_SECONDS,
            aa_api_key: None,
            aa_auto_update: true,
            credentials: std::collections::HashMap::new(),
            tuning: std::collections::HashMap::new(),
            combos,
            log_level: "info".into(),
            cors_allowed_origins: Vec::new(),
            allowed_hosts: Vec::new(),
            trusted_proxies: Vec::new(),
            admin_password: None,
            history_retention_days: None,
        };
        // Tests produce hundreds of synthetic requests; persisting them would
        // litter the temp dir and slow every suite. API parity is preserved by
        // keeping the field present but inert.
        let mut state = Self::build(config);
        state.history = crate::history::HistoryWriter::disabled(&state.config.data_dir.clone());
        state
    }

    /// Provider ids usable by the running gateway, including dashboard-managed
    /// connections. This is the state-aware counterpart to
    /// `Config::providers_with_keys`, which only knows env/file credentials.
    pub fn providers_with_keys(&self) -> Vec<String> {
        let mut ids = self.config.providers_with_keys();
        // The OpenCode Zen free lane is usable with the literal `public`
        // credential and no registration at all (DSH reference:
        // `opencode2dsh` catalog.ts `Bearer public`), so the provider must be
        // routable even when no key is configured.
        for id in self.registry.ids() {
            // Keyless routability is the built-in lane itself: without the
            // opt-in the provider is not routable at all (a connection the
            // operator added still enters via the connection loop below,
            // for its paid models).
            if crate::opencode_free::is_free_lane_provider(&id)
                && self.free_lane_enabled()
                && self.registry.get(&id).is_some()
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        self.provider_connections.with_connections(|connections| {
            for c in connections {
                if !c.enabled {
                    continue;
                }
                let usable = crate::oauth::has_oauth_credential(c)
                    || c.api_key
                        .as_ref()
                        .is_some_and(|k| crate::config::is_usable_api_key(k))
                    || c.base_url
                        .as_ref()
                        .is_some_and(|b| crate::config::is_usable_base_url(b))
                    || self.registry.get(&c.provider).is_some_and(|e| e.is_local);
                if usable && self.registry.get(&c.provider).is_some() {
                    ids.push(c.provider.clone());
                }
            }
        });
        ids.sort();
        ids.dedup();
        ids
    }

    /// Effective model ids for one running provider, including static,
    /// configured and dashboard-synced models, minus connection-local hides.
    pub fn models_for_provider(&self, provider: &str) -> Vec<String> {
        // Borrow, don't clone every connection per provider: listing models
        // for N providers after a large import cloned the whole store N times.
        // Collect under the lock, judge after it: the verdict reads
        // registry/config/free-lane state and must not hold the
        // connection lock across those reads.
        let (synced, conn_models, hidden) =
            self.provider_connections.with_connections(|connections| {
                let candidates: Vec<_> = connections.iter().collect();
                Self::connection_model_parts(provider, &candidates)
            });
        self.models_for_provider_parts(provider, synced, conn_models, hidden)
    }

    /// Model counts for a provider list, in list order (a repeated
    /// provider counts again, as summing
    /// `models_for_provider(id).len()` per entry did). The
    /// connection store is scanned once and each enabled
    /// connection's model parts grouped under its provider,
    /// instead of rescanning every connection per provider;
    /// grouping walks connections in store order and extends
    /// model/hidden lists exactly as `connection_model_parts`
    /// does, and each distinct provider is judged by the same
    /// `models_for_provider_parts`, so counts are identical.
    /// Parts are collected under the lock and judged after it,
    /// as in `models_for_provider`.
    pub(crate) fn model_counts_for_providers(&self, providers: &[String]) -> Vec<usize> {
        let mut parts = self.connection_model_parts_by_provider(providers);
        let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        providers
            .iter()
            .map(|provider| {
                *counts.entry(provider.as_str()).or_insert_with(|| {
                    let (synced, conn_models, hidden) = parts.remove(provider).unwrap_or_default();
                    self.models_for_provider_parts(provider, synced, conn_models, hidden)
                        .len()
                })
            })
            .collect()
    }

    /// One connection-store scan, grouping each wanted provider's
    /// enabled-connection model parts in store order, exactly as
    /// `connection_model_parts` collects them per provider.
    /// Providers with no enabled connection are absent; callers
    /// judge them from default parts, as the per-provider scan
    /// did. Parts are collected under the lock and judged after
    /// it, as in `models_for_provider`.
    fn connection_model_parts_by_provider(
        &self,
        providers: &[String],
    ) -> std::collections::HashMap<String, (bool, Vec<String>, std::collections::HashSet<String>)>
    {
        let wanted: std::collections::HashSet<&str> =
            providers.iter().map(String::as_str).collect();
        let mut parts: std::collections::HashMap<
            String,
            (bool, Vec<String>, std::collections::HashSet<String>),
        > = std::collections::HashMap::new();
        self.provider_connections.with_connections(|connections| {
            for connection in connections {
                if !connection.enabled || !wanted.contains(connection.provider.as_str()) {
                    continue;
                }
                let entry = parts.entry(connection.provider.clone()).or_default();
                entry.0 |= connection.synced_at_ms > 0;
                entry.1.extend(connection.model_list.iter().cloned());
                entry.1.extend(connection.synced_models.iter().cloned());
                entry.2.extend(connection.hidden_models.iter().cloned());
            }
        });
        parts
    }

    /// Effective model ids per distinct provider in `providers`,
    /// identical (order included) to calling
    /// `models_for_provider(id)` per id, but the connection store
    /// is scanned and grouped once instead of once per provider.
    /// A repeated provider is judged once and appears once.
    pub(crate) fn models_for_providers(
        &self,
        providers: &[String],
    ) -> std::collections::HashMap<String, Vec<String>> {
        let mut parts = self.connection_model_parts_by_provider(providers);
        let mut models = std::collections::HashMap::new();
        for provider in providers {
            if models.contains_key(provider) {
                continue;
            }
            let (synced, conn_models, hidden) = parts.remove(provider).unwrap_or_default();
            let judged = self.models_for_provider_parts(provider, synced, conn_models, hidden);
            models.insert(provider.clone(), judged);
        }
        models
    }

    fn connection_model_parts(
        provider: &str,
        candidates: &[&crate::server::providers_admin::ProviderConnection],
    ) -> (bool, Vec<String>, std::collections::HashSet<String>) {
        let mine: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|c| c.enabled && c.provider == provider)
            .collect();
        let synced = mine.iter().any(|c| c.synced_at_ms > 0);
        let mut conn_models = Vec::new();
        let mut hidden = std::collections::HashSet::new();
        for c in mine {
            conn_models.extend(c.model_list.iter().cloned());
            conn_models.extend(c.synced_models.iter().cloned());
            hidden.extend(c.hidden_models.iter().cloned());
        }
        (synced, conn_models, hidden)
    }

    /// [`Self::models_for_provider`] judged against a candidate
    /// connection slice the caller already grouped (the provider
    /// catalog groups its one connection snapshot by provider, so
    /// each row judges only its own group instead of rescanning
    /// every connection). Candidates may be a superset: the same
    /// enabled-and-exact-provider filter applies, in candidate
    /// order, so verdicts and model order are identical.
    pub(crate) fn models_for_provider_from(
        &self,
        provider: &str,
        candidates: &[&crate::server::providers_admin::ProviderConnection],
    ) -> Vec<String> {
        let (synced, conn_models, hidden) = Self::connection_model_parts(provider, candidates);
        self.models_for_provider_parts(provider, synced, conn_models, hidden)
    }

    fn models_for_provider_parts(
        &self,
        provider: &str,
        synced_authoritative: bool,
        conn_models: Vec<String>,
        hidden: std::collections::HashSet<String>,
    ) -> Vec<String> {
        // After a successful upstream sync, the provider's returned list is
        // authoritative. Before that, static registry seeds remain useful for
        // configured first-party providers and hand-declared connections.
        let mut models = if synced_authoritative {
            Vec::new()
        } else {
            self.registry.models_for(provider)
        };
        models.extend(
            self.config
                .credentials
                .get(provider)
                .map(|c| c.model_list.clone())
                .unwrap_or_default(),
        );
        models.extend(
            self.config
                .tuning
                .get(provider)
                .map(|t| t.models.clone())
                .unwrap_or_default(),
        );
        models.extend(conn_models);
        // OpenCode Zen: the live directory is the only part of the roster that
        // changes without a redeploy, so the discovered free ids ride along
        // with the static seeds and any hand-declared models — but only when
        // the provider has NOT yet synced its own authoritative model list.
        if crate::opencode_free::is_free_lane_provider(provider)
            && self.free_lane_enabled()
            && !synced_authoritative
        {
            models.extend(crate::opencode_free::models());
        }
        // Opt-in off: free-lane models are not advertised or routable even
        // on a connection the operator added (its paid models stay). The
        // lane is built-in egress to opencode.ai; naming the provider for
        // paid traffic is not consent to the free tier.
        if crate::opencode_free::is_free_lane_provider(provider) && !self.free_lane_enabled() {
            models.retain(|m| !crate::opencode_free::decide(m, provider).allowed);
        }
        models.retain(|m| !hidden.contains(m));
        // The hidden set above is exact-provider only, but the search
        // surface is disabled by a hide under any identity spelling
        // (`tavily-search/search` hides plain `tavily/search` too, see
        // `model_is_hidden`). Listing paths that read this roster
        // directly (`/v1/models`, provider choices, MCP, dashboard)
        // must not advertise a surface dispatch already refuses.
        if crate::search::SearchKind::for_provider(provider).is_some()
            && self.model_is_hidden(provider, "search")
        {
            models.retain(|m| !m.eq_ignore_ascii_case("search"));
        }
        if crate::registry::is_cloudflare_ai(provider) {
            models.retain(|m| crate::registry::cloudflare_system_one_kind(m).is_none());
        }
        // A learned free-lane denial survives a later `/models` sync: the raw
        // upstream list is authoritative for discovery, not for the verdict
        // that this exit/account cannot serve the id.
        if crate::opencode_free::is_free_lane_provider(provider) || provider == "opencode-go" {
            models.retain(|m| !crate::opencode_free::is_denied(m));
        }
        models.sort();
        models.dedup();
        models
    }

    /// Resolve inferred model capabilities and overlay the latest metadata
    /// discovered from a provider's `/models` endpoint when available.
    pub fn capabilities_for_model(
        &self,
        provider: &str,
        model: &str,
    ) -> crate::registry::ModelCapabilities {
        let mut capabilities = crate::registry::capabilities(provider, model);
        self.provider_connections.with_connections(|connections| {
            for connection in connections {
                if connection.enabled && connection.provider == provider {
                    if let Some(metadata) = connection.model_metadata.get(model) {
                        capabilities.apply_metadata(metadata);
                    }
                }
            }
        });
        // Operator override wins over inference and discovery alike.
        if let Some(metadata) = self.capability_overrides.get(provider, model) {
            capabilities.apply_metadata(&metadata);
        }
        capabilities
    }

    pub fn format_for_model(&self, provider: &str, model: &str) -> crate::registry::ProviderFormat {
        let base = self.registry.format_for_model(provider, model);
        self.provider_connections.with_connections(|connections| {
            let mut format = base;
            for connection in connections {
                if !connection.enabled || connection.provider != provider {
                    continue;
                }
                // A declared custom kind pins the wire: a models-listing
                // format tag or stray apiType must not flip a cc/gemini/
                // responses endpoint onto another protocol.
                if let Some(pinned) = connection
                    .effective_custom_kind()
                    .and_then(|kind| kind.pinned_format())
                {
                    return pinned;
                }
                if let Some(metadata) = connection.model_metadata.get(model) {
                    if let Some(candidate) = metadata
                        .format
                        .as_deref()
                        .and_then(crate::registry::ProviderFormat::parse)
                    {
                        return candidate;
                    }
                }
                if let Some(candidate) = connection
                    .api_type
                    .as_deref()
                    .and_then(crate::registry::ProviderFormat::parse)
                {
                    format = candidate;
                }
            }
            format
        })
    }

    /// Batch form of `capabilities_for_model` + `format_for_model` for
    /// one provider's model list: ONE scan of the connection store
    /// instead of two full scans (plus two lock acquisitions) per
    /// model. At 500 connections x 20k models the per-model scans made
    /// `/v1/models` rebuild superlinear (3.6-8.9 s, 762 MB HWM,
    /// R27-G G3). Semantics match the per-model pair exactly:
    /// metadata applies in connection order, the first metadata format
    /// wins, else the last connection api_type, else registry format;
    /// operator overrides apply last.
    pub fn capabilities_and_formats_for_provider(
        &self,
        provider: &str,
        models: &[String],
    ) -> Vec<(crate::registry::ModelCapabilities, crate::registry::Format)> {
        let mut caps: Vec<crate::registry::ModelCapabilities> = models
            .iter()
            .map(|m| crate::registry::capabilities(provider, m))
            .collect();
        let mut formats: Vec<Option<crate::registry::Format>> = vec![None; models.len()];
        let mut api_type_format: Option<crate::registry::Format> = None;
        let mut pinned_format: Option<crate::registry::Format> = None;
        let mut index: std::collections::HashMap<&str, Vec<usize>> =
            std::collections::HashMap::new();
        for (i, m) in models.iter().enumerate() {
            index.entry(m.as_str()).or_default().push(i);
        }
        self.provider_connections.with_connections(|connections| {
            for connection in connections {
                if !connection.enabled || connection.provider != provider {
                    continue;
                }
                if pinned_format.is_none() {
                    pinned_format = connection
                        .effective_custom_kind()
                        .and_then(|kind| kind.pinned_format());
                }
                if let Some(candidate) = connection
                    .api_type
                    .as_deref()
                    .and_then(crate::registry::Format::parse)
                {
                    api_type_format = Some(candidate);
                }
                for (model, metadata) in &connection.model_metadata {
                    if let Some(indices) = index.get(model.as_str()) {
                        for &i in indices {
                            caps[i].apply_metadata(metadata);
                            if formats[i].is_none() {
                                formats[i] = metadata
                                    .format
                                    .as_deref()
                                    .and_then(crate::registry::Format::parse);
                            }
                        }
                    }
                }
            }
        });
        caps.into_iter()
            .enumerate()
            .map(|(i, mut capabilities)| {
                let model = &models[i];
                if let Some(metadata) = self.capability_overrides.get(provider, model) {
                    capabilities.apply_metadata(&metadata);
                }
                let format = pinned_format
                    .or(formats[i])
                    .or(api_type_format)
                    .unwrap_or_else(|| self.registry.format_for_model(provider, model));
                (capabilities, format)
            })
            .collect()
    }

    pub fn model_is_hidden(&self, provider: &str, model: &str) -> bool {
        // The search surface answers to every identity spelling of
        // its provider (`tavily`, `tavily-search`, `tinysearch`):
        // hiding one spelling disables the surface, so a plain
        // candidate must not slip past an alias-spelled hide on
        // paths that judge only this verdict (chat explicit/combo/
        // auto selection, model listing) the way normalized search
        // selection already refused it. Case follows the search
        // surface too. Every other model keeps exact matching; a
        // kind known only from a tag/host never reaches here, as
        // `for_provider` judges the provider spelling alone.
        if model.eq_ignore_ascii_case("search") {
            if let Some(kind) = crate::search::SearchKind::for_provider(provider) {
                let mut ids = vec![
                    provider.to_string(),
                    kind.id().to_string(),
                    format!("{}-search", kind.id()),
                ];
                if kind == crate::search::SearchKind::TinyFish {
                    ids.push("tinysearch".to_string());
                }
                return self.provider_connections.with_connections(|connections| {
                    connections.iter().any(|connection| {
                        connection.enabled
                            && ids
                                .iter()
                                .any(|id| connection.provider.eq_ignore_ascii_case(id))
                            && connection
                                .hidden_models
                                .iter()
                                .any(|hidden| hidden.eq_ignore_ascii_case("search"))
                    })
                });
            }
        }
        self.provider_connections.with_connections(|connections| {
            connections.iter().any(|connection| {
                connection.enabled
                    && connection.provider == provider
                    && connection
                        .hidden_models
                        .iter()
                        .any(|hidden| hidden == model)
            })
        })
    }

    /// Append a request-log entry (ring capacity from log_retention).
    /// Also the spend-accounting funnel: every completed chat response is
    /// logged exactly once, so pricing its usage here attributes cost to
    /// the admitting API key. A `noLog` key's entry is dropped after
    /// accounting — no ring row, no history line, no per-request metadata.
    pub fn log_request(&self, mut entry: RequestLogEntry) {
        // Choke point for every writer (chat, passthrough, search):
        // resource ids never persist as endpoint/model labels, even
        // if a caller built its label from the raw sub-path.
        entry.endpoint = route_label(&entry.endpoint);
        entry.model = model_label(&entry.model);
        if let Some(routed) = entry.routed_model.take() {
            entry.routed_model = Some(model_label(&routed));
        }
        if entry.request_id.is_empty() {
            if let Ok(id) = crate::errors::CURRENT_REQUEST_ID.try_with(|id| id.clone()) {
                entry.request_id = id;
            }
        }
        let mut no_log = false;
        if let Some(key_id) = entry.api_key_id.as_deref() {
            // The one place a key's request count moves: this
            // funnel runs exactly once per completed/logged
            // request. Counting at auth time (the old `touch`)
            // charged spend-limit/validation/scope rejections —
            // which never reach here — as requests made.
            self.api_keys.record_request(key_id);
            if let Some(key) = self.api_keys.by_id(key_id) {
                no_log = key.no_log;
                // Settle spend for routed attempts even when the stream
                // failed mid-flight: quota is charged there, and the
                // operator may still be billed upstream. Unrouted
                // rejections (routed_model None) never dispatched.
                if entry.routed_model.is_some()
                    && (entry.prompt_tokens > 0 || entry.completion_tokens > 0)
                {
                    let routed = entry.routed_model.as_deref().unwrap_or(&entry.model);
                    let model = routed.rsplit('/').next().unwrap_or(routed);
                    let cost = match entry.provider.as_deref() {
                        Some("ollama" | "lmstudio" | "vllm" | "ollama-local") => Some(0.0),
                        Some(provider) => crate::model_catalog::lookup(provider, model)
                            .and_then(|catalog| catalog.cost)
                            .and_then(|cost| {
                                cost.cost_usd(
                                    entry.prompt_tokens,
                                    entry.completion_tokens,
                                    entry.cache_read_tokens,
                                    entry.cache_write_tokens,
                                )
                            }),
                        None => None,
                    };
                    self.api_keys.record_spend(key_id, cost);
                }
            }
        }
        // Anchor + delta quota accounting: a served response on an
        // anchored credential (Cloudflare neurons today) adds its
        // burn to the local delta covering analytics lag. Gated on
        // has_anchors so the hot path stays free when unused.
        if entry.status < 400
            && (entry.neurons > 0.0 || entry.prompt_tokens > 0 || entry.completion_tokens > 0)
            && crate::upstream_quota::has_anchors()
        {
            if let (Some(provider), Some(account)) = (&entry.provider, &entry.account) {
                if let Some(conn) = self
                    .provider_connections
                    .all_unmasked()
                    .into_iter()
                    .find(|c| &c.provider == provider && (&c.name == account || &c.id == account))
                {
                    if let Some(key) = conn.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                        let routed = entry.routed_model.as_deref().unwrap_or(&entry.model);
                        let model = routed
                            .strip_prefix(&format!("{provider}/"))
                            .unwrap_or(routed);
                        crate::upstream_quota::record_local_usage(
                            key,
                            model,
                            entry.prompt_tokens,
                            entry.completion_tokens,
                            entry.cache_read_tokens,
                            entry.neurons,
                            entry.ts_ms,
                        );
                    }
                }
            }
        }
        use std::sync::atomic::Ordering;
        self.request_log_total.fetch_add(1, Ordering::Relaxed);
        if entry.status >= 400 {
            self.request_log_failures.fetch_add(1, Ordering::Relaxed);
        }
        // Cumulative counters live outside the ring so a long-lived gateway
        // does not lose its history the moment traffic passes 500 requests.
        if entry.combo_known && entry.routed_model.is_some() {
            if let Some(combo) = entry.combo.as_deref() {
                if let Ok(mut map) = self.model_aggregates.lock() {
                    let key = (
                        combo.to_string(),
                        entry.routed_model.clone().unwrap_or_default(),
                    );
                    // Bounded live map: combo/model strings are
                    // caller-influenced, so a flood of distinct names
                    // must not grow this without limit. Existing keys
                    // keep counting; new keys past the cap are dropped
                    // (the durable history still has every row).
                    if map.len() < MAX_AGGREGATES || map.contains_key(&key) {
                        map.entry(key)
                            .or_default()
                            .record(entry.status, entry.latency_ms);
                    }
                }
            }
        }
        self.maybe_save_aggregates(false);
        if no_log {
            return;
        }
        // Durable copy first: the ring may evict this entry, and this call
        // is a non-blocking channel push (see `crate::history`).
        self.history.record_assigning_id(&mut entry);
        let capacity = self.request_log_capacity();
        if let Ok(mut q) = self.request_log.lock() {
            q.push_back(entry);
            while q.len() > capacity {
                q.pop_front();
            }
        }
    }

    pub fn request_log_snapshot(&self, limit: usize) -> Vec<RequestLogEntry> {
        self.request_log
            .lock()
            .map(|q| q.iter().rev().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    /// Persisted history for the last `days` UTC days, oldest first.
    ///
    /// This queries the durable store, so it is for reporting endpoints rather than the hot
    /// path. Prefer [`Self::request_log_snapshot`] for "what is happening now".
    pub fn recent_history(&self, days: u64) -> Vec<crate::history::HistoryRecord> {
        self.history.recent(days)
    }

    /// Stream durable history rows without materialising them (see
    /// `HistoryWriter::for_each_recent`).
    pub fn for_each_recent_history(
        &self,
        days: u64,
        f: &mut dyn FnMut(&crate::history::HistoryRecord),
    ) {
        self.history.for_each_recent(days, f)
    }

    pub fn analytics_snapshot(
        &self,
        days: u64,
        cutoff_ms: Option<u128>,
        tail_since_ms: Option<u128>,
        tail_limit: usize,
    ) -> Option<(
        Vec<crate::history::AnalyticsGroup>,
        Vec<crate::history::HistoryRecord>,
    )> {
        self.history
            .analytics_snapshot(days, cutoff_ms, tail_since_ms, tail_limit)
    }

    /// Filtered durable history, newest first with pre-cap total
    /// (`/v1/history`); predicates run in SQL when SQLite is live.
    pub fn history_query(
        &self,
        days: u64,
        provider: Option<&str>,
        combo: Option<&str>,
        model_substr_lower: Option<&str>,
        errors_only: bool,
        limit: usize,
    ) -> (Vec<crate::history::HistoryRecord>, usize) {
        self.history.query(
            days,
            provider,
            combo,
            model_substr_lower,
            errors_only,
            limit,
        )
    }

    /// Durable half of `/v1/logs` from SQL; `None` when SQLite history is
    /// not live (caller serves the ring alone).
    pub fn history_logs_page(
        &self,
        filter: &crate::history::LogFilter,
        until_inclusive_ms: Option<u128>,
        fetch: usize,
        cursor: Option<&crate::history::LogCursor>,
    ) -> Option<std::sync::Arc<crate::history::LogPage>> {
        self.history
            .logs_page(filter, until_inclusive_ms, fetch, cursor)
    }

    /// Rows-only durable logs query for the boundary twin check.
    pub fn history_logs_rows(
        &self,
        filter: &crate::history::LogFilter,
        until_inclusive_ms: Option<u128>,
        fetch: usize,
    ) -> Option<Vec<crate::history::HistoryRecord>> {
        self.history.logs_rows(filter, until_inclusive_ms, fetch)
    }

    /// Filtered audit page from SQL when available; `None` means the
    /// caller pages the in-memory ring (JSONL fallback / tests).
    pub fn audit_page(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Option<(Vec<AuditEntry>, usize)> {
        self.history.audit_page(actions, ok, text, offset, limit)
    }

    /// Exclude-own-dimension audit facets from SQL; `None` in ring mode.
    pub fn audit_facets(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
    ) -> Option<crate::history::AuditFacets> {
        self.history.audit_facets(actions, ok, text)
    }

    /// Every matching audit row from SQL (export-all); `None` in ring mode.
    pub fn audit_export(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
    ) -> Option<Vec<AuditEntry>> {
        self.history.audit_export(actions, ok, text)
    }

    /// Connection id -> account label (the connection's display name,
    /// falling back to the id): cooldown/resilience rows carry ids,
    /// and an id alone does not tell the operator whose account is
    /// parked.
    pub fn connection_labels(&self) -> std::collections::HashMap<String, String> {
        self.provider_connections
            .all_unmasked()
            .into_iter()
            .map(|c| {
                let label = if c.name.trim().is_empty() {
                    c.id.clone()
                } else {
                    c.name.clone()
                };
                (c.id, label)
            })
            .collect()
    }

    /// Which stable log row ids already exist in durable history.
    pub fn existing_log_ids(&self, ids: &[String]) -> std::collections::HashSet<String> {
        self.history.existing_log_ids(ids)
    }

    /// Compression + prompt-cache totals over retained durable history
    /// (includes TS-imported rows; the ring alone misses both).
    pub fn compression_cache_stats(&self) -> crate::history::CompressionCacheStats {
        self.history.compression_cache_stats()
    }

    /// Writer health: lines written, lines dropped, files pruned.
    pub fn history_stats(&self) -> crate::history::HistoryStats {
        self.history.stats()
    }

    /// Record a management action (login, key/provider change, service action…).
    pub fn audit(&self, action: &str, detail: impl Into<String>, ok: bool) {
        self.audit_as("", action, detail, ok);
    }

    pub fn audit_as(
        &self,
        actor_override: &str,
        action: &str,
        detail: impl Into<String>,
        ok: bool,
    ) {
        // Bounded fields: the audit trail is durable now, so a caller
        // passing an unbounded string must not grow it without limit.
        let (actor, ip) = AUDIT_ACTOR
            .try_with(|ctx| ctx.clone())
            .unwrap_or_else(|_| ("system".to_string(), String::new()));
        let actor = if actor_override.is_empty() {
            actor
        } else {
            actor_override.to_string()
        };
        // Control chars stripped at this choke point: detail/actor
        // interpolate client/operator names at ~126 call sites, and a
        // newline in a name must not forge lines in exports/grep.
        let clean = |s: &str, cap: usize| {
            crate::sanitize_log_field(s)
                .chars()
                .take(cap)
                .collect::<String>()
        };
        let entry = AuditEntry {
            ts_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            action: clean(action, 128),
            detail: clean(&detail.into(), 512),
            ok,
            actor: clean(&actor, 128),
            ip: clean(&ip, 64),
            request_id: crate::errors::CURRENT_REQUEST_ID
                .try_with(|id| id.clone())
                .unwrap_or_default(),
        };
        // Durable copy first, synchronously (SQLite insert, or legacy
        // JSONL append in fallback): management actions are rare and an
        // audit record that can vanish in a crash window is worth little.
        self.history.record_audit(&entry);
        if let Ok(mut q) = self.audit_log.lock() {
            q.push_back(entry);
            while q.len() > AUDIT_LOG_CAPACITY {
                q.pop_front();
            }
        }
    }

    /// Debounced atomic snapshot of cumulative aggregates.
    fn maybe_save_aggregates(&self, force: bool) {
        if crate::read_only_mode() {
            return;
        }
        let now = crate::router::quota::now_ms();
        {
            let mut save = self
                .aggregates_save
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !force && now.saturating_sub(save.1) < AGGREGATES_SAVE_THROTTLE_MS && save.1 != 0 {
                save.0 = true;
                return;
            }
            save.0 = false;
            save.1 = now;
        }
        // A restore + reload in flight owns the file: skip this
        // save (staying dirty) instead of landing a pre-restore
        // snapshot over the restored document. The next save
        // snapshots the reloaded map.
        let Some(_writer_gate) = crate::server::backup::try_restore_writer_gate() else {
            self.aggregates_save
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .0 = true;
            return;
        };
        let rows: Vec<PersistedAggregate> = self
            .model_aggregates
            .lock()
            .map(|map| {
                // Deterministic: busiest aggregates survive the cap,
                // not whichever HashMap iteration order picks.
                let mut rows: Vec<PersistedAggregate> = map
                    .iter()
                    .map(|((combo, model), aggregate)| PersistedAggregate {
                        combo: combo.clone(),
                        model: model.clone(),
                        aggregate: *aggregate,
                    })
                    .collect();
                rows.sort_by(|a, b| {
                    b.aggregate
                        .requests
                        .cmp(&a.aggregate.requests)
                        .then_with(|| a.combo.cmp(&b.combo))
                        .then_with(|| a.model.cmp(&b.model))
                });
                rows.truncate(MAX_AGGREGATES);
                rows
            })
            .unwrap_or_default();
        if rows.is_empty() {
            return;
        }
        let Ok(text) = serde_json::to_string(&rows) else {
            return;
        };
        if let Some(parent) = self.aggregates_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let renamed = crate::write_secret_file(&self.aggregates_file, &text);
        if let Err(e) = renamed {
            tracing::warn!(path = %self.aggregates_file.display(), error = %e,
                "failed to persist model aggregates; will retry");
            self.aggregates_save
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .0 = true;
        }
    }

    /// Reload aggregates from the snapshot file after a restore.
    /// Without this the in-memory map is a stale writer: the next
    /// debounced save overwrites the restored file with pre-restore
    /// counters. A missing file means the restore deleted it, so
    /// the map clears instead of reseeding from history.
    pub fn reload_model_aggregates(&self) {
        let loaded = match crate::read_regular_file_to_string(&self.aggregates_file) {
            Ok(text) => serde_json::from_str::<Vec<PersistedAggregate>>(&text)
                .map(|rows| {
                    rows.into_iter()
                        .take(MAX_AGGREGATES)
                        .map(|r| ((r.combo, r.model), r.aggregate))
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => std::collections::HashMap::new(),
        };
        if let Ok(mut map) = self.model_aggregates.lock() {
            *map = loaded;
        }
        if let Ok(mut save) = self.aggregates_save.lock() {
            save.0 = false;
        }
    }

    /// Force-persist aggregates + quota/ratelimit usage (shutdown hook).
    pub fn flush_persisted_state(&self) {
        // Key counters/spend are dirty in memory between touches;
        // shutdown/periodic flush must include them or a crash rolls
        // spend back.
        if let Err(e) = self.api_keys.flush() {
            tracing::warn!(error = %e, "failed to flush api key counters");
        }
        self.history.flush();
        self.maybe_save_aggregates(true);
        self.quota.flush_usage();
        self.ratelimit.flush(crate::router::quota::now_ms());
        self.selection.flush(crate::router::quota::now_ms());
    }

    pub fn audit_snapshot(&self, limit: usize) -> Vec<AuditEntry> {
        self.audit_log
            .lock()
            .map(|q| q.iter().rev().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    /// Entries currently retained in the request-log ring (not the lifetime
    /// `request_log_total`, which keeps counting after eviction).
    pub fn request_log_len(&self) -> usize {
        self.request_log.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Request-log ring occupancy without cloning it: `(entries,
    /// oldest_ts_ms, newest_ts_ms)` from the true ring ends — not from
    /// a capped sample, whose oldest row is younger than the ring's
    /// whenever the ring outgrows the sample.
    pub fn request_log_occupancy(&self) -> (usize, Option<u128>, Option<u128>) {
        self.request_log
            .lock()
            .map(|q| {
                (
                    q.len(),
                    q.front().map(|e| e.ts_ms),
                    q.back().map(|e| e.ts_ms),
                )
            })
            .unwrap_or((0, None, None))
    }

    /// Audit-ring occupancy without cloning it: `(entries, oldest_ts_ms,
    /// newest_ts_ms)`. Timestamps are `None` when the ring is empty.
    pub fn audit_occupancy(&self) -> (usize, Option<u128>, Option<u128>) {
        self.audit_log
            .lock()
            .map(|q| {
                (
                    q.len(),
                    q.front().map(|e| e.ts_ms),
                    q.back().map(|e| e.ts_ms),
                )
            })
            .unwrap_or((0, None, None))
    }

    /// Live per-provider runtime view (registry × circuit state × key presence),
    /// shared by `/v1/providers` and `/v1/stats/providers`.
    pub fn provider_runtime_snapshot(&self) -> Vec<ProviderRuntime> {
        let circuits: std::collections::HashMap<String, (i64, i64)> = self
            .circuits
            .snapshot()
            .into_iter()
            .map(|(k, in_flight, cooldown)| (k, (in_flight, cooldown)))
            .collect();
        let gates = self
            .ratelimit
            .gates_snapshot(crate::router::quota::now_ms());
        let ids = self.registry.ids();
        // Known models for every registry id from one grouped
        // connection scan, not a full store rescan per id
        // (registry x connections on every snapshot caller).
        // Same verdicts as `models_for_provider(id)` per id; a
        // connection change mid-snapshot is now seen whole or
        // not at all instead of provider by provider.
        let mut known_by_id = self.models_for_providers(&ids);
        ids.into_iter()
            .filter_map(|id| {
                let entry = self.registry.get(&id)?;
                let format = entry.format.as_str().to_string();
                let accounts = self.accounts_for(&id);
                let keys: Vec<(String, String)> = if accounts.is_empty() {
                    vec![(id.clone(), id.clone())]
                } else {
                    accounts
                        .iter()
                        .map(|account| (account.circuit_key(&id), account.quota_key(&id)))
                        .collect()
                };
                let mut in_flight = 0i64;
                // Per account: (wait, reason, scope, model, account_blocked).
                // A learned gate cools one model on one account; it
                // never counts the account (or provider) as cooling
                // unless every known model is gated on it.
                let known_models: std::collections::HashSet<String> = known_by_id
                    .remove(&id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                type AccountWait = (u64, Option<String>, Option<String>, Option<String>, bool);
                let mut waits: Vec<AccountWait> = Vec::new();
                for (circuit_key, quota_key) in &keys {
                    if let Some((flight, _)) = circuits.get(circuit_key) {
                        in_flight += (*flight).max(0);
                    }
                    let circuit_wait =
                        self.circuits.blocked_remaining_ms(circuit_key).max(0) as u64;
                    let account_gates: Vec<_> = gates
                        .iter()
                        .filter(|row| row.provider == id && row.account == *quota_key)
                        .collect();
                    // Stale rows for delisted ids name neither the
                    // wait nor the model: the earliest *known* gate
                    // is the one dispatch would actually meet.
                    let earliest_gate = account_gates
                        .iter()
                        .filter(|row| known_models.contains(&row.model))
                        .min_by_key(|row| row.wait_ms);
                    // Stale gate rows for delisted model ids must not
                    // inflate the count: only known models, distinct.
                    let gated_known: std::collections::HashSet<&str> = account_gates
                        .iter()
                        .map(|row| row.model.as_str())
                        .filter(|model| known_models.contains(*model))
                        .collect();
                    let all_models_gated =
                        !known_models.is_empty() && gated_known.len() >= known_models.len();
                    // Quota-tracker exhaustion blocks the account
                    // exactly as admission judges it; busy does not
                    // (a slot frees, the account is not cooling).
                    let quota_wait =
                        match self
                            .quota
                            .check(&id, quota_key, crate::router::quota::now_ms())
                        {
                            crate::router::quota::Verdict::Exhausted { retry_after_ms, .. } => {
                                retry_after_ms
                            }
                            _ => 0,
                        };
                    let gate_wait = if all_models_gated {
                        earliest_gate.map(|gate| gate.wait_ms).unwrap_or(0)
                    } else {
                        0
                    };
                    let blocked = circuit_wait > 0 || quota_wait > 0 || all_models_gated;
                    if blocked {
                        // Wait is the longest blocking component;
                        // the reason names that same component.
                        let (wait, reason, scope, model) =
                            if circuit_wait >= quota_wait && circuit_wait >= gate_wait {
                                (
                                    circuit_wait,
                                    Some("circuit-cooldown".to_string()),
                                    Some("account".to_string()),
                                    None,
                                )
                            } else if quota_wait >= gate_wait {
                                (
                                    quota_wait,
                                    Some("quota-exhausted".to_string()),
                                    Some("account".to_string()),
                                    None,
                                )
                            } else {
                                let gate = earliest_gate.expect("all models gated");
                                (
                                    gate.wait_ms,
                                    Some(gate.reason.to_string()),
                                    Some(gate.scope.to_string()),
                                    Some(gate.model.clone()),
                                )
                            };
                        waits.push((wait, reason, scope, model, true));
                    } else if let Some(gate) = earliest_gate {
                        waits.push((
                            gate.wait_ms,
                            Some(gate.reason.to_string()),
                            Some(gate.scope.to_string()),
                            Some(gate.model.clone()),
                            false,
                        ));
                    } else {
                        waits.push((0, None, None, None, false));
                    }
                }
                let cooling_accounts = waits.iter().filter(|wait| wait.4).count();
                let all_cooling = cooling_accounts == keys.len() && !keys.is_empty();
                let (cooldown_ms, cooldown_reason, cooldown_scope, cooldown_model) = if all_cooling
                {
                    waits
                        .iter()
                        .min_by_key(|wait| wait.0)
                        .map(|wait| (wait.0, wait.1.clone(), wait.2.clone(), wait.3.clone()))
                        .unwrap_or((0, None, None, None))
                } else {
                    // Provider is not cooling: the triple must say so
                    // together. A lone account/model gate is carried
                    // by the per-account rows, not dressed as a
                    // provider cooldown with a zero wait.
                    (0, None, None, None)
                };
                Some(ProviderRuntime {
                    has_key: self.api_key_for(&id).is_some(),
                    format,
                    id,
                    in_flight: in_flight.max(0) as u64,
                    cooldown_ms,
                    cooldown_reason,
                    cooldown_scope,
                    cooldown_model,
                    cooling_accounts,
                    account_count: keys.len(),
                })
            })
            .collect()
    }

    /// api key resolution: overlay (managed connection) → config.
    pub fn api_key_for(&self, provider: &str) -> Option<String> {
        if let Some(c) = self
            .credentials_overlay
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
        {
            if c.enabled != Some(false) {
                if let Some(k) = c
                    .api_key
                    .clone()
                    .filter(|k| crate::config::is_usable_api_key(k))
                {
                    return Some(k);
                }
            }
        }
        self.config.api_key_for(provider)
    }

    /// Is the config/env credential lane for `provider` dispatchable?
    /// One truth for admission, skip reasons and health: a usable key,
    /// a deliberate keyless base URL, or a config-listed keyed provider.
    /// Registration alone never counts.
    pub fn config_credential_available(&self, provider: &str) -> bool {
        if self.api_key_for(provider).is_some() {
            return true;
        }
        // A disabled credentials entry disables the provider as a unit
        // (same precedence as `api_key_for`/`base_url_for`): a tuning
        // base URL or local-lane opt-in must not resurrect it keyless.
        if self
            .config
            .credentials
            .get(provider)
            .is_some_and(|c| c.enabled == Some(false))
        {
            return false;
        }
        let deliberate_base = self.config.credentials.get(provider).is_some_and(|c| {
            c.enabled != Some(false)
                && c.base_url
                    .as_deref()
                    .is_some_and(crate::config::is_usable_base_url)
        }) || self.config.tuning.get(provider).is_some_and(|t| {
            t.enabled != Some(false)
                && t.base_url
                    .as_deref()
                    .is_some_and(crate::config::is_usable_base_url)
        });
        deliberate_base
            || self
                .config
                .providers_with_keys()
                .iter()
                .any(|p| p == provider)
    }

    /// Replace the account pool of one provider from the managed connections.
    ///
    /// Called after any connection create/update/delete so requests see the new
    /// roster immediately instead of at the next restart.
    pub fn refresh_account_pool(&self, provider: &str, accounts: Vec<AccountCredential>) {
        // Keep the provider-level overlay in lockstep with the pool: it is
        // the fallback credential for account-less routes, so a deleted or
        // disabled account must not keep supplying its key through it, and
        // the overlay must name a current account, never a stale one.
        {
            let mut overlays = self
                .credentials_overlay
                .write()
                .unwrap_or_else(|e| e.into_inner());
            match accounts.first() {
                Some(account) => {
                    overlays.insert(
                        provider.to_string(),
                        crate::config::ProviderCredentials {
                            api_key: account.api_key.clone(),
                            base_url: account.base_url.clone(),
                            api_type: account.api_type.clone(),
                            force_responses_upstream: account.force_responses_upstream,
                            chat_path: account.chat_path.clone(),
                            enabled: Some(true),
                            ..Default::default()
                        },
                    );
                }
                None => {
                    overlays.remove(provider);
                }
            }
        }
        {
            let mut pools = self
                .account_pools
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if accounts.is_empty() {
                pools.remove(provider);
            } else {
                pools.insert(provider.to_string(), accounts);
            }
        }
        // The pool roster feeds /v1/models; its 2s serialized-body cache
        // must not keep listing a deleted provider (or hide a new one).
        self.invalidate_models_cache();
    }

    pub fn invalidate_models_cache(&self) {
        self.models_cache_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// All accounts of a provider, in stable order (empty when the provider is
    /// served from static config/env only).
    pub fn accounts_for(&self, provider: &str) -> Vec<AccountCredential> {
        self.account_pools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
            .cloned()
            .unwrap_or_default()
    }

    /// Pick the account that should serve the next request for `provider`.
    ///
    /// Round-robin across accounts, skipping any whose own circuit is
    /// cooling. Returns `None` when the provider has no managed accounts, which
    /// tells the caller to fall back to the single config/env credential.
    ///
    /// Rotation is per-provider, which matches how the
    /// combo `RR_COUNTER` behaves: even spreading across accounts for
    /// consecutive requests, without adding a lock per request.
    /// Advance the shared account rotation cursor (selection tiebreak).
    pub fn next_account_cursor(&self, provider: &str) -> u64 {
        let mut cursors = self
            .account_cursors
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cursors.len() > 4096 && !cursors.contains_key(provider) {
            if let Some(victim) = cursors.keys().next().cloned() {
                cursors.remove(&victim);
            }
        }
        let cursor = cursors.entry(provider.to_string()).or_insert(0);
        let value = *cursor;
        *cursor = cursor.wrapping_add(1);
        value
    }

    pub fn pick_account(&self, provider: &str) -> Option<AccountCredential> {
        self.pick_account_for_model(provider, None)
    }

    /// Pick the account to serve `model` on `provider`.
    ///
    /// Accounts are filtered in two tiers so a rejection stays local to the key
    /// that received it: first drop accounts cooling on their own key, then —
    /// when a model is cooling on specific accounts — prefer accounts that are
    /// still allowed to serve *that model*. Falling back to the full roster
    /// keeps a fully-cooled provider usable (the caller's own cooldown checks
    /// decide whether to skip it), and matches the previous behaviour where an
    /// all-cooling pool still yields a candidate so half-open probing works.
    pub fn pick_account_for_model(
        &self,
        provider: &str,
        model: Option<&str>,
    ) -> Option<AccountCredential> {
        let accounts = self.accounts_for(provider);
        if accounts.is_empty() {
            return None;
        }
        if accounts.len() == 1 {
            return accounts.into_iter().next();
        }
        let key_free: Vec<AccountCredential> = accounts
            .iter()
            .filter(|a| {
                self.circuits
                    .cooldown_remaining_ms(&a.circuit_key(provider))
                    <= 0
            })
            .cloned()
            .collect();
        let pool = if key_free.is_empty() {
            accounts
        } else {
            key_free
        };
        // Narrow further by model verdict when one is known.
        let narrowed: Vec<AccountCredential> = match model {
            Some(m) => {
                let live: Vec<AccountCredential> = pool
                    .iter()
                    .filter(|a| {
                        self.circuits.account_model_cooldown_remaining_ms(
                            provider,
                            m,
                            &a.circuit_key(provider),
                        ) <= 0
                    })
                    .cloned()
                    .collect();
                if live.is_empty() {
                    pool
                } else {
                    live
                }
            }
            None => pool,
        };
        let n = narrowed.len() as u64;
        if n == 0 {
            return None;
        }
        let offset = self.next_account_cursor(provider) % n;
        narrowed.get(offset as usize).cloned()
    }

    /// Draw the next account for `provider`/`model`, skipping the credentials
    /// whose circuit keys are listed in `exclude` and any credential already
    /// cooling on this id.
    ///
    /// Used to retry one candidate after a credential-scoped quota refusal: the
    /// refusal belongs to the key that received it, so the same id must be tried
    /// on a sibling before it is cooled. Returns `None` once every account has
    /// been tried or is cooling, which is the signal to move on to the next
    /// candidate.
    ///
    /// The per-account model cooldown is honoured here rather than falling back
    /// to the full pool: a key that just answered 429 is not a retry candidate,
    /// and handing it back would spend one guaranteed refusal per attempt while
    /// a possibly-healthy sibling waits.
    pub fn pick_account_excluding(
        &self,
        provider: &str,
        model: Option<&str>,
        exclude: &[String],
    ) -> Option<AccountCredential> {
        let accounts = self.accounts_for(provider);
        let remaining: Vec<AccountCredential> = accounts
            .into_iter()
            .filter(|a| {
                let key = a.circuit_key(provider);
                if exclude.iter().any(|excluded| excluded == &key) {
                    return false;
                }
                match model {
                    Some(m) => {
                        self.circuits
                            .account_model_cooldown_remaining_ms(provider, m, &key)
                            <= 0
                            // A provider-wide verdict answers every key, so it
                            // must not hide a sibling that never refused.
                            && self.circuits.cooldown_remaining_ms(&key) <= 0
                    }
                    None => self.circuits.cooldown_remaining_ms(&key) <= 0,
                }
            })
            .collect();
        if remaining.is_empty() {
            return None;
        }
        // The cursor is shared with the normal rotation so a retry does not
        // restart from the same end of the list every time.
        let n = remaining.len() as u64;
        let offset = self.next_account_cursor(provider) % n;
        remaining.get(offset as usize).cloned()
    }

    /// base url resolution: overlay → config (toml/credentials/registry).
    pub fn base_url_for(&self, registry: &Registry, provider: &str) -> Option<String> {
        if let Some(c) = self
            .credentials_overlay
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
        {
            if c.enabled != Some(false) {
                if let Some(b) = c.base_url.clone().filter(|b| !b.trim().is_empty()) {
                    // A dashboard connection may still point at the retired
                    // OpenCode Zen inference surface; the registry default is
                    // the supported one now.
                    return Some(crate::opencode_free::normalize_base(provider, &b).unwrap_or(b));
                }
            }
        }
        self.config.base_url_for(registry, provider)
    }

    /// Resolve the pool egress for one dispatch (fail-closed).
    ///
    /// `required_proxy_url` is the account's own `proxy_url` (a raw URL), which
    /// is a **hard pin**: when it is set and cannot be dialled, the request is
    /// refused with `503 EGRESS_ERROR_CODE` instead of falling back to a direct
    /// dial from this host's real IP.
    ///
    /// A [`ResolvedEgress`](crate::upstream::egress::ResolvedEgress) cannot
    /// express the composed plan tiers (account/provider layer plus the
    /// gateway-wide chain, relay rewrites included), so when a plan applies
    /// this refuses rather than handing back an exit that bypasses the
    /// chain. Dispatch code must use [`Self::exit_for_egress`], which
    /// resolves every tier into the one [`Exit`](crate::upstream::executor::Exit).
    ///
    /// Returns `Ok(None)` only when no pin or plan applies, which is where
    /// the caller's ordinary direct client still applies.
    pub fn resolve_egress(
        &self,
        provider: &str,
        connection_id: &str,
        required_proxy_url: Option<&str>,
        _correlation_id: Option<&str>,
    ) -> Result<Option<crate::upstream::egress::ResolvedEgress>, ApiError> {
        match crate::upstream::egress::EgressPlan::resolve_parts_account(
            &self.proxies,
            provider,
            Some(connection_id),
            required_proxy_url,
        ) {
            Ok(plan) if plan.is_direct() => {}
            Ok(_) => {
                return Err(egress_unavailable(
                    "a composed egress plan applies; dispatch through exit_for_egress",
                ))
            }
            Err(reason) => return Err(egress_unavailable(&reason)),
        }
        let mut pool = self.proxy_pool.write().unwrap_or_else(|e| e.into_inner());

        // The account's own proxy_url. Register it as a pinned entry so
        // the pool builds (and caches) the one client that can dial it.
        let pinned_id = match required_proxy_url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(url) => match pool.adopt_required_url(connection_id, url) {
                Some(id) => Some(id),
                None => {
                    return Err(egress_unavailable(&format!(
                        "connection '{}' has an unusable proxy_url",
                        if connection_id.is_empty() {
                            "default"
                        } else {
                            connection_id
                        }
                    )))
                }
            },
            None => None,
        };

        match pool.resolve(pinned_id.as_deref()) {
            Ok(resolved) => Ok(resolved),
            Err(reason) => Err(egress_unavailable(&reason.message())),
        }
    }

    /// The persisted settings document as last loaded/refreshed.
    pub fn settings(&self) -> crate::server::settings::Settings {
        self.settings.read().map(|s| s.clone()).unwrap_or_default()
    }

    /// True once the operator has explicitly edited this settings
    /// group since it became live. Only then does it override boot
    /// config / live runtime (see `Settings::live_groups`).
    pub fn settings_group_live(&self, group: &str) -> bool {
        self.settings
            .read()
            .map(|s| s.group_live(group))
            .unwrap_or(false)
    }

    /// Re-fold the operator quota cutoffs into the quota tracker after
    /// an override edit, so the cutoff gates admission immediately.
    pub fn sync_quota_cutoffs(&self) {
        self.quota
            .set_provider_cutoffs(self.quota_overrides.cutoffs());
    }

    /// The resolved free-lane opt-in verdict in force right now.
    pub fn free_lane_opt_in(&self) -> crate::opencode_free::FreeLaneOptIn {
        self.free_lane_opt_in
            .read()
            .map(|v| *v)
            .unwrap_or_else(|_| crate::opencode_free::FreeLaneOptIn::disabled())
    }

    pub fn free_lane_enabled(&self) -> bool {
        self.free_lane_opt_in().enabled
    }

    /// Publish a just-saved settings document to every live consumer:
    /// selection, provider timeouts, compression defaults, prompt-cache
    /// preserve flag and log retention. Proxy defaults and the remaining
    /// prompt-cache toggles are read live from the document per request.
    pub fn refresh_settings(&self, settings: &crate::server::settings::Settings) {
        // Re-resolve the free-lane opt-in from the just-saved document so
        // a dashboard toggle takes effect immediately (discovery loop,
        // routing, listings) without a restart. Prior-use evidence is
        // re-read: it only matters while no explicit choice exists.
        let prior_use = self
            .provider_connections
            .all_unmasked()
            .iter()
            .any(|c| c.enabled && c.free_lane_account)
            || crate::opencode_free::prior_use_evidence(
                &self.config.data_dir,
                &self.config.opencode_free_session_memo_file,
            );
        let opt_in = crate::opencode_free::resolve_opt_in(
            self.config.opencode_free_enabled,
            settings.free_lane.enabled,
            prior_use,
        );
        if let Ok(mut slot) = self.free_lane_opt_in.write() {
            *slot = opt_in;
        }
        crate::opencode_free::set_background_enabled(
            opt_in.enabled && self.config.opencode_free_auto_update,
        );
        self.invalidate_models_cache();
        if let Ok(mut slot) = self.settings.write() {
            *slot = settings.clone();
        }
        if let Ok(mut config) = self.selection_config.write() {
            *config = effective_selection_config(settings);
        }
        let timeouts = self.effective_timeouts();
        self.upstream
            .set_timeouts(timeouts.connect_ms, timeouts.request_ms);
        if let Ok(mut pool) = self.proxy_pool.write() {
            pool.set_timeouts(timeouts.connect_ms, timeouts.request_ms);
        }
        // Derived limiters/retention follow the *effective* values,
        // not only the live group: unfreezing a group (reset to
        // gateway config) must revert them in this process too.
        // Applying only while live left the frozen rate/concurrency/
        // throttle limits and history retention in force until a
        // restart, while every effective-value reader (thinking,
        // timeouts, capacity) had already reverted. An inert group
        // resolves to boot config, which is what these were seeded
        // with, so a pre-migration document still changes nothing.
        let rl = self.effective_runtime_limits();
        self.rate.set_limits(rl.rate_rpm, rl.rate_min_interval_ms);
        self.circuits
            .set_concurrency_limit(rl.rate_concurrent_requests);
        if let Ok(mut throttles) = self.egress_throttles.write() {
            throttles.set_limits(rl.rate_rpm, rl.rate_min_interval_ms);
        }
        let retention_days = if settings.group_live("log_retention") {
            u64::from(settings.log_retention.max_age_days).max(1)
        } else {
            self.config
                .history_retention_days
                .unwrap_or(crate::history::DEFAULT_RETENTION_DAYS)
        };
        self.history.set_retention_days(retention_days);
        if settings.group_live("compression_defaults") || settings.group_live("prompt_cache") {
            // Compression defaults land in the live compression config and
            // persist to omniroute.toml, the same store POST /v1/compression
            // writes, so a restart keeps them without re-applying settings.
            // `preserve_system_prompt` lives in the prompt_cache group but
            // is consumed through the compression config, so editing that
            // group alone must apply (and persist) it too — gating it on
            // compression_defaults being live made a lone Prompt-cache
            // edit a silent no-op.
            let applied = if let Ok(mut c) = self.compression_config.write() {
                let before = serde_json::to_string(&*c).unwrap_or_default();
                if settings.group_live("compression_defaults") {
                    let d = &settings.compression_defaults;
                    c.enabled = d.enabled;
                    if let Some(mode) = crate::compression::CompressionMode::parse(&d.default_mode)
                    {
                        c.default_mode = mode;
                        if let Some(profile) =
                            crate::compression::CompressionMode::legacy_profile(&d.default_mode)
                        {
                            c.lrc_profile = profile.to_string();
                        }
                    }
                    c.auto_trigger_tokens = d.auto_trigger_tokens;
                    c.min_message_length = d.min_message_length;
                }
                if settings.group_live("prompt_cache") {
                    c.preserve_system_prompt = settings.prompt_cache.preserve_system_prompt;
                }
                // Change-gated persist: an unrelated settings PATCH
                // republishes the whole document and must not
                // rewrite omniroute.toml every time.
                (serde_json::to_string(&*c).unwrap_or_default() != before).then(|| c.clone())
            } else {
                None
            };
            if let Some(applied) = applied {
                if let Err(e) =
                    crate::config::persist_compression_config(&self.config.data_dir, &applied)
                {
                    tracing::warn!(error = %e,
                        "settings compression defaults applied live but not persisted");
                }
            }
        }
    }

    /// Combo strategy for a combo that names none: the live settings
    /// `proxy_defaults.default_strategy`, else `priority`.
    pub fn default_combo_strategy(&self) -> String {
        if self.settings_group_live("proxy_defaults") {
            let strategy = self.settings().proxy_defaults.default_strategy;
            if crate::router::combo::is_known_strategy(&strategy) {
                return strategy;
            }
        }
        "priority".to_string()
    }

    /// Request-log ring capacity: live `log_retention.max_entries`,
    /// else the historical 500.
    pub fn request_log_capacity(&self) -> usize {
        if self.settings_group_live("log_retention") {
            (self.settings().log_retention.max_entries as usize).clamp(100, 1_000_000)
        } else {
            500
        }
    }

    /// Runtime limits in force: live settings group, else boot config.
    pub fn effective_runtime_limits(&self) -> crate::server::settings::RuntimeLimits {
        if self.settings_group_live("runtime_limits") {
            return self.settings().runtime_limits;
        }
        let c = &self.config;
        crate::server::settings::RuntimeLimits {
            rate_rpm: c.rate_rpm,
            rate_min_interval_ms: c.rate_min_interval_ms,
            rate_concurrent_requests: c.rate_concurrent_requests,
            rate_max_wait_ms: c.rate_max_wait_ms,
            thinking_mode: c.thinking_mode.clone(),
            thinking_budget: c.thinking_budget,
            stream_readiness_timeout_ms: c.readiness_timeout_ms,
            stream_readiness_max_timeout_ms: c.readiness_max_timeout_ms,
            disconnect_grace_ms: c.disconnect_grace_ms,
        }
    }

    pub fn effective_timeouts(&self) -> EffectiveTimeouts {
        if self.settings_group_live("provider_defaults") {
            let d = self.settings().provider_defaults;
            return EffectiveTimeouts {
                request_ms: d.request_timeout_ms,
                connect_ms: d.connect_timeout_ms,
                stream_idle_ms: d.stream_idle_timeout_ms,
                heartbeat_ms: d.heartbeat_ms,
            };
        }
        EffectiveTimeouts {
            request_ms: self.config.request_timeout_ms,
            connect_ms: self.config.connect_timeout_ms,
            stream_idle_ms: self.config.stream_idle_timeout_ms,
            heartbeat_ms: self.config.heartbeat_ms,
        }
    }

    /// Request timeout for one connection: its extras override when set,
    /// else the effective global ceiling. This is the value real dispatch
    /// must use — extras used to reach only the connection probe.
    pub fn request_timeout_for(&self, connection_id: &str) -> u64 {
        let global = self.effective_timeouts().request_ms;
        if connection_id.is_empty() {
            return global;
        }
        let extras = self.provider_connections.extras(connection_id);
        crate::server::providers_admin::effective_timeout_ms(&extras, global)
    }

    /// Resolve the exit for one dispatch and build the [`Exit`] the executor
    /// needs. This is the one egress resolution every dispatch lane shares.
    ///
    /// Precedence: the account's own `proxy_url` pin, else the provider-level
    /// assignment, as the plan's layer — with the gateway-wide upstream chain
    /// composed underneath either (a pin does not bypass the chain; two
    /// tunnels, or two relays, refuse instead of silently dropping a hop).
    /// A direct plan is the ordinary direct dial. Clients come from the
    /// bounded per-plan cache, never built fresh per request (reqwest cannot
    /// set a proxy per request).
    ///
    /// Fail-closed: any unresolvable *required* or plan egress is an error
    /// here (`503 EGRESS_ERROR_CODE`); it must never dial directly.
    pub fn exit_for_egress(
        &self,
        provider: &str,
        connection_id: &str,
        required_proxy_url: Option<&str>,
        target_url: &str,
        _correlation_id: Option<&str>,
        mut headers: Vec<(String, String)>,
    ) -> Result<(crate::upstream::executor::Exit, Vec<(String, String)>), ApiError> {
        use crate::upstream::executor::Exit;
        // Per-connection custom headers ride real dispatch, not just the
        // probe: they win over registry-derived headers of the same name
        // (a custom gateway often needs its own auth/tenant header), and
        // relay headers appended below still win over them.
        if !connection_id.is_empty() {
            let extras = self.provider_connections.extras(connection_id);
            for (name, value) in crate::server::providers_admin::effective_headers(&extras) {
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
                headers.push((name, value));
            }
        }
        // Plan tiers: account pin > provider assignment, composed with the
        // global chain. A tier that is configured but cannot be built fails
        // the request closed — it never degrades to a direct dial.
        let resolved_plan = crate::upstream::egress::EgressPlan::resolve_parts_account(
            &self.proxies,
            provider,
            Some(connection_id),
            required_proxy_url,
        );
        // Settings `proxy_defaults.egress_proxy_url` is the fallback egress
        // for traffic with no pin, assignment or chain of its own. It only
        // speaks when the plan above resolved direct, and then it is a hard
        // pin: an unusable fallback fails closed, never dials direct.
        let resolved_plan = match resolved_plan {
            Ok(plan)
                if plan.is_direct()
                    && required_proxy_url.is_none()
                    && self.proxies.proxies_enabled() =>
            {
                match self
                    .settings_group_live("proxy_defaults")
                    .then(|| self.settings().proxy_defaults.egress_proxy_url)
                    .flatten()
                    .filter(|u| !u.trim().is_empty())
                {
                    Some(fallback) => crate::upstream::egress::EgressPlan::resolve_parts(
                        &self.proxies,
                        provider,
                        Some(fallback.trim()),
                    ),
                    None => Ok(plan),
                }
            }
            other => other,
        };
        match resolved_plan {
            Ok(plan) if !plan.is_direct() => {
                let client = self
                    .proxies
                    .client_for(
                        &plan,
                        self.effective_timeouts().connect_ms,
                        self.effective_timeouts().request_ms,
                    )
                    .map_err(|e| egress_unavailable(&e))?;
                let relayed = plan
                    .relay_url_for(target_url)
                    .map_err(|e| egress_unavailable(&e))?;
                // The relay envelope wins over any same-named custom
                // header: a stale x-relay-target would send the worker
                // (and the provider key) somewhere else entirely.
                if plan.relay().is_some() {
                    headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case(crate::upstream::egress::RELAY_TARGET_HEADER)
                            && !k.eq_ignore_ascii_case(crate::upstream::egress::RELAY_PATH_HEADER)
                            && !k.eq_ignore_ascii_case(crate::upstream::egress::RELAY_AUTH_HEADER)
                    });
                }
                headers.extend(
                    plan.headers_for(target_url)
                        .map_err(|e| egress_unavailable(&e))?,
                );
                // A relay plan always addresses the relay endpoint, even
                // when it happens to spell the same as the target.
                let url_override = if plan.relay().is_some() || relayed != target_url {
                    Some(relayed)
                } else {
                    None
                };
                return Ok((
                    Exit::Pinned {
                        client,
                        url_override,
                        egress_key: plan.throttle_key(),
                        tunnel_url: plan
                            .proxy_url()
                            .filter(|u| {
                                // Scheme case is operator-typed; parse it
                                // rather than prefix-matching, or an
                                // `HTTP://` pin silently skips the tunnel.
                                reqwest::Url::parse(u)
                                    .is_ok_and(|p| matches!(p.scheme(), "http" | "https"))
                            })
                            .map(str::to_string),
                    },
                    headers,
                ));
            }
            Ok(_) => {}
            Err(reason) => return Err(egress_unavailable(&reason)),
        }

        // Direct plan: the ordinary direct dial.
        Ok((Exit::Direct, headers))
    }

    /// Record a dispatch outcome on the pool so health tracks reality:
    /// a success clears the failing streak, a failure accumulates toward it.
    pub fn record_egress_outcome(&self, entry_id: &str, latency_ms: Option<u64>) {
        let mut pool = self.proxy_pool.write().unwrap_or_else(|e| e.into_inner());
        match latency_ms {
            Some(ms) => pool.record_success(entry_id, ms),
            None => pool.record_failure(entry_id),
        }
    }

    /// Milliseconds until this egress bucket admits the next request
    /// (0 = now). Keyed on the exit address, not the credential.
    pub fn egress_next_slot_ms(&self, egress_key: &str) -> u64 {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.egress_throttles
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .next_slot_ms(egress_key, now_ms)
    }

    /// Record one request against its egress bucket.
    pub fn record_egress_hit(&self, egress_key: &str) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.egress_throttles
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record(egress_key, now_ms);
    }

    /// Queue for a slot in this egress bucket, recording the hit atomically
    /// with the grant so concurrent waiters cannot all pass on one slot.
    /// Returns false when no slot opened within `max_wait` (nothing is
    /// recorded then). Keyed on the exit, so every credential sharing the
    /// egress shares the bucket.
    pub async fn wait_egress_slot(&self, egress_key: &str, max_wait: std::time::Duration) -> bool {
        // A bucket releases within its 60s window; waiting longer only
        // queues behind newer arrivals, and an unbounded config value
        // must not overflow the deadline.
        let max_wait = max_wait.min(std::time::Duration::from_secs(65));
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let wait_ms = {
                let mut throttles = self
                    .egress_throttles
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let wait_ms = throttles.next_slot_ms(egress_key, now_ms);
                if wait_ms == 0 {
                    throttles.record(egress_key, now_ms);
                }
                wait_ms
            };
            if wait_ms == 0 {
                return true;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms).min(remaining)).await;
        }
    }
}

/// The one place a refused egress becomes an API error. `503` + `EGRESS_ERROR_CODE`
/// so a client can tell "the exit is down, retry through another" apart from a
/// credential or model problem, and so a silent direct dial is impossible.
fn egress_unavailable(detail: &str) -> ApiError {
    let mut error = ApiError::new(503, detail);
    error.code = crate::upstream::egress::EGRESS_ERROR_CODE.to_string();
    error
}

/// Path of the gateway-wide system prompt setting.
fn custom_prompt_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("custom-system-prompt.txt")
}

fn load_custom_system_prompt(data_dir: &std::path::Path) -> Option<String> {
    crate::read_regular_file_to_string(&custom_prompt_path(data_dir))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl AppState {
    pub fn custom_system_prompt(&self) -> Option<String> {
        self.system_prompt
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn reload_custom_system_prompt(&self) {
        *self
            .system_prompt
            .write()
            .unwrap_or_else(|e| e.into_inner()) = load_custom_system_prompt(&self.config.data_dir);
    }

    /// Checked set for management writes: compare, persist and
    /// publish under the write lock, so a stale admin no-op
    /// cannot land after an operator change and undo it.
    /// `Err(None)` = admin key tried to change it; `Err(Some(e))`
    /// = persist failure.
    pub fn set_custom_system_prompt_checked(
        &self,
        value: Option<String>,
        admin_credential: bool,
    ) -> Result<(), Option<String>> {
        let mut slot = self
            .system_prompt
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if admin_credential && *slot != value {
            return Err(None);
        }
        let path = custom_prompt_path(&self.config.data_dir);
        match &value {
            Some(v) => crate::write_secret_file(&path, v)
                .map_err(|e| Some(format!("failed to persist custom system prompt: {e}")))?,
            None => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(Some(format!(
                        "failed to delete custom system prompt file: {e}"
                    )))
                }
            },
        }
        *slot = value;
        Ok(())
    }

    /// Persist the gateway-wide system prompt (empty/None clears it).
    pub fn set_custom_system_prompt(&self, value: Option<String>) -> Result<(), String> {
        let path = custom_prompt_path(&self.config.data_dir);
        // Persist first: a failed write is a failed save, not a
        // success that reverts on restart.
        match &value {
            Some(v) => crate::write_secret_file(&path, v)
                .map_err(|e| format!("failed to persist custom system prompt: {e}"))?,
            None => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("failed to delete custom system prompt file: {e}")),
            },
        }
        *self
            .system_prompt
            .write()
            .unwrap_or_else(|e| e.into_inner()) = value;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::FailureKind;

    /// A disabled credentials entry disables the provider as a unit: a
    /// tuning base URL must not resurrect it as a keyless lane.
    #[test]
    fn disabled_credentials_entry_blocks_tuning_base_url() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state.config.tuning.insert(
            "openai".into(),
            crate::config::ProviderTuning {
                base_url: Some("http://127.0.0.1:9/v1".into()),
                ..Default::default()
            },
        );
        assert!(
            state.config_credential_available("openai"),
            "tuning base URL alone is a deliberate keyless lane"
        );
        state.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                enabled: Some(false),
                ..Default::default()
            },
        );
        assert!(
            !state.config_credential_available("openai"),
            "disabled credentials entry must override the tuning base URL"
        );
    }

    /// The request log is a 500-entry ring, so anything counted from a snapshot
    /// stops growing once traffic passes that much. The cumulative counters must
    /// keep every request.
    #[test]
    fn cumulative_model_counters_survive_ring_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for i in 0..1_000 {
            state.log_request(RequestLogEntry {
                id: String::new(),
                ts_ms: i as u128,
                model: "m".into(),
                combo: Some("c".into()),
                combo_known: true,
                routed_model: Some("p/m".into()),
                provider: Some("p".into()),
                account: None,
                requester: None,
                api_key_id: None,
                endpoint: "/v1/chat/completions".into(),
                reasoning_effort: None,
                client_ip: None,
                status: if i % 10 == 0 { 500 } else { 200 },
                latency_ms: 10,
                tokens_saved: 0,
                compressed: false,
                prompt_tokens: 0,
                completion_tokens: 0,
                stream: false,
                selection_reason: None,
                is_fallback: None,

                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                neurons: 0.0,
                request_id: String::new(),
            });
        }
        // The ring has already dropped the first half…
        assert_eq!(
            state.request_log_snapshot(usize::MAX).len(),
            500,
            "the log is a 500-entry ring"
        );
        // …but the cumulative counter still knows about all 1,000.
        let map = state
            .model_aggregates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let agg = map
            .get(&("c".to_string(), "p/m".to_string()))
            .expect("the combo/model was recorded");
        assert_eq!(agg.requests, 1_000, "no request may be lost to rotation");
        assert_eq!(agg.errors, 100, "every tenth request failed");
        assert_eq!(agg.latency_total, 10_000, "latency sums survive too");
    }

    fn combo_entry(status: u16) -> RequestLogEntry {
        RequestLogEntry {
            id: String::new(),
            ts_ms: 1,
            model: "m".into(),
            combo: Some("c".into()),
            combo_known: true,
            routed_model: Some("p/m".into()),
            provider: Some("p".into()),
            account: None,
            requester: None,
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms: 10,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 0,
            completion_tokens: 0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            request_id: String::new(),
        }
    }

    #[test]
    fn aggregates_and_audit_survive_restart_without_double_counting() {
        let dir = tempfile::tempdir().unwrap();
        {
            let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
            for i in 0..10 {
                state.log_request(combo_entry(if i == 0 { 500 } else { 200 }));
            }
            state.audit("auth.login", "password accepted", true);
            state.audit("combo.upsert", "name=c", true);
            state.flush_persisted_state();
        }
        // Restart twice: snapshot is source of truth, history not re-added.
        for _ in 0..2 {
            let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
            let map = state.model_aggregates.lock().unwrap();
            let agg = map.get(&("c".to_string(), "p/m".to_string())).unwrap();
            assert_eq!(agg.requests, 10);
            assert_eq!(agg.errors, 1);
            assert_eq!(agg.latency_total, 100);
            drop(map);
            let audit = state.audit_snapshot(10);
            assert_eq!(audit.len(), 2);
            assert_eq!(audit[0].action, "combo.upsert");
            state.flush_persisted_state();
        }
    }

    #[test]
    fn corrupt_aggregates_quarantined_and_audit_skips_bad_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("model-aggregates.json"), "{nope").unwrap();
        let audit_dir = dir.path().join("audit");
        std::fs::create_dir_all(&audit_dir).unwrap();
        let today = crate::history::day_key(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        );
        std::fs::write(
            audit_dir.join(format!("{today}.jsonl")),
            format!(
                "{{truncated\n{{\"ts_ms\":{},\"action\":\"x\",\"detail\":\"y\",\"ok\":true}}\n",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis()
            ),
        )
        .unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        assert!(state.model_aggregates.lock().unwrap().is_empty());
        assert!(!dir.path().join("model-aggregates.json").exists());
        let audit = state.audit_snapshot(10);
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].action, "x");
    }

    #[test]
    fn free_lane_off_hides_lane_models_but_keeps_paid_connection_models() {
        let _guard = crate::opencode_free::test_lock();
        crate::opencode_free::install_live(vec!["big-pickle".to_string()]);
        let (_dir, state) = state_with_connection(serde_json::json!({
            "id": "zen",
            "provider": "opencode-zen",
            "name": "Zen",
            "api_key": "k",
            "baseUrl": "https://opencode.ai/inference/openai/v1",
            "models": ["paid-model-x"],
            "enabled": true
        }));
        // for_tests pins the lane on (env-style); set the resolved verdict
        // to the production fresh-install value to exercise the gates.
        *state.free_lane_opt_in.write().unwrap() = crate::opencode_free::FreeLaneOptIn::disabled();
        let models = state.models_for_provider("opencode-zen");
        assert!(
            !models.iter().any(|m| m == "big-pickle"),
            "free-lane model advertised while opted out: {models:?}"
        );
        assert!(
            models.iter().any(|m| m == "paid-model-x"),
            "paid model on the operator's own connection must stay: {models:?}"
        );
        assert!(
            !state
                .providers_with_keys()
                .contains(&"opencode".to_string()),
            "keyless built-in provider must not be routable while opted out"
        );
    }

    #[test]
    fn managed_compatible_connections_are_registered_on_boot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            serde_json::json!([{
                "id": "kaopu",
                "provider": "openai-compatible-kaopu",
                "name": "考谱AI",
                "api_key": "k",
                "baseUrl": "https://api.kaopu.test/v1",
                "models": ["kaopu-model"],
                "synced_models": ["kaopu-synced"],
                "enabled": true
            }])
            .to_string(),
        )
        .unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        assert!(state.registry.get("openai-compatible-kaopu").is_some());
        assert!(state
            .providers_with_keys()
            .contains(&"openai-compatible-kaopu".to_string()));
        assert_eq!(
            state.models_for_provider("openai-compatible-kaopu"),
            vec!["kaopu-model", "kaopu-synced"]
        );
    }

    /// Write one provider connection file and return a state built on it.
    fn state_with_connection(conn: serde_json::Value) -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            serde_json::json!([conn]).to_string(),
        )
        .unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        (dir, state)
    }

    #[test]
    fn a_synced_connection_hides_the_builtin_registry_models() {
        // `opencode-zen` carries a static built-in seed list in the registry.
        // Once a connection has synced its upstream list, that input list is
        // authoritative: the seeds must not be listed next to the synced ids.
        let (_dir, state) = state_with_connection(serde_json::json!({
            "id": "zen",
            "provider": "opencode-zen",
            "name": "Zen",
            "api_key": "k",
            "baseUrl": "https://opencode.ai/inference/openai/v1",
            "models": [],
            "synced_models": ["synced-only-model"],
            "synced_at_ms": 1_790_000_000_000_u64,
            "enabled": true
        }));
        let builtin = state.registry.models_for("opencode-zen");
        assert!(
            !builtin.is_empty(),
            "fixture needs registry seeds to be meaningful"
        );
        let models = state.models_for_provider("opencode-zen");
        assert_eq!(
            models,
            vec!["synced-only-model".to_string()],
            "only synced ids may remain"
        );
        for seed in builtin {
            assert!(
                !models.contains(&seed),
                "built-in seed {seed} leaked: {models:?}"
            );
        }
    }

    #[test]
    fn a_synced_provider_also_drops_the_live_free_roster() {
        // The free-lane live directory is a second built-in source. It must
        // also stand down once the provider has an authoritative synced list,
        // otherwise the roster ids reappear beside the synced ones.
        let _guard = crate::opencode_free::test_lock();
        crate::opencode_free::install_live(vec!["roster-only-free".to_string()]);
        let unsynced = state_with_connection(serde_json::json!({
            "id": "zen",
            "provider": "opencode-zen",
            "name": "Zen",
            "api_key": "k",
            "synced_models": [],
            "synced_at_ms": 0,
            "enabled": true
        }))
        .1;
        assert!(
            unsynced
                .models_for_provider("opencode-zen")
                .contains(&"roster-only-free".to_string()),
            "before a sync the live roster is a legitimate source"
        );

        let synced = state_with_connection(serde_json::json!({
            "id": "zen",
            "provider": "opencode-zen",
            "name": "Zen",
            "api_key": "k",
            "synced_models": ["synced-only-model"],
            "synced_at_ms": 1_790_000_000_000_u64,
            "enabled": true
        }))
        .1;
        let models = synced.models_for_provider("opencode-zen");
        assert!(
            !models.contains(&"roster-only-free".to_string()),
            "roster leaked: {models:?}"
        );
        assert_eq!(models, vec!["synced-only-model".to_string()]);
    }

    #[test]
    fn a_connection_that_never_synced_keeps_the_registry_seeds() {
        let (_dir, state) = state_with_connection(serde_json::json!({
            "id": "kaopu",
            "provider": "openai-compatible-kaopu",
            "name": "考谱AI",
            "api_key": "k",
            "baseUrl": "https://api.kaopu.test/v1",
            "models": ["hand-added"],
            "synced_models": ["upstream-a"],
            "synced_at_ms": 0,
            "enabled": true
        }));
        let models = state.models_for_provider("openai-compatible-kaopu");
        // No sync stamp: the registry seeds (registered from the connection's
        // own lists) are the only source, so nothing is filtered out.
        assert!(models.contains(&"hand-added".to_string()));
        assert!(models.contains(&"upstream-a".to_string()));
    }

    fn state_with_connections(conns: serde_json::Value) -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            conns.to_string(),
        )
        .unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        (dir, state)
    }

    fn two_accounts() -> (tempfile::TempDir, AppState) {
        state_with_connections(serde_json::json!([
            {"id": "conn-a", "provider": "opencode-go", "name": "primary",
             "api_key": "key-a", "enabled": true},
            {"id": "conn-b", "provider": "opencode-go", "name": "backup",
             "api_key": "key-b", "enabled": true}
        ]))
    }

    #[test]
    fn provider_cooldown_triple_and_stale_gates_stay_consistent() {
        let (_dir, state) = two_accounts();
        let runtime = |state: &AppState| {
            state
                .provider_runtime_snapshot()
                .into_iter()
                .find(|row| row.id == "opencode-go")
                .expect("opencode-go runtime row")
        };
        // One account cooling, sibling fresh: provider is not
        // cooling, and ms/reason/scope/model must say so together.
        state.circuits.record_failure(
            "opencode-go#conn-a",
            crate::errors::FailureKind::RateLimit,
            false,
            crate::registry::AuthType::ApiKey,
        );
        let row = runtime(&state);
        assert_eq!(row.cooling_accounts, 1);
        assert_eq!(row.cooldown_ms, 0);
        assert_eq!(row.cooldown_reason, None);
        assert_eq!(row.cooldown_scope, None);
        assert_eq!(row.cooldown_model, None);
        // Stale learned gates for delisted model ids, more of them
        // than known models, must not mark every account blocked.
        let (_dir2, state) = two_accounts();
        let known = state.models_for_provider("opencode-go").len();
        let signal = crate::router::ratelimit::RateLimitSignal {
            retry_after_ms: Some(60_000),
            ..Default::default()
        };
        let now = crate::router::quota::now_ms();
        for account in ["conn-a", "conn-b"] {
            for i in 0..=known {
                state.ratelimit.record_rate_limited(
                    "opencode-go",
                    &format!("delisted-{i}"),
                    account,
                    10,
                    &signal,
                    now,
                );
            }
        }
        let row = runtime(&state);
        assert_eq!(row.cooling_accounts, 0, "stale gates blocked accounts");
        assert_eq!(row.cooldown_ms, 0);
        assert_eq!(row.cooldown_reason, None);
    }

    #[test]
    fn grouped_models_match_old_per_provider_scans() {
        // Synced sibling pair: authoritative list, a model hidden
        // by each sibling, duplicates across siblings. Unsynced
        // provider keeps registry seeds; its disabled synced
        // sibling (which would make the list authoritative and
        // hide the declared model) must stay ignored.
        let (_dir, state) = state_with_connections(serde_json::json!([
            {"id": "a1", "provider": "openai", "name": "a1", "api_key": "k1",
             "models": ["c-model"], "synced_models": ["b-model", "a-model"],
             "synced_at_ms": 1, "hidden_models": ["a-model"], "enabled": true},
            {"id": "a2", "provider": "openai", "name": "a2", "api_key": "k2",
             "models": ["d-model", "b-model"], "hidden_models": ["d-model"],
             "enabled": true},
            {"id": "g1", "provider": "groq", "name": "g1", "api_key": "k3",
             "models": ["zz-groq-model"], "enabled": true},
            {"id": "g2", "provider": "groq", "name": "g2", "api_key": "k4",
             "synced_models": ["disabled-only"], "synced_at_ms": 1,
             "hidden_models": ["zz-groq-model"], "enabled": false}
        ]));
        // Connectionless and unknown providers included, plus a
        // repeat (judged once, one map entry).
        let providers: Vec<String> = ["openai", "groq", "claude", "zz-nope", "openai"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let grouped = state.models_for_providers(&providers);
        assert_eq!(grouped.len(), 4);
        for provider in &providers {
            assert_eq!(
                grouped.get(provider),
                Some(&state.models_for_provider(provider)),
                "grouped models diverged for {provider}"
            );
        }
        assert_eq!(
            grouped["openai"],
            vec!["b-model".to_string(), "c-model".to_string()],
            "synced/hidden fixture"
        );
        assert!(grouped["groq"].contains(&"zz-groq-model".to_string()));
        assert!(!grouped["groq"].contains(&"disabled-only".to_string()));
        assert!(state.models_for_providers(&[]).is_empty());
        // The snapshot consuming the grouped scan keeps registry
        // id order, one row per id.
        let row_ids: Vec<String> = state
            .provider_runtime_snapshot()
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(row_ids, state.registry.ids());
    }

    /// Both accounts must be reachable: round-robin hands consecutive requests
    /// to different keys instead of always using whichever was saved last.
    #[test]
    fn consecutive_requests_rotate_across_accounts() {
        let (_dir, state) = two_accounts();
        let mut seen: Vec<String> = (0..4)
            .map(|_| {
                state
                    .pick_account("opencode-go")
                    .expect("an account")
                    .label()
            })
            .collect();
        assert_eq!(seen.len(), 4);
        // Two picks of each within four draws.
        seen.sort();
        assert_eq!(seen, vec!["backup", "backup", "primary", "primary"]);
    }

    /// A provider with no managed account returns None so the caller keeps
    /// using the config/env credential.
    #[test]
    fn an_unmanaged_provider_has_no_account_pool() {
        let (_dir, state) = two_accounts();
        assert!(state.pick_account("openrouter").is_none());
        assert!(state.accounts_for("openrouter").is_empty());
    }

    /// A cooling account is skipped rather than repeatedly chosen: the whole
    /// point of per-account state is that one exhausted key must not consume
    /// the requests its sibling could serve.
    #[test]
    fn a_cooling_account_is_skipped() {
        let (_dir, state) = two_accounts();
        let accounts = state.accounts_for("opencode-go");
        let cooling = accounts
            .iter()
            .find(|a| a.label() == "primary")
            .unwrap()
            .clone();
        // Park only that account's own circuit key.
        state.circuits.record_failure(
            &cooling.circuit_key("opencode-go"),
            crate::errors::FailureKind::RateLimit,
            false,
            crate::registry::AuthType::ApiKey,
        );
        for _ in 0..4 {
            let picked = state.pick_account("opencode-go").expect("an account");
            assert_eq!(
                picked.label(),
                "backup",
                "a cooling account must be skipped"
            );
        }
    }

    /// The account circuit key must be namespaced: a shared key would let one
    /// account's cooldown park its siblings (the bug this replaces).
    #[test]
    fn account_circuit_keys_do_not_collide() {
        let (_dir, state) = two_accounts();
        let keys: Vec<String> = state
            .accounts_for("opencode-go")
            .iter()
            .map(|a| a.circuit_key("opencode-go"))
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert!(keys.iter().all(|k| k.starts_with("opencode-go#")));
        assert!(
            !keys.iter().any(|k| k == "opencode-go"),
            "must not reuse the provider key"
        );
    }

    /// A 429 answers the key that sent it. Cooling `provider|model` parked the
    /// id for every account after one key's burst, so a request failed with
    /// `attempts: 0` while sibling keys still had quota. The verdict must stay
    /// on the account that received it.
    #[test]
    fn a_model_cooldown_on_one_account_leaves_siblings_usable() {
        let (_dir, state) = two_accounts();
        let provider = "opencode-go";
        let model = "deepseek-v4.1-flash";
        let accounts = state.accounts_for(provider);
        let hot = accounts
            .iter()
            .find(|a| a.label() == "primary")
            .unwrap()
            .clone();

        state.circuits.record_account_model_failure(
            provider,
            model,
            &hot.circuit_key(provider),
            crate::errors::FailureKind::RateLimit,
            false,
        );

        // The rejected account reports a cooldown for this model...
        assert!(
            state.circuits.account_model_cooldown_remaining_ms(
                provider,
                model,
                &hot.circuit_key(provider)
            ) > 0
        );
        // ...its sibling does not, and keeps being selected.
        for _ in 0..4 {
            let picked = state
                .pick_account_for_model(provider, Some(model))
                .expect("an account");
            assert_ne!(
                picked.label(),
                "primary",
                "the account being cooled for this model must not be picked"
            );
        }
    }

    /// A retry after a credential-scoped refusal must reach a *different* key.
    /// Returning one that is already cooling on this id would spend a
    /// guaranteed 429 per attempt while a healthy sibling waits, and once every
    /// key had refused the loop would keep re-picking the same one.
    #[test]
    fn pick_account_excluding_skips_accounts_cooling_on_this_model() {
        let (_dir, state) = two_accounts();
        let provider = "opencode-go";
        let model = "some-model";
        let primary = state
            .accounts_for(provider)
            .into_iter()
            .find(|a| a.label() == "primary")
            .expect("the primary account");

        state.circuits.record_account_model_failure(
            provider,
            model,
            &primary.circuit_key(provider),
            FailureKind::RateLimit,
            false,
        );

        let picked = state
            .pick_account_excluding(provider, Some(model), &[])
            .expect("the sibling is still eligible");
        assert_eq!(
            picked.label(),
            "backup",
            "the cooling account must be skipped"
        );

        // With every key cooling there is nothing left to retry: the caller
        // must be told so it can move on to the next candidate.
        let backup = state
            .accounts_for(provider)
            .into_iter()
            .find(|a| a.label() == "backup")
            .expect("the backup account");
        state.circuits.record_account_model_failure(
            provider,
            model,
            &backup.circuit_key(provider),
            FailureKind::RateLimit,
            false,
        );
        assert!(
            state
                .pick_account_excluding(provider, Some(model), &[])
                .is_none(),
            "no account is left to retry once every key is cooling"
        );
    }

    /// Without a model-scoped verdict every account stays eligible, so rotation
    /// still spreads load.
    #[test]
    fn pick_account_for_model_rotates_when_nothing_is_cooling() {
        let (_dir, state) = two_accounts();
        let labels: Vec<String> = (0..4)
            .map(|_| {
                state
                    .pick_account_for_model("opencode-go", Some("some-model"))
                    .expect("an account")
                    .label()
            })
            .collect();
        let unique: std::collections::HashSet<&String> = labels.iter().collect();
        assert_eq!(
            unique.len(),
            2,
            "both accounts must participate: {labels:?}"
        );
    }

    /// The request log must name the account that served the request: the
    /// dashboard's "recent requests" shows it as its own column, and without it
    /// an idle account of a multi-account provider stays invisible.
    #[test]
    fn a_log_entry_can_name_the_serving_account() {
        let (_dir, state) = two_accounts();
        state.log_request(RequestLogEntry {
            id: String::new(),
            ts_ms: 1,
            model: "combo-x".into(),
            combo: Some("combo-x".into()),
            combo_known: true,
            routed_model: Some("opencode-go/m".into()),
            provider: Some("opencode-go".into()),
            account: Some("backup".into()),
            requester: Some("laptop-key".into()),
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: None,
            client_ip: None,
            status: 200,
            latency_ms: 5,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 1,
            completion_tokens: 1,
            stream: false,
            selection_reason: None,
            is_fallback: None,

            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            request_id: String::new(),
        });
        let row = state
            .request_log_snapshot(1)
            .into_iter()
            .next()
            .expect("a row");
        assert_eq!(row.account.as_deref(), Some("backup"));
        // Serialized for /v1/logs: the dashboard reads `account` directly.
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["account"], serde_json::json!("backup"));
        assert_eq!(json["requester"], serde_json::json!("laptop-key"));
    }

    /// A single-credential provider omits the field rather than sending null, so
    /// the dashboard's column stays clean for the common case.
    #[test]
    fn an_accountless_log_entry_omits_the_field() {
        let row = RequestLogEntry {
            id: String::new(),
            ts_ms: 1,
            model: "m".into(),
            combo: None,
            combo_known: true,
            routed_model: None,
            provider: Some("openrouter".into()),
            account: None,
            requester: None,
            api_key_id: None,
            endpoint: String::new(),
            reasoning_effort: None,
            client_ip: None,
            status: 200,
            latency_ms: 1,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 0,
            completion_tokens: 0,
            stream: false,
            selection_reason: None,
            is_fallback: None,

            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            request_id: String::new(),
        };
        let json = serde_json::to_value(&row).unwrap();
        assert!(
            json.get("account").is_none(),
            "unmanaged traffic must not carry an account"
        );
    }

    /// The pool follows the connection store: a deleted account stops being
    /// handed out.
    #[test]
    fn removing_an_account_drops_it_from_the_pool() {
        let (_dir, state) = two_accounts();
        assert_eq!(state.accounts_for("opencode-go").len(), 2);
        state.refresh_account_pool(
            "opencode-go",
            vec![AccountCredential {
                free_lane_account: false,
                connection_id: "conn-a".into(),
                name: "primary".into(),
                api_key: Some("key-a".into()),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                proxy_url: None,
            }],
        );
        let remaining = state.accounts_for("opencode-go");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].label(), "primary");
        // The provider-level overlay follows the pool: it names the
        // remaining account, and emptying the pool removes it so a
        // deleted account's key cannot keep serving account-less routes.
        assert_eq!(state.api_key_for("opencode-go").as_deref(), Some("key-a"));
        state.refresh_account_pool("opencode-go", Vec::new());
        assert!(state
            .credentials_overlay
            .read()
            .unwrap()
            .get("opencode-go")
            .is_none());
    }

    fn proxy_record(
        id: &str,
        kind: crate::server::proxies_admin::ProxyKind,
        url: &str,
    ) -> crate::server::proxies_admin::Proxy {
        crate::server::proxies_admin::Proxy {
            id: id.into(),
            name: id.into(),
            kind,
            url: url.into(),
            username: None,
            password: None,
            relay_token: None,
            enabled: true,
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        }
    }

    /// An account pin composes with the global chain instead of bypassing
    /// it: a relay chain is addressed verbatim with the target in the
    /// x-relay-* envelope while the pin remains the tunnel, and the
    /// client comes from the bounded cache, built once.
    #[test]
    fn an_account_pin_composes_with_the_global_chain() {
        use crate::server::proxies_admin::{ProxyKind, UpstreamChain};
        use crate::upstream::executor::Exit;
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let mut relay = proxy_record("chain-relay", ProxyKind::CfRelay, "https://relay.example");
        relay.relay_token = Some("relay-test-token".into());
        state.proxies.upsert(relay).unwrap();
        state
            .proxies
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("chain-relay".into()),
            })
            .unwrap();

        for _ in 0..2 {
            let (exit, headers) = state
                .exit_for_egress(
                    "codex",
                    "conn-1",
                    Some("http://127.0.0.1:3128"),
                    "https://api.example/responses",
                    None,
                    Vec::new(),
                )
                .unwrap();
            match exit {
                Exit::Pinned {
                    url_override,
                    egress_key,
                    tunnel_url,
                    ..
                } => {
                    assert_eq!(
                        url_override.as_deref(),
                        Some("https://relay.example"),
                        "the chain relay endpoint is addressed verbatim on top of the pin"
                    );
                    assert_eq!(tunnel_url.as_deref(), Some("http://127.0.0.1:3128"));
                    assert_eq!(egress_key, "https://r***.example:443");
                }
                Exit::Direct => panic!("a pin plus chain must never resolve direct"),
            }
            assert!(headers
                .iter()
                .any(|(k, v)| k == "x-relay-auth" && v == "relay-test-token"));
            assert!(headers
                .iter()
                .any(|(k, v)| k == "x-relay-target" && v == "https://api.example"));
            assert!(headers
                .iter()
                .any(|(k, v)| k == "x-relay-path" && v == "/responses"));
        }
        assert_eq!(
            state.proxies.client_count(),
            1,
            "the pinned client is cached and reused, never rebuilt per dispatch"
        );
    }

    /// Two tunnels cannot compose in one client, so a tunnel pin under a
    /// tunnel chain fails closed instead of silently dropping the chain
    /// (the old pin path) or the pin.
    #[test]
    fn a_tunnel_pin_under_a_tunnel_chain_fails_closed() {
        use crate::server::proxies_admin::{ProxyKind, UpstreamChain};
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .proxies
            .upsert(proxy_record(
                "chain-tunnel",
                ProxyKind::Http,
                "http://127.0.0.1:3129",
            ))
            .unwrap();
        state
            .proxies
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("chain-tunnel".into()),
            })
            .unwrap();
        let err = match state.exit_for_egress(
            "codex",
            "conn-1",
            Some("http://127.0.0.1:3128"),
            "https://api.example/responses",
            None,
            Vec::new(),
        ) {
            Ok(_) => panic!("two tunnels must not resolve to an exit"),
            Err(err) => err,
        };
        assert_eq!(err.status, 503);
        assert_eq!(err.code, crate::upstream::egress::EGRESS_ERROR_CODE);
    }

    /// Extras used to reach only the connection probe. Real dispatch
    /// (`exit_for_egress`) must carry the custom headers, and the timeout
    /// override must be the dispatch ceiling for that connection.
    #[test]
    fn connection_extras_reach_real_dispatch() {
        use crate::server::providers_admin::{ConnectionExtras, ConnectionHeader};
        let (_dir, state) = two_accounts();
        state
            .provider_connections
            .set_extras(
                "conn-a",
                ConnectionExtras {
                    headers: vec![ConnectionHeader {
                        name: "X-Tenant".into(),
                        value: "acme".into(),
                    }],
                    timeout_ms: Some(45_000),
                    probe_model: None,
                },
            )
            .unwrap();
        let (_exit, headers) = state
            .exit_for_egress(
                "opencode-go",
                "conn-a",
                None,
                "https://api.example/chat",
                None,
                vec![("x-tenant".into(), "registry".into())],
            )
            .unwrap();
        assert_eq!(
            headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("x-tenant"))
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>(),
            vec!["acme"],
            "the custom header replaces the registry one exactly once"
        );
        assert_eq!(state.request_timeout_for("conn-a"), 45_000);
        assert_eq!(
            state.request_timeout_for("conn-b"),
            state.config.request_timeout_ms,
            "a sibling without extras keeps the global ceiling"
        );
    }

    /// A pristine settings document must not override boot config; once
    /// the operator edits `provider_defaults`, its timeouts win.
    #[test]
    fn edited_settings_timeouts_win_over_boot_config() {
        let (_dir, state) = two_accounts();
        assert_eq!(
            state.effective_timeouts().request_ms,
            state.config.request_timeout_ms
        );
        let mut doc = state.settings();
        doc.updated_at_ms = 1;
        doc.mark_group_live("provider_defaults");
        doc.provider_defaults.request_timeout_ms = 12_345;
        doc.provider_defaults.stream_idle_timeout_ms = 6_789;
        state.refresh_settings(&doc);
        assert_eq!(state.effective_timeouts().request_ms, 12_345);
        assert_eq!(state.effective_timeouts().stream_idle_ms, 6_789);
        assert_eq!(state.request_timeout_for(""), 12_345);
    }

    /// Every settings group must change live behaviour, not just persist:
    /// compression defaults, sticky window, default strategy, log
    /// retention and the fallback egress.
    #[test]
    fn edited_settings_groups_apply_live() {
        let (_dir, state) = two_accounts();
        let mut doc = state.settings();
        doc.updated_at_ms = 1;
        doc.mark_all_groups_live();
        doc.compression_defaults.enabled = true;
        doc.compression_defaults.default_mode = "rtk".into();
        doc.compression_defaults.min_message_length = 7;
        doc.proxy_defaults.default_strategy = "round-robin".into();
        doc.proxy_defaults.sticky_session_window_seconds = 900;
        doc.proxy_defaults.egress_proxy_url = Some("http://127.0.0.1:3128".into());
        doc.log_retention.max_age_days = 3;
        doc.log_retention.max_entries = 250;
        state.refresh_settings(&doc);

        let compression = state.compression_config.read().unwrap().clone();
        assert!(compression.enabled);
        assert_eq!(compression.default_mode.as_str(), "rtk");
        assert_eq!(compression.min_message_length, 7);
        assert_eq!(state.default_combo_strategy(), "round-robin");
        assert_eq!(
            state.selection_config.read().unwrap().affinity_ttl_seconds,
            900
        );
        assert_eq!(state.request_log_capacity(), 250);
        assert_eq!(state.history.stats().retention_days, 3);

        // Fallback egress: no pin/assignment/chain, so the settings proxy
        // is the exit (pinned, never direct).
        let (exit, _headers) = state
            .exit_for_egress(
                "openrouter",
                "",
                None,
                "https://api.example/chat",
                None,
                Vec::new(),
            )
            .unwrap();
        assert!(
            matches!(exit, crate::upstream::executor::Exit::Pinned { .. }),
            "settings egress fallback must pin the exit"
        );
    }

    /// Unfreezing runtime_limits/log_retention (reset to gateway
    /// config) must revert the derived limiters and history
    /// retention in this process, not only on restart: refresh used
    /// to apply them only while the group was live, so the frozen
    /// values stayed in force after the reset reported success.
    #[test]
    fn unfreezing_groups_reverts_derived_limits_and_retention() {
        let (_dir, mut state) = two_accounts();
        state.config.rate_min_interval_ms = 0;
        state.config.history_retention_days = Some(45);
        let mut doc = state.settings();
        doc.mark_group_live("runtime_limits");
        doc.mark_group_live("log_retention");
        doc.runtime_limits.rate_rpm = 1;
        doc.runtime_limits.rate_min_interval_ms = 0;
        doc.log_retention.max_age_days = 3;
        state.refresh_settings(&doc);
        assert_eq!(state.history.stats().retention_days, 3);
        assert!(state.rate.allow("unfreeze-probe"));
        assert!(!state.rate.allow("unfreeze-probe"), "frozen 1 rpm applies");

        doc.live_groups
            .retain(|g| g != "runtime_limits" && g != "log_retention");
        state.refresh_settings(&doc);
        assert_eq!(
            state.history.stats().retention_days,
            45,
            "retention reverts to gateway config on unfreeze"
        );
        assert!(
            state.rate.allow("unfreeze-probe"),
            "rate limit reverts to gateway config on unfreeze"
        );
    }

    /// A noLog key leaves no per-request metadata: no ring row (and the
    /// history record is skipped on the same branch).
    #[test]
    fn no_log_key_leaves_no_log_row() {
        let (_dir, state) = two_accounts();
        let key = state.api_keys.create(
            "quiet",
            "default",
            Some("all"),
            vec![],
            vec![],
            true,
            false,
            false,
            None,
            None,
            false,
            None,
        );
        let entry = |api_key_id: Option<String>| RequestLogEntry {
            id: String::new(),
            ts_ms: 1,
            model: "m".into(),
            combo: None,
            combo_known: true,
            routed_model: None,
            provider: Some("openrouter".into()),
            account: None,
            requester: Some("quiet".into()),
            api_key_id,
            endpoint: String::new(),
            reasoning_effort: None,
            client_ip: None,
            status: 200,
            latency_ms: 1,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 10,
            completion_tokens: 5,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        };
        state.log_request(entry(Some(key.id.clone())));
        assert!(state.request_log_snapshot(10).is_empty());
        assert_eq!(
            state.api_keys.by_id(&key.id).unwrap().total_requests,
            1,
            "a logged request counts once even for a noLog key"
        );
        state.log_request(entry(None));
        assert_eq!(state.request_log_snapshot(10).len(), 1);
    }

    /// Migration hole: a document edited before these groups went live
    /// (only `selection` was ever honoured) carries inert defaults.
    /// Refreshing it must change nothing — no 600s timeout takeover, no
    /// 7-day history prune, no compression-off persisted, no fail-closed
    /// egress through a stored proxy, no strategy flip.
    #[test]
    fn pre_migration_edited_document_stays_inert() {
        let (_dir, state) = two_accounts();
        let retention_before = state.history.stats().retention_days;
        let mut doc = state.settings();
        doc.updated_at_ms = 1;
        // live_groups stays empty: this document predates the marker.
        doc.provider_defaults.request_timeout_ms = 600_000;
        doc.compression_defaults.enabled = false;
        doc.compression_defaults.default_mode = "off".into();
        doc.prompt_cache.cache_tool_definitions = true;
        doc.proxy_defaults.default_strategy = "round-robin".into();
        doc.proxy_defaults.sticky_session_window_seconds = 900;
        doc.proxy_defaults.egress_proxy_url = Some("http://127.0.0.1:3128".into());
        doc.log_retention.max_age_days = 7;
        doc.log_retention.max_entries = 10_000;
        state.refresh_settings(&doc);

        assert_eq!(
            state.effective_timeouts().request_ms,
            state.config.request_timeout_ms,
            "inert provider_defaults must not override boot config"
        );
        assert_eq!(state.request_log_capacity(), 500);
        assert_eq!(state.history.stats().retention_days, retention_before);
        assert_eq!(state.default_combo_strategy(), "priority");
        assert_ne!(
            state.selection_config.read().unwrap().affinity_ttl_seconds,
            900,
            "inert sticky window must not fold into selection"
        );
        let (exit, _headers) = state
            .exit_for_egress(
                "openrouter",
                "",
                None,
                "https://api.example/chat",
                None,
                Vec::new(),
            )
            .unwrap();
        assert!(
            !matches!(exit, crate::upstream::executor::Exit::Pinned { .. }),
            "inert egress_proxy_url must not pin direct traffic"
        );

        // Seeding replaces the inert values with the live runtime
        // without activating anything.
        let mut seeded = doc.clone();
        crate::server::settings::seed_inert_groups(&state, &mut seeded);
        assert_eq!(
            seeded.provider_defaults.request_timeout_ms,
            state.config.request_timeout_ms
        );
        assert_eq!(seeded.log_retention.max_entries, 500);
        assert_eq!(seeded.proxy_defaults.default_strategy, "priority");
        assert!(seeded.proxy_defaults.egress_proxy_url.is_none());
        assert!(!seeded.prompt_cache.cache_tool_definitions);
        assert!(seeded.live_groups.is_empty(), "seeding must not activate");
    }

    /// Editing Prompt cache alone (compression group never touched)
    /// must apply preserve_system_prompt live.
    #[test]
    fn preserve_system_prompt_applies_when_prompt_cache_edited_alone() {
        let (_dir, state) = two_accounts();
        let before = state
            .compression_config
            .read()
            .unwrap()
            .preserve_system_prompt;
        let mut doc = state.settings();
        doc.mark_group_live("prompt_cache");
        doc.prompt_cache.preserve_system_prompt = !before;
        state.refresh_settings(&doc);
        assert_eq!(
            state
                .compression_config
                .read()
                .unwrap()
                .preserve_system_prompt,
            !before
        );
    }

    /// A Routing edit with sticky window 0 ("no override") must not
    /// kill the selection group's affinity pin lifetime; a positive
    /// sticky window still wins.
    #[test]
    fn affinity_pin_survives_routing_edit_with_zero_sticky() {
        let (_dir, state) = two_accounts();
        let mut doc = state.settings();
        doc.selection.affinity_ttl_seconds = 1_800;
        doc.mark_group_live("proxy_defaults");
        doc.proxy_defaults.default_strategy = "round-robin".into();
        doc.proxy_defaults.sticky_session_window_seconds = 0;
        state.refresh_settings(&doc);
        assert_eq!(
            state.selection_config.read().unwrap().affinity_ttl_seconds,
            1_800,
            "sticky 0 leaves the affinity lifetime in charge"
        );
        doc.proxy_defaults.sticky_session_window_seconds = 900;
        state.refresh_settings(&doc);
        assert_eq!(
            state.selection_config.read().unwrap().affinity_ttl_seconds,
            900
        );
    }

    #[test]
    fn usage_parsing_coerces_and_counts_cache_and_thinking() {
        let anthropic = usage_from_value(&serde_json::json!({
            "usage": {"input_tokens": 100, "output_tokens": 10,
                      "cache_read_input_tokens": 900,
                      "cache_creation_input_tokens": 50}
        }));
        assert_eq!(anthropic.prompt, 1050);
        assert_eq!(anthropic.cache_read, 900);
        let gemini = usage_from_value(&serde_json::json!({
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 10,
                              "thoughtsTokenCount": 40, "cachedContentTokenCount": 5}
        }));
        assert_eq!(gemini.completion, 50);
        assert_eq!(gemini.reasoning, 40);
        let floaty = usage_from_value(&serde_json::json!({
            "usage": {"prompt_tokens": 1234.0, "completion_tokens": "56"}
        }));
        assert_eq!(floaty.prompt, 1234);
        assert_eq!(floaty.completion, 56);
        let absurd = usage_from_value(&serde_json::json!({
            "usage": {"prompt_tokens": u64::MAX, "completion_tokens": -5}
        }));
        assert!(absurd.prompt <= 100_000_000);
        assert_eq!(absurd.completion, 0);
    }
}
