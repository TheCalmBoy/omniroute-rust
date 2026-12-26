//! Free-provider catalog onboarding (phase 2: one-click add).
//!
//! * `POST /v1/free-catalog/providers/{id}/onboarding/preview` — dry run:
//!   resolve the base URL and report the plan an add would execute
//!   (connection, quota limits/pools, combo offer). A preview never
//!   probes, never discovers, and writes nothing — no network traffic
//!   leaves and the operator's key is never sent anywhere.
//! * `POST /v1/free-catalog/providers/{id}/onboarding/add` — the same plan,
//!   then discovery + a budgeted probe subset, then the writes:
//!   connection + models, quota defaults from catalog hints, and an
//!   optional combo. `dryRun: true` makes it a preview (same no-network,
//!   no-write guarantee). Request fields are strictly typed: a
//!   wrong-typed field (`dryRun: "true"`, `probe: "false"`) is a 400,
//!   never a silent default.
//!
//! Contract for the dashboard wizard: `docs/free-provider-catalog.md`
//! ("Onboarding API"). The rules that matter here:
//!
//! * The catalog is a hint, the probe is truth. Discovered models that are
//!   not in the catalog are reported, never auto-added — nothing here
//!   proves an unlisted model is free.
//! * A base URL is never guessed: operator-supplied, else the existing
//!   connection's, else the catalog's (filled by base-URL discovery
//!   with provenance), else the registry default for a provider the
//!   gateway already knows. The rare provider with no sourced endpoint
//!   needs the operator to supply one (`requiresBaseUrl` in the
//!   preview, 422 on add). Executor-only providers (web/CLI session
//!   endpoints) are a distinct state — `requiresExecutor` in the
//!   preview, 422 on add — because no base URL + key pair can onboard
//!   them; an operator-supplied endpoint (their own proxy) still can.
//! * Keyless providers with a documented anonymous credential (AI
//!   Horde) onboard with that literal key when the operator supplies
//!   none; a real account key still wins.
//! * The operator's key is never logged, audited, or returned (masked
//!   only), and upstream error snippets are scrubbed of it before they
//!   reach a response. Discovery/probe traffic leaves through the same
//!   egress resolution as real requests (account proxy pin > provider
//!   assignment > chain > pool), fail-closed.
//! * Probes are budget-capped: at most [`MAX_PROBE_MODELS`] models, a
//!   tiny `max_tokens`, a per-model timeout, bounded concurrency, and
//!   fail-soft per model. A probe failure never fails the whole add —
//!   except when every probed model rejects the credential, which means
//!   the key/base pair is wrong and creating the connection would only
//!   store a broken account (retry with `probe: false` to force it).
//! * Adds are idempotent: the same connection id, or the same key on the
//!   same provider, updates the existing connection instead of creating
//!   a duplicate; quota pools and combo targets dedupe the same way. The
//!   write target is only ever an exact-id or stored-provenance
//!   connection — a `-<id>` suffix or shared base-URL host is a display
//!   hint, never a target, so onboarding cannot overwrite an unrelated
//!   connection that merely resembles the catalog provider.
//! * Only probed-ok models are routable (verified, or 429 quota-blocked
//!   with the credential accepted): unprobed, probe-skipped, failed,
//!   auth-rejected and 402 payment-required models stay out of the
//!   connection roster and any combo. `probe: false` is the explicit
//!   operator force: selected models are stored unverified, but they
//!   are still not routable and never enter a combo.
//! * Writes roll back: if the quota document or combo cannot be stored
//!   after the connection was written, the connection (and any registry /
//!   credential-overlay state it touched) is restored to its prior state.

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::free_catalog::{merged_from_data_dir, today_iso, CatalogModel};
use crate::registry::{AuthHeader, AuthType, ProviderFormat, RegistryEntry, StoredCompatApiType};
use crate::router::quota::{LimitSet, PoolMember, QuotaLimits, QuotaPool};
use crate::server::combos_admin::{validate_combo, ComboTarget, ManagedCombo};
use crate::server::free_catalog_admin::{
    connection_hints, connection_state, host_of, load_onboarding_provenance,
    render_provider, update_onboarding_provenance, ProvenanceEntry,
};
use crate::server::providers_admin::{
    mask_key, validate_base_url, validate_proxy_url_of, ProviderConnection, SsrfPolicy,
};
use crate::state::AppState;

/// Hard cap on probed models per onboarding call, whatever the wizard asks.
pub const MAX_PROBE_MODELS: usize = 20;
/// Default probed-model budget when the request does not say.
pub const DEFAULT_PROBE_MODELS: usize = 20;
/// Probe output-token ceiling. Small on purpose: the probe asks "is this
/// credential/model accepted", it does not need a real answer. 16 rather
/// than 1 because some gateways turn an empty completion into a 502,
/// which would report a healthy model as failed.
pub const MAX_PROBE_TOKENS: u32 = 16;
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 10_000;
pub const MAX_PROBE_TIMEOUT_MS: u64 = 30_000;
/// Probes in flight at once. Free tiers are rate-limited; a 20-wide burst
/// would manufacture the 429s it is trying to measure.
pub const PROBE_CONCURRENCY: usize = 4;
/// Selected-model ceiling for one connection write.
pub const MAX_SELECTED_MODELS: usize = 200;
/// Discovered-model ceiling stored on the connection (mirrors provider sync).
pub const MAX_SYNCED_MODELS: usize = 500;

pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::post;
    axum::Router::new()
        .route(
            "/v1/free-catalog/providers/{id}/onboarding/preview",
            post(onboarding_preview),
        )
        .route(
            "/v1/free-catalog/providers/{id}/onboarding/add",
            post(onboarding_add),
        )
}

pub async fn onboarding_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    run(state, headers, id, body, true).await
}

pub async fn onboarding_add(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    run(state, headers, id, body, false).await
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct OnboardingRequest {
    api_key: Option<String>,
    base_url: Option<String>,
    name: Option<String>,
    proxy_url: Option<String>,
    models: Option<Vec<String>>,
    discover: bool,
    probe: bool,
    probe_limit: usize,
    probe_timeout_ms: u64,
    probe_max_tokens: u32,
    apply_quota: bool,
    quota_overwrite: bool,
    combo_create: bool,
    combo_name: Option<String>,
    combo_strategy: Option<String>,
    enabled: Option<bool>,
    connection_id: Option<String>,
    allow_internal: bool,
    dry_run: bool,
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Strictly-typed optional string. Absent or `null` is unset; any other
/// non-string is an error — a wrong-typed field must never silently
/// default (`dryRun: "true"` writing, `probe: "false"` probing). Every
/// supplied alias is type-checked, the first non-empty wins.
fn get_str(
    obj: &Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> Result<Option<String>, String> {
    let mut found = None;
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if found.is_none() && !trimmed.is_empty() {
                    found = Some(trimmed.to_string());
                }
            }
            Some(other) => {
                return Err(format!(
                    "{label} must be a string, got {}",
                    type_name(other)
                ))
            }
        }
    }
    Ok(found)
}

fn get_bool(
    obj: &Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> Result<Option<bool>, String> {
    let mut found = None;
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::Bool(value)) => {
                if found.is_none() {
                    found = Some(*value);
                }
            }
            Some(other) => {
                return Err(format!(
                    "{label} must be a boolean, got {}",
                    type_name(other)
                ))
            }
        }
    }
    Ok(found)
}

fn get_u64(
    obj: &Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> Result<Option<u64>, String> {
    let mut found = None;
    for key in keys {
        match obj.get(*key) {
            None | Some(Value::Null) => {}
            Some(value) => match value.as_u64() {
                Some(number) => {
                    if found.is_none() {
                        found = Some(number);
                    }
                }
                None => {
                    return Err(format!(
                        "{label} must be a non-negative integer, got {}",
                        type_name(value)
                    ))
                }
            },
        }
    }
    Ok(found)
}

/// Strictly-typed optional nested object (`quota`, `combo`): absent or
/// `null` is unset, anything else non-object is an error rather than
/// silently dropping the operator's nested flags.
fn get_obj<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a Map<String, Value>>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(other) => Err(format!("{key} must be an object, got {}", type_name(other))),
    }
}

fn parse_request(body: &[u8]) -> Result<OnboardingRequest, String> {
    let value: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body).map_err(|e| format!("invalid JSON body: {e}"))?
    };
    let obj = value
        .as_object()
        .ok_or_else(|| "body must be a JSON object".to_string())?;
    let quota = get_obj(obj, "quota")?;
    let combo = get_obj(obj, "combo")?;

    // Both spellings are type-checked when supplied; `models` wins.
    let parse_models = |raw: Option<&Value>| -> Result<Option<Vec<String>>, String> {
        match raw {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(items)) => {
                if items.len() > MAX_SELECTED_MODELS {
                    return Err(format!(
                        "models accepts at most {MAX_SELECTED_MODELS} ids, got {}",
                        items.len()
                    ));
                }
                let mut out: Vec<String> = Vec::new();
                for item in items {
                    let model = item
                        .as_str()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .ok_or_else(|| {
                            "every model id must be a non-empty string".to_string()
                        })?;
                    if model.chars().count() > 200 || model.chars().any(char::is_control) {
                        return Err(format!("model id '{model}' is not a usable model id"));
                    }
                    if !out.iter().any(|seen| seen == model) {
                        out.push(model.to_string());
                    }
                }
                if out.is_empty() {
                    return Err("models must not be empty when supplied".to_string());
                }
                Ok(Some(out))
            }
            Some(_) => Err("models must be an array of model ids".to_string()),
        }
    };
    let models = parse_models(obj.get("models"))?;
    let model_ids = parse_models(obj.get("modelIds"))?;
    let models = models.or(model_ids);

    let connection_id = get_str(obj, &["connectionId", "connection_id"], "connectionId")?;
    if let Some(id) = &connection_id {
        if id.chars().count() > 200 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("connectionId must be 1..=200 chars without whitespace".to_string());
        }
    }

    // Nested flags are validated even when a top-level alias would win,
    // so a wrong-typed nested field cannot hide behind a correct one.
    let quota_apply = quota.map(|q| get_bool(q, &["apply"], "quota.apply")).transpose()?.flatten();
    let quota_overwrite_nested = quota
        .map(|q| get_bool(q, &["overwrite", "force"], "quota.overwrite"))
        .transpose()?
        .flatten();
    let combo_create_nested = combo
        .map(|c| get_bool(c, &["create"], "combo.create"))
        .transpose()?
        .flatten();
    let combo_name_nested = combo
        .map(|c| get_str(c, &["name"], "combo.name"))
        .transpose()?
        .flatten();
    let combo_strategy_nested = combo
        .map(|c| get_str(c, &["strategy"], "combo.strategy"))
        .transpose()?
        .flatten();

    Ok(OnboardingRequest {
        api_key: get_str(obj, &["apiKey", "api_key", "key"], "apiKey")?,
        base_url: get_str(obj, &["baseUrl", "base_url"], "baseUrl")?,
        name: get_str(obj, &["name"], "name")?,
        proxy_url: get_str(obj, &["proxyUrl", "proxy_url"], "proxyUrl")?,
        models,
        discover: get_bool(obj, &["discover"], "discover")?.unwrap_or(true),
        probe: get_bool(obj, &["probe"], "probe")?.unwrap_or(true),
        probe_limit: get_u64(obj, &["probeLimit", "probe_limit"], "probeLimit")?
            .map(|n| (n as usize).min(MAX_PROBE_MODELS))
            .unwrap_or(DEFAULT_PROBE_MODELS),
        probe_timeout_ms: get_u64(obj, &["probeTimeoutMs", "probe_timeout_ms"], "probeTimeoutMs")?
            .map(|n| n.clamp(1_000, MAX_PROBE_TIMEOUT_MS))
            .unwrap_or(DEFAULT_PROBE_TIMEOUT_MS),
        probe_max_tokens: get_u64(obj, &["probeMaxTokens", "probe_max_tokens"], "probeMaxTokens")?
            .map(|n| (n as u32).clamp(1, MAX_PROBE_TOKENS))
            .unwrap_or(MAX_PROBE_TOKENS),
        apply_quota: quota_apply
            .or(get_bool(obj, &["applyQuota", "apply_quota"], "applyQuota")?)
            .unwrap_or(true),
        quota_overwrite: quota_overwrite_nested
            .or(get_bool(obj, &["quotaOverwrite", "quota_overwrite"], "quotaOverwrite")?)
            .unwrap_or(false),
        combo_create: combo_create_nested
            .or(get_bool(obj, &["createCombo", "create_combo"], "createCombo")?)
            .unwrap_or(false),
        combo_name: combo_name_nested
            .or(get_str(obj, &["comboName", "combo_name"], "comboName")?),
        combo_strategy: combo_strategy_nested
            .or(get_str(obj, &["comboStrategy", "combo_strategy"], "comboStrategy")?),
        enabled: get_bool(obj, &["enabled"], "enabled")?,
        connection_id,
        allow_internal: get_bool(obj, &["allowInternal", "allow_internal"], "allowInternal")?
            .unwrap_or(false),
        dry_run: get_bool(obj, &["dryRun", "dry_run"], "dryRun")?.unwrap_or(false),
    })
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Registry id a catalog provider's connection lives under: the
/// catalog id itself, slugified — short ids only, no
/// `openai-compatible-` family prefix. Unknown ids declare
/// `custom_kind: openai` on the connection instead (legacy
/// `openai-compatible-<id>` connections still match and route).
///
/// A slug that would shadow a catalogue provider/alias, a static
/// alias, or a reserved router name can never route (those resolve
/// first), and `apply_connection` rightly refuses it — but onboarding
/// minting that slug itself must not dead-end in a 400 the operator
/// cannot act on. Fall back to `<slug>-free`, then `<slug>-free-2`,
/// ... until the id is usable; the same fallback covers a slug an
/// unrelated existing provider already owns. Returns the id and
/// whether a fallback suffix was needed.
fn connection_provider_id(
    state: &AppState,
    catalog_id: &str,
    connections: &[ProviderConnection],
    matching_ids: &[String],
) -> (String, bool) {
    if state.registry.contains(catalog_id) {
        return (catalog_id.to_string(), false);
    }
    let slug: String = catalog_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let base = slug.trim_matches('-');
    let base = if base.is_empty() { "provider" } else { base };
    let usable = |candidate: &str| {
        crate::server::provider_prefixes::validate_prefix_shape(candidate).is_ok()
            && !crate::server::provider_prefixes::is_reserved(candidate)
            && !crate::server::provider_prefixes::catalogue_collision(candidate)
            && crate::registry::resolve_provider_alias(candidate).is_none()
            && !state.registry.contains(candidate)
            && !connections.iter().any(|c| {
                !matching_ids.contains(&c.id)
                    && (c.provider == candidate
                        || (crate::registry::legacy_custom_kind(&c.provider).is_some()
                            && crate::registry::short_provider_slug(&c.provider)
                                == candidate))
            })
            && !state
                .provider_prefixes
                .overrides()
                .values()
                .any(|prefix| prefix == candidate)
    };
    if usable(base) {
        return (base.to_string(), false);
    }
    for n in 1.. {
        let suffix = if n == 1 {
            "-free".to_string()
        } else {
            format!("-free-{n}")
        };
        let keep = 64usize.saturating_sub(suffix.len());
        let stem = base[..base.len().min(keep)].trim_end_matches('-');
        let candidate = format!("{stem}{suffix}");
        if usable(&candidate) {
            return (candidate, true);
        }
    }
    unreachable!("suffix space is unbounded")
}

/// Remove the operator's key (and anything that looks like a bearer token
/// echo) from an upstream snippet before it reaches a response or a log.
fn scrub(text: &str, api_key: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(key) = api_key.map(str::trim).filter(|k| k.len() >= 4) {
        out = out.replace(key, "[redacted]");
    }
    out.chars()
        .take(200)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeStatus {
    Verified,
    QuotaBlocked,
    PaymentRequired,
    AuthFailed,
    Failed,
    Unprobed,
    Skipped,
}

impl ProbeStatus {
    fn as_str(&self) -> &'static str {
        match self {
            ProbeStatus::Verified => "verified",
            ProbeStatus::QuotaBlocked => "quota-blocked",
            ProbeStatus::PaymentRequired => "payment-required",
            ProbeStatus::AuthFailed => "auth-failed",
            ProbeStatus::Failed => "failed",
            ProbeStatus::Unprobed => "unprobed",
            ProbeStatus::Skipped => "skipped",
        }
    }
    /// Whether the model is routable: on the connection roster and in
    /// any combo. Only a probed-ok verdict counts — verified, or 429
    /// quota-blocked (the credential was accepted; the budget is
    /// spent, which routing already handles). Unprobed and
    /// probe-skipped models have no verdict, a 402 means the offer is
    /// not free for this account, and failed/auth-rejected models are
    /// evidence of nothing routable. None of those may ride the
    /// catalog's say-so into routing.
    fn routable(&self) -> bool {
        matches!(self, ProbeStatus::Verified | ProbeStatus::QuotaBlocked)
    }
}

fn classify_probe(http_status: Option<u16>, body_has_error: bool) -> ProbeStatus {
    match http_status {
        Some(200..=299) if !body_has_error => ProbeStatus::Verified,
        Some(429) => ProbeStatus::QuotaBlocked,
        // 402 is not a spent free budget, it is a demand to pay: the
        // model is not free for this account and must not route.
        Some(402) => ProbeStatus::PaymentRequired,
        Some(401) | Some(403) => ProbeStatus::AuthFailed,
        _ => ProbeStatus::Failed,
    }
}

#[derive(Debug, Clone)]
struct ProbeOutcome {
    status: ProbeStatus,
    http_status: Option<u16>,
    latency_ms: u64,
    detail: String,
}

impl ProbeOutcome {
    fn unprobed(detail: &str) -> Self {
        Self {
            status: ProbeStatus::Unprobed,
            http_status: None,
            latency_ms: 0,
            detail: detail.to_string(),
        }
    }
    fn skipped() -> Self {
        Self {
            status: ProbeStatus::Skipped,
            http_status: None,
            latency_ms: 0,
            detail: format!("beyond the {MAX_PROBE_MODELS}-model probe budget"),
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "status": self.status.as_str(),
            "httpStatus": self.http_status,
            "latencyMs": self.latency_ms,
            "detail": self.detail,
        })
    }
}

/// The registry entry discovery/probes build requests from. A known
/// provider keeps its real entry (format, auth header, extra headers); an
/// unknown catalog provider gets a synthesized OpenAI-compatible entry —
/// in memory only, so a preview never registers anything.
fn probe_entry(
    state: &AppState,
    connection_provider: &str,
    base_url: &str,
    models: &[String],
) -> RegistryEntry {
    if let Some(entry) = state.registry.get(connection_provider) {
        return (*entry).clone();
    }
    RegistryEntry {
        id: connection_provider.to_string(),
        aliases: Vec::new(),
        format: ProviderFormat::OpenAI,
        base_url: base_url.to_string(),
        auth_header: AuthHeader::Bearer,
        auth_type: AuthType::ApiKey,
        is_local: false,
        force_stream: false,
        url_suffix: "",
        extra_headers: Vec::new(),
        default_models: models.to_vec(),
        chat_path: None,
        is_cc: false,
        passthrough_models: false,
        compatible_api_type: StoredCompatApiType::None,
        is_compatible: true,
        requires_plain_string_content: false,
        requires_base_url: false,
    }
}

fn probe_body(format: ProviderFormat, model: &str, max_tokens: u32) -> Value {
    match format {
        ProviderFormat::Claude => json!({
            "model": model, "stream": false, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "ping"}]
        }),
        ProviderFormat::Gemini => json!({
            "contents": [{"role": "user", "parts": [{"text": "ping"}]}],
            "generationConfig": {"maxOutputTokens": max_tokens}
        }),
        ProviderFormat::OpenAIResponses => json!({
            "model": model, "stream": false, "max_output_tokens": max_tokens,
            "input": "ping"
        }),
        ProviderFormat::OpenAI => json!({
            "model": model, "stream": false, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "ping"}]
        }),
    }
}

// ---------------------------------------------------------------------------
// Quota plan: catalog hints -> account limits + shared pools
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct QuotaPlan {
    account: LimitSet,
    /// `(poolKey, limits)` per shared-budget pool among the selected models.
    pools: Vec<(String, LimitSet)>,
    /// Hints we deliberately do not enforce (one-time credits are not a
    /// recurring window; neurons need a per-model conversion rate the
    /// catalog does not publish). Reported, never silently dropped.
    unenforced: Vec<Value>,
    warnings: Vec<String>,
}

fn min_into(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value.filter(|v| *v > 0) {
        *slot = Some(slot.map_or(value, |current| current.min(value)));
    }
}

/// Fold one model's hint into a limit set. Aggregation is `min` across
/// models: the account/pool ceiling must respect the most restrictive
/// model in it, and a shared pool budget repeated on every member is
/// taken once, never summed.
fn fold_hint(set: &mut LimitSet, model: &CatalogModel) {
    let hint = &model.quota_hint;
    min_into(&mut set.rpm, hint.rpm);
    min_into(&mut set.rph, hint.rph);
    min_into(&mut set.rpd, hint.rpd);
    min_into(&mut set.tpm, hint.tpm);
    min_into(&mut set.tpd, hint.tpd);
    min_into(&mut set.tp_month, hint.monthly_tokens);
}

fn quota_plan(selected: &[&CatalogModel]) -> QuotaPlan {
    let mut plan = QuotaPlan::default();
    let mut pool_sets: BTreeMap<String, LimitSet> = BTreeMap::new();
    let mut credits: BTreeMap<String, u64> = BTreeMap::new();
    let mut neurons: BTreeMap<String, u64> = BTreeMap::new();
    let mut uncertain_applied = false;
    let mut non_recurring_monthly = false;

    for model in selected {
        let hint = &model.quota_hint;
        let shared = hint.shared_pool || model.pool_key.is_some();
        let numeric = hint.rpm.is_some()
            || hint.rph.is_some()
            || hint.rpd.is_some()
            || hint.tpm.is_some()
            || hint.tpd.is_some()
            || hint.monthly_tokens.is_some();
        if numeric && hint.uncertain {
            uncertain_applied = true;
        }
        if hint.monthly_tokens.is_some()
            && matches!(model.category.as_deref(), Some("credits") | Some("trial"))
        {
            non_recurring_monthly = true;
        }
        match (&model.pool_key, shared) {
            (Some(pool_key), true) => {
                fold_hint(pool_sets.entry(pool_key.clone()).or_default(), model)
            }
            _ => fold_hint(&mut plan.account, model),
        }
        if let Some(amount) = hint.credit_tokens.filter(|v| *v > 0) {
            let key = model
                .pool_key
                .clone()
                .unwrap_or_else(|| model.id.clone());
            let slot = credits.entry(key).or_insert(amount);
            *slot = (*slot).min(amount);
        }
        if let Some(amount) = hint.neurons_per_day.filter(|v| *v > 0) {
            let key = model
                .pool_key
                .clone()
                .unwrap_or_else(|| model.id.clone());
            let slot = neurons.entry(key).or_insert(amount);
            *slot = (*slot).min(amount);
        }
    }

    for (pool_key, set) in pool_sets {
        if set.is_empty() {
            plan.warnings.push(format!(
                "pool '{pool_key}' is catalogued as a shared budget but publishes no numeric limit; no pool created"
            ));
        } else {
            plan.pools.push((pool_key, set));
        }
    }
    for (scope, amount) in credits {
        plan.unenforced.push(json!({
            "kind": "creditTokens",
            "scope": scope,
            "amount": amount,
            "note": "one-time signup credit, not a recurring window; reported only, never counted in recurring budget math",
        }));
    }
    for (scope, amount) in neurons {
        plan.unenforced.push(json!({
            "kind": "neuronsPerDay",
            "scope": scope,
            "amount": amount,
            "note": "neuron budgets need a per-model units-per-1k-tokens rate the catalog does not publish; use upstream quota fetching where supported",
        }));
    }
    if uncertain_applied {
        plan.warnings.push(
            "some applied quota hints are marked uncertain by their source; learned limits from real 429s will refine them"
                .to_string(),
        );
    }
    if non_recurring_monthly {
        plan.warnings.push(
            "a trial/credit model's monthly token figure was applied as a monthly cap; it limits spend, it does not promise the offer renews"
                .to_string(),
        );
    }
    if plan.account.is_empty() && plan.pools.is_empty() && plan.unenforced.is_empty() {
        plan.warnings.push(
            "the catalog publishes no numeric quota for the selected models; no limits applied — learned limits from real 429s are the backstop"
                .to_string(),
        );
    }
    plan
}

/// Pool id for one connection's share of a catalog pool. The connection id
/// is part of it on purpose: a poolKey budget is shared across *models*
/// within one account, so two accounts of the same provider each need
/// their own pool or they would halve each other's free quota.
fn pool_id(pool_key: &str, connection_id: &str) -> String {
    let sanitize = |raw: &str| -> String {
        raw.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect()
    };
    // Lossless case keeps the original readable id, so pools created
    // before this change stay idempotent on re-add.
    let (pool_clean, conn_clean) = (sanitize(pool_key), sanitize(connection_id));
    if pool_clean == pool_key
        && conn_clean == connection_id
        && "free--".len() + pool_clean.len() + conn_clean.len() <= 64
    {
        return format!("free-{pool_clean}-{conn_clean}");
    }
    // A hash of the full (poolKey, connectionId) pair rides along:
    // truncation/sanitisation alone collides distinct long pool keys
    // (and long connection ids) into one pool, silently merging two
    // budgets. The readable prefix is for humans; the hash is identity.
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    pool_key.hash(&mut hasher);
    connection_id.hash(&mut hasher);
    let hash = format!("{:08x}", hasher.finish() as u32);
    let conn: String = sanitize(connection_id).chars().take(24).collect();
    let budget = 64usize.saturating_sub("free---".len() + hash.len() + conn.len());
    let pool: String = sanitize(pool_key).chars().take(budget).collect();
    format!("free-{}-{hash}-{conn}", pool.trim_matches('-'))
}

/// Whether the quota entries this add is about to write changed
/// since the post-probe snapshot. Unrelated edits do not count:
/// the quota write applies onto the fresh document under its
/// update lock, so they survive. Only the account entry and the
/// plan's pools — the entries this add would overwrite, join, or
/// recreate — force a retry instead of clobbering a concurrent
/// operator edit (or resurrecting a pool they just deleted).
fn quota_plan_targets_changed(
    prior: &QuotaLimits,
    fresh: &QuotaLimits,
    planned_id: &str,
    plan: &QuotaPlan,
) -> bool {
    if !plan.account.is_empty() && prior.accounts.get(planned_id) != fresh.accounts.get(planned_id)
    {
        return true;
    }
    plan.pools.iter().any(|(pool_key, _)| {
        let id = pool_id(pool_key, planned_id);
        prior.pools.iter().find(|p| p.id == id) != fresh.pools.iter().find(|p| p.id == id)
    })
}

/// Whether the combo changed since the post-probe snapshot
/// (`ManagedCombo` has no `PartialEq`; compare serialized form,
/// as the commit-time check always has).
fn combo_snapshot_changed(prior: &Option<ManagedCombo>, fresh: &Option<ManagedCombo>) -> bool {
    serde_json::to_value(fresh).ok() != serde_json::to_value(prior).ok()
}

/// What one onboarding quota write installed in one pool, captured
/// at write time so rollback undoes exactly that — never a
/// pre-existing membership, never a pre-existing (even empty) pool.
#[derive(Clone, Debug)]
struct PoolInstall {
    id: String,
    pool_existed: bool,
    prior_member: Option<PoolMember>,
    installed_member: PoolMember,
    overwritten_limits: Option<(LimitSet, LimitSet)>,
    /// Snapshot of a pool this add created, so rollback drops it
    /// only while it still stands as installed.
    installed_pool: Option<QuotaPool>,
}

/// Undo one onboarding quota install from a document that has since
/// been concurrently edited: remove only the account limits and
/// pool membership/limits this add installed, only while they still
/// stand as installed. A pool this add created is dropped only if
/// it is now empty; a pre-existing pool (empty or not) stays.
fn undo_quota_install(
    mut doc: QuotaLimits,
    planned_id: &str,
    installed_account: Option<&LimitSet>,
    prior_account: &Option<LimitSet>,
    installs: &[PoolInstall],
) -> QuotaLimits {
    if installed_account.is_some_and(|installed| doc.accounts.get(planned_id) == Some(installed)) {
        match prior_account {
            Some(prior) => {
                doc.accounts.insert(planned_id.to_string(), prior.clone());
            }
            None => {
                doc.accounts.remove(planned_id);
            }
        }
    }
    for install in installs {
        if let Some(pool) = doc.pools.iter_mut().find(|p| p.id == install.id) {
            if install.prior_member.is_none() {
                pool.members.retain(|m| m != &install.installed_member);
            }
            if let Some((prior_limits, installed_limits)) = &install.overwritten_limits {
                if pool.limits == *installed_limits {
                    pool.limits = prior_limits.clone();
                }
            }
        }
    }
    doc.pools.retain(|pool| {
        !pool.members.is_empty()
            || !installs.iter().any(|i| {
                i.id == pool.id
                    && !i.pool_existed
                    && i.installed_pool.as_ref().is_some_and(|installed| {
                        let mut expected = installed.clone();
                        expected.members.clear();
                        *pool == expected
                    })
            })
    });
    doc
}

fn limit_json(set: &LimitSet) -> Value {
    let mut value = serde_json::to_value(set).unwrap_or_else(|_| json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.remove("windows");
        obj.retain(|_, v| !v.is_null());
    }
    value
}

// ---------------------------------------------------------------------------
// Discovery + probes (network, egress-pinned, fail-soft)
// ---------------------------------------------------------------------------

struct Discovery {
    attempted: bool,
    ok: bool,
    latency_ms: u64,
    models: Vec<String>,
    metadata: HashMap<String, crate::registry::ModelMetadata>,
    error: Option<String>,
}

impl Discovery {
    fn not_attempted() -> Self {
        Self {
            attempted: false,
            ok: false,
            latency_ms: 0,
            models: Vec::new(),
            metadata: HashMap::new(),
            error: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn discover_models(
    state: &Arc<AppState>,
    entry: &RegistryEntry,
    connection_provider: &str,
    connection_id: &str,
    proxy_url: Option<&str>,
    base_url: &str,
    api_key: Option<&str>,
    timeout_ms: u64,
) -> Discovery {
    let started = std::time::Instant::now();
    let fail = |error: String| Discovery {
        attempted: true,
        ok: false,
        latency_ms: started.elapsed().as_millis() as u64,
        models: Vec::new(),
        metadata: HashMap::new(),
        error: Some(scrub(&error, api_key)),
    };
    let headers = match crate::upstream::executor::build_upstream_request(
        &state.config,
        &state.registry,
        entry,
        connection_provider,
        "model",
        false,
        api_key.map(str::to_string),
        Some(base_url.to_string()),
    ) {
        Ok((_, headers)) => headers,
        Err(e) => return fail(e.message),
    };
    // Cloudflare has no GET /ai/v1/models (7001); catalogue search.
    let url = if crate::registry::is_cloudflare_ai(connection_provider) {
        match crate::registry::cloudflare_ai_base(Some(base_url), None) {
            Some(normalized) => {
                let account = normalized
                    .split("/accounts/")
                    .nth(1)
                    .and_then(|rest| rest.split('/').next())
                    .unwrap_or_default();
                format!(
                    "https://api.cloudflare.com/client/v4/accounts/{account}/ai/models/search?per_page=100&page=1"
                )
            }
            None => return fail(
                "Cloudflare Workers AI needs an account id in the base URL".to_string(),
            ),
        }
    } else {
        crate::server::admin::models_url_for(base_url)
    };
    let resp = match crate::upstream::subscription::dispatch(
        state,
        connection_provider,
        connection_id,
        proxy_url,
        &url,
        reqwest::Method::GET,
        headers,
        None,
        timeout_ms,
        "model discovery network error",
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => return fail(e.message),
    };
    let status = resp.status().as_u16();
    let text = if (200..300).contains(&status) {
        resp.text_capped(crate::upstream::executor::MAX_CATALOG_BODY_BYTES)
            .await
    } else {
        resp.error_text().await
    };
    let text = match text {
        Ok(text) => text,
        Err(e) => return fail(format!("body read failed: {e}")),
    };
    if !(200..300).contains(&status) {
        return fail(format!("HTTP {status}: {text}"));
    }
    let body: Value = match serde_json::from_str(&text) {
        Ok(body) => body,
        Err(_) => return fail(format!("unparsable /models body: {text}")),
    };
    let (mut models, metadata) =
        crate::server::admin::parse_models_list_with_metadata(entry.format, &body);
    if models.is_empty() {
        // Tolerate the bare-array shape some gateways return.
        models = crate::server::providers_admin::model_ids_from_listing(&body);
    }
    models.sort();
    models.dedup();
    models.truncate(MAX_SYNCED_MODELS);
    Discovery {
        attempted: true,
        ok: true,
        latency_ms: started.elapsed().as_millis() as u64,
        models,
        metadata,
        error: None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn probe_one(
    state: Arc<AppState>,
    entry: RegistryEntry,
    connection_provider: String,
    connection_id: String,
    proxy_url: Option<String>,
    base_url: String,
    api_key: Option<String>,
    model: String,
    timeout_ms: u64,
    max_tokens: u32,
) -> ProbeOutcome {
    let started = std::time::Instant::now();
    let fail = |status: ProbeStatus, http: Option<u16>, detail: String| ProbeOutcome {
        status,
        http_status: http,
        latency_ms: started.elapsed().as_millis() as u64,
        detail: scrub(&detail, api_key.as_deref()),
    };
    let (url, headers) = match crate::upstream::executor::build_upstream_request(
        &state.config,
        &state.registry,
        &entry,
        &connection_provider,
        &model,
        false,
        api_key.clone(),
        Some(base_url),
    ) {
        Ok(pair) => pair,
        Err(e) => return fail(ProbeStatus::Failed, None, e.message),
    };
    let payload = axum::body::Bytes::from(probe_body(entry.format, &model, max_tokens).to_string());
    let resp = match crate::upstream::subscription::dispatch(
        &state,
        &connection_provider,
        &connection_id,
        proxy_url.as_deref(),
        &url,
        reqwest::Method::POST,
        headers,
        Some(payload),
        timeout_ms,
        "probe network error",
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => return fail(classify_probe(Some(e.status), false), Some(e.status), e.message),
    };
    let status = resp.status().as_u16();
    let text = if (200..300).contains(&status) {
        resp.text_capped(crate::upstream::executor::MAX_SUCCESS_BODY_BYTES)
            .await
    } else {
        resp.error_text().await
    };
    let text = match text {
        Ok(text) => text,
        Err(e) => return fail(ProbeStatus::Failed, Some(status), format!("body read failed: {e}")),
    };
    let body_has_error = serde_json::from_str::<Value>(&text)
        .map(|v| v.get("error").is_some_and(|e| !e.is_null()))
        .unwrap_or(false);
    let classified = classify_probe(Some(status), body_has_error);
    let detail = match classified {
        ProbeStatus::Verified => "connection ok".to_string(),
        ProbeStatus::QuotaBlocked => format!("HTTP {status}: quota or rate limit reached"),
        ProbeStatus::PaymentRequired => {
            format!("HTTP {status}: payment required; not free for this account")
        }
        ProbeStatus::AuthFailed => format!("HTTP {status}: credential rejected"),
        _ => format!("HTTP {status}: {text}"),
    };
    fail(classified, Some(status), detail)
}

#[allow(clippy::too_many_arguments)]
async fn probe_models(
    state: &Arc<AppState>,
    entry: &RegistryEntry,
    connection_provider: &str,
    connection_id: &str,
    proxy_url: Option<&str>,
    base_url: &str,
    api_key: Option<&str>,
    models: &[String],
    timeout_ms: u64,
    max_tokens: u32,
) -> HashMap<String, ProbeOutcome> {
    let mut outcomes: HashMap<String, ProbeOutcome> = HashMap::new();
    for chunk in models.chunks(PROBE_CONCURRENCY) {
        let mut set = tokio::task::JoinSet::new();
        for model in chunk {
            let model = model.clone();
            let state = state.clone();
            let entry = entry.clone();
            let connection_provider = connection_provider.to_string();
            let connection_id = connection_id.to_string();
            let proxy_url = proxy_url.map(str::to_string);
            let base_url = base_url.to_string();
            let api_key = api_key.map(str::to_string);
            set.spawn(async move {
                let outcome = probe_one(
                    state,
                    entry,
                    connection_provider,
                    connection_id,
                    proxy_url,
                    base_url,
                    api_key,
                    model.clone(),
                    timeout_ms,
                    max_tokens,
                )
                .await;
                (model, outcome)
            });
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((model, outcome)) = joined {
                outcomes.insert(model, outcome);
            }
        }
    }
    outcomes
}

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

fn err(status: u16, message: impl Into<String>) -> Response {
    crate::errors::ApiError::new(status, message).into()
}

async fn run(
    state: Arc<AppState>,
    headers: HeaderMap,
    catalog_id: String,
    body: axum::body::Bytes,
    preview_only: bool,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let req = match parse_request(&body) {
        Ok(req) => req,
        Err(message) => return err(400, message),
    };
    let dry_run = preview_only || req.dry_run;
    if req.allow_internal && !dry_run {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "allowing an internal provider endpoint (allowInternal)",
        ) {
            return e.into();
        }
    }

    let merged = merged_from_data_dir(&state.config.data_dir);
    let Some(provider) = merged.providers.iter().find(|p| p.id == catalog_id) else {
        return err(
            404,
            format!("no free-catalog provider '{catalog_id}' (unknown id or tombstoned locally)"),
        );
    };
    if provider.status == "discontinued" {
        return err(
            422,
            format!(
                "free-catalog provider '{catalog_id}' is discontinued; restore it with a local override before onboarding"
            ),
        );
    }
    let executor_only = crate::free_catalog_discovery::requires_executor(provider);
    if matches!(provider.auth_type.as_str(), "oauth" | "cookie") && !executor_only {
        return err(
            422,
            format!(
                "free-catalog provider '{catalog_id}' uses {} auth, which one-click onboarding does not drive; add it through the existing connection flow",
                provider.auth_type
            ),
        );
    }

    let mut warnings: Vec<String> = Vec::new();
    let connections = state.provider_connections.all_unmasked();
    let (provenance, provenance_warning) =
        load_onboarding_provenance(&state.config.data_dir);
    if let Some(warning) = provenance_warning {
        warnings.push(warning);
    }
    // Owned connections only: exact id or stored provenance. Suffix/host
    // resemblances are hints (reported below), never write targets —
    // a same-key or keyless add must not overwrite an unrelated
    // connection that merely ends in `-<id>` or shares the host.
    let (matching_ids, _, _) = connection_state(provider, &connections, &provenance);
    let matching: Vec<&ProviderConnection> = connections
        .iter()
        .filter(|c| matching_ids.contains(&c.id))
        .collect();
    let hint_ids = connection_hints(provider, &connections, &provenance);

    // Idempotency target: an explicit id naming an owned connection,
    // else the same key already stored on an owned connection, else —
    // for keyless providers — the existing owned connection.
    let (mut connection_provider, slug_fell_back) =
        connection_provider_id(&state, &provider.id, &connections, &matching_ids);
    let target: Option<ProviderConnection> = if let Some(id) = &req.connection_id {
        match connections.iter().find(|c| &c.id == id) {
            Some(conn) if matching_ids.contains(&conn.id) => Some(conn.clone()),
            Some(_) => {
                return err(
                    409,
                    format!("connection '{id}' exists but does not belong to catalog provider '{catalog_id}'"),
                )
            }
            None => None,
        }
    } else if let Some(key) = &req.api_key {
        matching
            .iter()
            .find(|c| c.api_key.as_deref().map(str::trim) == Some(key.as_str()))
            .map(|c| (*c).clone())
    } else if provider.auth_type == "none" {
        matching.first().map(|c| (*c).clone())
    } else {
        None
    };
    if let Some(conn) = &target {
        connection_provider = conn.provider.clone();
    }
    if target.is_none() && !hint_ids.is_empty() {
        warnings.push(format!(
            "existing connection(s) {} resemble this provider by name suffix or base-URL host only; they are not adopted or modified — onboarding creates its own connection",
            hint_ids.join(", ")
        ));
    }
    if slug_fell_back && target.is_none() {
        warnings.push(format!(
            "provider id '{}' would collide with a catalogue provider, alias or reserved name; the connection lives under '{}' instead",
            provider.id, connection_provider
        ));
    }
    let planned_id = target
        .as_ref()
        .map(|c| c.id.clone())
        .or_else(|| req.connection_id.clone())
        .unwrap_or_else(|| format!("conn-{}", crate::server::security::random_id(8)));

    if !dry_run {
        if let Some(conn) = &target {
            if crate::server::admin::connection_probe_is_internal(&state, conn) {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "onboarding over an internal provider connection",
                ) {
                    return e.into();
                }
            }
        }
    }

    // Base URL: operator > existing connection > catalog > registry
    // default. Never guessed beyond those four named sources.
    let policy = if req.allow_internal {
        SsrfPolicy::AllowInternal
    } else {
        SsrfPolicy::PublicOnly
    };
    let registry_base = if state.registry.contains(&provider.id) {
        state.config.base_url_for(&state.registry, &provider.id)
    } else {
        None
    };
    let candidates: Vec<(&str, Option<String>)> = vec![
        ("operator", req.base_url.clone()),
        (
            "existing-connection",
            target.as_ref().and_then(|c| c.base_url.clone()),
        ),
        (
            "catalog",
            if executor_only { None } else { provider.base_url.clone() },
        ),
        ("registry", if executor_only { None } else { registry_base }),
    ];
    let mut base_url: Option<String> = None;
    let mut base_url_source: Option<&str> = None;
    for (source, candidate) in candidates {
        let Some(candidate) = candidate.filter(|b| !b.trim().is_empty()) else {
            continue;
        };
        if !crate::config::is_usable_base_url(&candidate) {
            if source == "operator" {
                return err(400, "baseUrl is a placeholder/example URL; supply the provider's real API base URL");
            }
            warnings.push(format!("{source} base URL is a placeholder and was ignored"));
            continue;
        }
        match crate::server::providers_admin::validate_base_url_resolved(&candidate, policy).await {
            Ok(valid) => {
                base_url = Some(valid.trim_end_matches('/').to_string());
                base_url_source = Some(source);
                break;
            }
            Err(e) => {
                if source == "operator" {
                    return err(400, format!("invalid baseUrl: {e}"));
                }
                warnings.push(format!("{source} base URL rejected ({e}); supply baseUrl explicitly"));
            }
        }
    }
    // Executor-only with no operator/existing endpoint: the honest
    // state is "executor required", never "supply a base URL".
    let requires_executor = executor_only && base_url.is_none();
    let requires_base_url = base_url.is_none() && !requires_executor;
    if let (Some(chosen), Some(catalog_base)) = (&base_url, &provider.base_url) {
        if host_of(chosen) != host_of(catalog_base) {
            warnings.push(
                "the chosen base URL host differs from the catalogued host; the operator key will be sent to the chosen host"
                    .to_string(),
            );
        }
    }

    // Key: supplied, else the existing connection's (re-adding must not
    // demand a re-paste), else required unless the offer is keyless.
    if let Some(key) = &req.api_key {
        if !crate::config::is_usable_api_key(key) {
            return err(400, "apiKey looks like a placeholder; paste the provider key");
        }
    }
    let effective_key: Option<String> = req
        .api_key
        .clone()
        .or_else(|| {
            target
                .as_ref()
                .and_then(|c| c.api_key.clone())
                .filter(|k| crate::config::is_usable_api_key(k))
        })
        .or_else(|| provider.anonymous_api_key.clone());
    if req.api_key.is_none()
        && provider.anonymous_api_key.is_some()
        && effective_key == provider.anonymous_api_key
    {
        warnings.push(
            "using the provider's documented anonymous key; a real account key buys higher priority"
                .to_string(),
        );
    }
    let requires_api_key = provider.auth_type != "none" && effective_key.is_none();

    let proxy_url = match &req.proxy_url {
        Some(raw) => match validate_proxy_url_of(Some(raw)) {
            Ok(valid) => valid,
            Err(e) => return err(400, e),
        },
        None => target.as_ref().and_then(|c| c.proxy_url.clone()),
    };
    let name = req
        .name
        .clone()
        .or_else(|| target.as_ref().map(|c| c.name.clone()).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| {
            if provider.name.is_empty() {
                provider.id.clone()
            } else {
                provider.name.clone()
            }
        });
    let enabled = req
        .enabled
        .unwrap_or_else(|| target.as_ref().map(|c| c.enabled).unwrap_or(true));

    // Selected models: the operator's list, else every active catalog model.
    let catalog_models: HashMap<&str, &CatalogModel> = provider
        .models
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();
    let selected: Vec<String> = match &req.models {
        Some(models) => models.clone(),
        None => provider
            .models
            .iter()
            .filter(|m| m.status == "active")
            .map(|m| m.id.clone())
            .collect(),
    };
    if selected.is_empty() {
        return err(
            422,
            format!("free-catalog provider '{catalog_id}' has no active catalog models; supply models explicitly"),
        );
    }
    for model in &selected {
        match catalog_models.get(model.as_str()) {
            Some(catalog_model) if catalog_model.status != "active" => warnings.push(format!(
                "model '{model}' is {} in the catalog and was selected anyway",
                catalog_model.status
            )),
            None => warnings.push(format!(
                "model '{model}' is not in the catalog; its free status is unverified"
            )),
            _ => {}
        }
    }

    if !dry_run {
        let mut provisional = target.clone().unwrap_or_default();
        provisional.id = planned_id.clone();
        provisional.provider = connection_provider.clone();
        provisional.name = name.clone();
        provisional.api_key = effective_key.clone();
        provisional.base_url = base_url.clone();
        provisional.allow_internal = Some(req.allow_internal);
        provisional.allow_internal_inferred = false;
        provisional.proxy_url = proxy_url.clone();
        provisional.enabled = enabled;
        provisional.free_lane_account =
            target.as_ref().is_some_and(|t| t.free_lane_account);
        if let Err(e) = crate::server::admin::internal_arming_gate(
            &state,
            &headers,
            target.as_ref(),
            &provisional,
        ) {
            return e.into();
        }
        if let Err(e) = crate::server::admin::free_lane_designation_gate(
            &state,
            &headers,
            target.as_ref(),
            &provisional,
        ) {
            return e.into();
        }
        // Overwriting a designated target at all is operator-tier:
        // onboarding probes its key and writes provenance/combo/
        // quota side state even when the row itself is unchanged.
        if let Some(target_conn) = target.as_ref() {
            if let Err(e) = crate::server::admin::designated_connection_mutation_gate(
                &state,
                &headers,
                target_conn,
            ) {
                return e.into();
            }
        }
        if crate::server::admin::connection_probe_is_internal(&state, &provisional) {
            if let Err(e) = crate::server::auth::require_not_admin_key(
                &state,
                &headers,
                "onboarding an internal provider connection",
            ) {
                return e.into();
            }
        }
    }

    // Pre-probe re-read: the target snapshot predates awaits (DNS
    // validation), so designation/internal retarget may have landed
    // since. An admin must not probe a now-protected row's key.
    if !dry_run {
        if let Some(fresh) = state.provider_connections.get(&planned_id) {
            if let Err(e) =
                crate::server::admin::internal_connection_probe_gate(&state, &headers, &fresh)
            {
                return e.into();
            }
        }
    }

    // Discovery + probes. A preview (dry run) never touches the network:
    // no discovery, no probes, the key is never sent. On an add, both
    // are skipped (not failed) when the wizard has not supplied a base
    // URL / key yet, so the plan can still name what is missing.
    let network_ready = !dry_run && base_url.is_some() && !requires_api_key;
    let entry = base_url
        .as_deref()
        .map(|base| probe_entry(&state, &connection_provider, base, &selected));
    let discovery = if req.discover && network_ready {
        discover_models(
            &state,
            entry.as_ref().expect("entry when base present"),
            &connection_provider,
            &planned_id,
            proxy_url.as_deref(),
            base_url.as_deref().expect("base when network ready"),
            effective_key.as_deref(),
            req.probe_timeout_ms.max(DEFAULT_PROBE_TIMEOUT_MS),
        )
        .await
    } else {
        Discovery::not_attempted()
    };
    if discovery.attempted && !discovery.ok {
        warnings.push(
            "model discovery failed; falling back to the catalog model list".to_string(),
        );
    }
    let probed_models: Vec<String> = if req.probe && network_ready {
        selected.iter().take(req.probe_limit).cloned().collect()
    } else {
        Vec::new()
    };
    let outcomes: HashMap<String, ProbeOutcome> = if probed_models.is_empty() {
        HashMap::new()
    } else {
        probe_models(
            &state,
            entry.as_ref().expect("entry when base present"),
            &connection_provider,
            &planned_id,
            proxy_url.as_deref(),
            base_url.as_deref().expect("base when network ready"),
            effective_key.as_deref(),
            &probed_models,
            req.probe_timeout_ms,
            req.probe_max_tokens,
        )
        .await
    };

    let discovered_set: HashSet<&str> = discovery.models.iter().map(String::as_str).collect();
    let mut model_rows: Vec<Value> = Vec::new();
    let mut routable: Vec<String> = Vec::new();
    // Stored on the connection roster: routable models, plus — only
    // under the operator's explicit `probe: false` force — unverified
    // selected models. Everything else selected (unprobed, skipped,
    // failed, auth-rejected, payment-required) is kept off the roster
    // and hidden, so it cannot route on the catalog's say-so.
    let mut stored: Vec<String> = Vec::new();
    let mut not_stored: Vec<String> = Vec::new();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, model) in selected.iter().enumerate() {
        let outcome = if let Some(outcome) = outcomes.get(model) {
            outcome.clone()
        } else if dry_run {
            ProbeOutcome::unprobed("preview: discovery and probing run only on add")
        } else if req.probe && network_ready && index >= req.probe_limit {
            ProbeOutcome::skipped()
        } else if !req.probe {
            ProbeOutcome::unprobed("probing disabled for this call")
        } else if requires_executor {
            ProbeOutcome::unprobed("executor required; no OpenAI-compatible endpoint to probe")
        } else if requires_base_url {
            ProbeOutcome::unprobed("no base URL resolved yet")
        } else if requires_api_key {
            ProbeOutcome::unprobed("no api key supplied yet")
        } else {
            ProbeOutcome::unprobed("not probed")
        };
        *counts.entry(outcome.status.as_str()).or_default() += 1;
        if outcome.status.routable() {
            routable.push(model.clone());
            stored.push(model.clone());
        } else if !req.probe && outcome.status == ProbeStatus::Unprobed {
            stored.push(model.clone());
        } else {
            not_stored.push(model.clone());
        }
        let catalog_model = catalog_models.get(model.as_str());
        model_rows.push(json!({
            "id": model,
            "source": if catalog_model.is_some() { "catalog" } else { "operator" },
            "category": catalog_model.and_then(|m| m.category.clone()),
            "poolKey": catalog_model.and_then(|m| m.pool_key.clone()),
            "discovered": if discovery.ok { json!(discovered_set.contains(model.as_str())) } else { Value::Null },
            "selected": true,
            "routable": outcome.status.routable(),
            "stored": stored.contains(model),
            "probe": outcome.to_json(),
        }));
    }
    if !dry_run && !req.probe && routable.is_empty() && !stored.is_empty() {
        warnings.push(
            "probing was disabled: selected models are stored unverified, are not routable, and stay out of combos until a probed add verifies them"
                .to_string(),
        );
    }
    let extra_models: Vec<&String> = discovery
        .models
        .iter()
        .filter(|m| !catalog_models.contains_key(m.as_str()))
        .collect();

    // Quota plan from the selected active catalog models.
    let quota_models: Vec<&CatalogModel> = selected
        .iter()
        .filter_map(|id| catalog_models.get(id.as_str()).copied())
        .filter(|m| m.status == "active")
        .collect();
    let plan = quota_plan(&quota_models);
    warnings.extend(plan.warnings.iter().cloned());
    let prior_quota = state.quota.limits();
    let account_kept = !plan.account.is_empty()
        && prior_quota
            .accounts
            .get(&planned_id)
            .is_some_and(|existing| existing != &plan.account)
        && !req.quota_overwrite;
    let pool_rows: Vec<Value> = plan
        .pools
        .iter()
        .map(|(pool_key, set)| {
            let id = pool_id(pool_key, &planned_id);
            let kept = prior_quota
                .pools
                .iter()
                .find(|p| p.id == id)
                .is_some_and(|existing| existing.limits != *set)
                && !req.quota_overwrite;
            json!({
                "id": id,
                "name": format!("{} free pool ({pool_key})", provider.name),
                "poolKey": pool_key,
                "limits": limit_json(set),
                "keptExisting": kept,
            })
        })
        .collect();
    let quota_json = json!({
        "apply": req.apply_quota,
        "accountLimits": if plan.account.is_empty() { Value::Null } else { limit_json(&plan.account) },
        "accountLimitsKeptExisting": account_kept,
        "pools": pool_rows,
        "unenforced": plan.unenforced,
    });

    // Combo offer (always) / creation (opt-in).
    let combo_name = req
        .combo_name
        .clone()
        .unwrap_or_else(|| format!("free-{}", provider.id));
    let combo_targets: Vec<String> = routable
        .iter()
        .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
        .map(|model| format!("{connection_provider}/{model}"))
        .collect();
    let combo_truncated = routable.len() > combo_targets.len();
    let existing_combo = state.combos.get(&combo_name);
    let config_combo_exists = state.config.combos.iter().any(|c| c.name == combo_name);
    let combo_offer = json!({
        "suggestedName": combo_name,
        "exists": existing_combo.is_some() || config_combo_exists,
        "targets": combo_targets,
        "truncated": combo_truncated,
        "note": "auto/best-free is a reserved built-in and is never written; a family combo is the offer",
    });
    if req.combo_create && !dry_run {
        if config_combo_exists {
            return err(
                409,
                format!("combo '{combo_name}' is defined in config and is read-only; choose another combo name"),
            );
        }
        if combo_targets.is_empty() {
            return err(422, "no routable models to put in a combo");
        }
        let probe_combo = ManagedCombo {
            id: String::new(),
            name: combo_name.clone(),
            strategy: req.combo_strategy.clone(),
            providers: combo_targets.clone(),
            models: Vec::new(),
            targets: combo_targets
                .iter()
                .map(|spec| ComboTarget {
                    target: spec.clone(),
                    connection_id: Some(planned_id.clone()),
                    enabled: true,
                    ..Default::default()
                })
                .collect(),
            enabled: true,
            default_model: None,
            tags: Vec::new(),
            created_at_ms: 0,
            ..Default::default()
        };
        if let Err(message) = validate_combo(&probe_combo) {
            return err(400, message);
        }
        // Onboarding combo creation is a combo write: the same
        // internal-routing gate as POST /v1/combos/managed. A
        // caller-chosen name must not hijack an internal combo,
        // bare model or provider, nor append to/enable one.
        if let Err(e) = crate::server::dashboard::combo_write_gate(
            &state,
            &headers,
            existing_combo.as_ref(),
            Some(&probe_combo),
        ) {
            return e.into();
        }
    }

    let discovery_json = json!({
        "attempted": discovery.attempted,
        "ok": discovery.ok,
        "latencyMs": discovery.latency_ms,
        "modelCount": discovery.models.len(),
        "extraModels": extra_models.iter().take(20).collect::<Vec<_>>(),
        "extraModelCount": extra_models.len(),
        "error": discovery.error,
    });
    let connection_json = |created: bool| {
        json!({
            "id": planned_id,
            "provider": connection_provider,
            "name": name,
            "baseUrl": base_url,
            "enabled": enabled,
            "existing": target.is_some(),
            "created": created,
            "apiKeyMasked": effective_key.as_deref().map(mask_key),
            "models": stored,
            "routableModels": routable,
            "hiddenModels": not_stored,
        })
    };
    let base_response = |applied: bool, created: bool, combo_result: Value| {
        let connections_now = state.provider_connections.all_unmasked();
        let (provenance_now, _) = load_onboarding_provenance(&state.config.data_dir);
        let today = today_iso();
        json!({
            "ok": true,
            "dryRun": dry_run,
            "applied": applied,
            "providerId": provider.id,
            "catalogProvider": render_provider(&state, provider, &connections_now, &provenance_now, true, true, &today),
            "connection": connection_json(created),
            "baseUrl": base_url,
            "baseUrlSource": base_url_source,
            "requiresBaseUrl": requires_base_url,
            "requiresExecutor": requires_executor,
            "requiresApiKey": requires_api_key,
            "authType": provider.auth_type,
            "signupUrl": provider.signup_url,
            "discovery": discovery_json,
            "models": model_rows,
            "probeBudget": {
                "limit": req.probe_limit,
                "probed": outcomes.len(),
                "maxModels": MAX_PROBE_MODELS,
                "maxTokensPerModel": req.probe_max_tokens,
                "timeoutMs": req.probe_timeout_ms,
                "concurrency": PROBE_CONCURRENCY,
                "counts": counts,
            },
            "quota": quota_json,
            "comboOffer": combo_offer,
            "combo": combo_result,
            "warnings": warnings,
        })
    };

    if dry_run {
        return Json(base_response(false, false, Value::Null)).into_response();
    }
    if requires_executor {
        return err(
            422,
            format!(
                "free-catalog provider '{catalog_id}' is executor-only: its endpoint is a web/CLI session integration, not an OpenAI-compatible API, so a base URL + key cannot onboard it; it needs a dedicated executor (or pass baseUrl pointing at your own OpenAI-compatible proxy for it)"
            ),
        );
    }
    if requires_base_url {
        return err(
            422,
            format!(
                "no base URL is catalogued for '{catalog_id}' and none was supplied; pass baseUrl (the provider's OpenAI-compatible API root) — it is never guessed"
            ),
        );
    }
    if requires_api_key {
        return err(
            422,
            format!("catalog provider '{catalog_id}' needs an api key; pass apiKey from the provider's signup page"),
        );
    }
    let probed = outcomes.len();
    let auth_failed = outcomes
        .values()
        .filter(|o| o.status == ProbeStatus::AuthFailed)
        .count();
    let verified_or_quota = outcomes
        .values()
        .filter(|o| matches!(o.status, ProbeStatus::Verified | ProbeStatus::QuotaBlocked))
        .count();
    if probed > 0 && verified_or_quota == 0 && auth_failed == probed {
        state.audit(
            "free_catalog.onboarding_add",
            format!("provider={catalog_id} id={planned_id} rejected: credential rejected by every probed model"),
            false,
        );
        return err(
            422,
            "every probed model rejected the credential; check the api key and baseUrl, or retry with probe:false to store the connection anyway",
        );
    }
    if routable.is_empty() && stored.is_empty() {
        return err(
            422,
            "no selected model is routable after probing; fix the baseUrl/key, raise probeLimit, or retry with probe:false to store the connection unverified (stored models are not routable and stay out of combos)",
        );
    }
    // ---- writes, with rollback -------------------------------------------
    // Re-read the combo/quota entries the writes touch before
    // mutating anything: writing from the post-probe snapshots
    // would clobber a concurrent operator edit. The connection
    // needs no such check here — its write is already conditional
    // (`upsert_if_unchanged` against the pre-probe snapshot, 409
    // on change). Combo and quota get the same refusal up front,
    // and again at their commit points below for edits landing
    // while the earlier writes run.
    if req.combo_create && combo_snapshot_changed(&existing_combo, &state.combos.get(&combo_name)) {
        state.audit(
            "free_catalog.onboarding_add",
            format!("provider={catalog_id} id={planned_id} combo concurrent edit; refused"),
            false,
        );
        return err(
            409,
            format!("combo '{combo_name}' changed during onboarding; retry"),
        );
    }
    if req.apply_quota
        && (!plan.account.is_empty() || !plan.pools.is_empty())
        && quota_plan_targets_changed(&prior_quota, &state.quota.limits(), &planned_id, &plan)
    {
        state.audit(
            "free_catalog.onboarding_add",
            format!("provider={catalog_id} id={planned_id} quota concurrent edit; refused"),
            false,
        );
        return err(409, "quota limits changed during onboarding; retry the add");
    }
    let prior_conn = target.clone();
    let prior_combo = existing_combo.clone();
    let prior_overlay = state
        .credentials_overlay
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&connection_provider)
        .cloned();
    let registry_existed = state.registry.contains(&connection_provider);
    // Rollback may only undo what this add actually installed, and
    // only while it still stands as installed: a concurrent
    // operator edit/delete of the combo, provenance entry,
    // connection or quota document during probing/writing must
    // never be resurrected or clobbered by a failed add. Every
    // restore below is conditional on current == installed.
    // (base doc, installed doc, prior account limits,
    //  installed account limits if actually written, pool installs)
    type WrittenQuota = (
        QuotaLimits,
        QuotaLimits,
        Option<LimitSet>,
        Option<LimitSet>,
        Vec<PoolInstall>,
    );
    let written_quota: std::cell::RefCell<Option<WrittenQuota>> = std::cell::RefCell::new(None);
    let installed_conn: std::cell::RefCell<Option<ProviderConnection>> =
        std::cell::RefCell::new(None);
    let installed_combo: std::cell::RefCell<Option<ManagedCombo>> = std::cell::RefCell::new(None);
    // (prior entry at write-time reload, installed entry)
    let installed_provenance: std::cell::RefCell<
        Option<(Option<ProvenanceEntry>, ProvenanceEntry)>,
    > = std::cell::RefCell::new(None);
    // Overlay snapshot apply_connection installed, even when the
    // connection write then failed: a rejected add must not leave
    // its credential in the live overlay.
    let applied_overlay: std::cell::RefCell<
        Option<Option<crate::config::ProviderCredentials>>,
    > = std::cell::RefCell::new(None);
    let rollback = |state: &Arc<AppState>| {
        // Combo first (it pins the connection), then quota, then the
        // connection and the live registry/overlay state it touched.
        // No installed combo (every pre-install failure, including
        // the fresh!=prior 409) touches the combo at all.
        if let Some(installed) = installed_combo.borrow().as_ref() {
            if let Err(e) = state
                .combos
                .restore_if_unchanged(installed, prior_combo.clone())
            {
                tracing::warn!(error = %e, "onboarding rollback could not restore the prior combo");
            }
        }
        if let Some((base, written, prior_account, installed_account, overwritten)) =
            written_quota.borrow().as_ref()
        {
            let _update = state.quota.lock_limits_update();
            let current = state.quota.limits();
            let restored = if current == *written {
                base.clone()
            } else {
                // A concurrent edit landed after ours: remove only
                // what this add contributed, keep the rest.
                undo_quota_install(
                    current,
                    &planned_id,
                    installed_account.as_ref(),
                    prior_account,
                    overwritten,
                )
            };
            if restored.save(&state.config.data_dir).is_ok() {
                state.quota.set_limits(restored);
            }
        }
        let restore_overlay = |state: &Arc<AppState>| {
            let mut overlay = state
                .credentials_overlay
                .write()
                .unwrap_or_else(|e| e.into_inner());
            match &prior_overlay {
                Some(cred) => {
                    overlay.insert(connection_provider.clone(), cred.clone());
                }
                None => {
                    overlay.remove(&connection_provider);
                }
            }
        };
        match installed_conn.borrow().as_ref() {
            Some(installed) => match &prior_conn {
                Some(conn) => {
                    // Conditional write first: applying the restored
                    // row to the overlay before it would clobber a
                    // concurrent operator edit the write then skips.
                    let restored_ok = state
                        .provider_connections
                        .upsert_if_unchanged(Some(installed), conn.clone())
                        .unwrap_or(false);
                    if restored_ok {
                        let mut restored = conn.clone();
                        if let Err(error) =
                            crate::server::admin::apply_connection(state, &mut restored)
                        {
                            tracing::warn!(%error,
                                "onboarding rollback: failed to re-apply restored connection");
                        }
                    }
                }
                None => {
                    let removed = state
                        .provider_connections
                        .remove_if_unchanged(installed)
                        .unwrap_or(false);
                    if removed {
                        let still_used = state
                            .provider_connections
                            .all_unmasked()
                            .iter()
                            .any(|c| c.provider == connection_provider);
                        if !registry_existed && !still_used {
                            state.registry.unregister(&connection_provider);
                        }
                        restore_overlay(state);
                    }
                }
            },
            None => {
                // Connection never stored, but apply_connection may
                // have installed registry/overlay state. Undo only
                // while the overlay still equals what we applied.
                if let Some(applied) = applied_overlay.borrow().as_ref() {
                    let current_overlay = state
                        .credentials_overlay
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&connection_provider)
                        .cloned();
                    if current_overlay == *applied {
                        restore_overlay(state);
                        let still_used = state
                            .provider_connections
                            .all_unmasked()
                            .iter()
                            .any(|c| c.provider == connection_provider);
                        if !registry_existed && !still_used {
                            state.registry.unregister(&connection_provider);
                        }
                    }
                }
            }
        }
        if let Some((prior_entry, installed_entry)) =
            installed_provenance.borrow().as_ref()
        {
            // Corrupt/unreadable doc: helper errors, never overwritten.
            if let Err(error) =
                update_onboarding_provenance(&state.config.data_dir, |provenance_now| {
                if provenance_now.get(&planned_id) == Some(installed_entry) {
                    match prior_entry {
                        Some(entry) => {
                            provenance_now.insert(planned_id.clone(), entry.clone());
                        }
                        None => {
                            provenance_now.remove(&planned_id);
                        }
                    }
                    (true, ())
                } else {
                    (false, ())
                }
                })
            {
                tracing::warn!(%error,
                    "onboarding rollback: failed to restore provenance");
            }
        }
        crate::server::admin::refresh_account_pool(state, &connection_provider);
    };

    let mut conn = target.clone().unwrap_or_default();
    conn.id = planned_id.clone();
    conn.provider = connection_provider.clone();
    if !state.registry.contains(&provider.id)
        && !crate::registry::is_compatible_id(&connection_provider)
    {
        conn.custom_kind = Some("openai".to_string());
    }
    conn.name = name.clone();
    conn.api_key = effective_key.clone();
    conn.base_url = base_url.clone();
    conn.allow_internal = Some(req.allow_internal);
    conn.allow_internal_inferred = false;
    conn.proxy_url = proxy_url.clone();
    conn.enabled = enabled;
    if conn.created_at_ms == 0 {
        conn.created_at_ms = crate::server::security::now_ms();
    }
    for model in &stored {
        if !conn.model_list.contains(model) {
            conn.model_list.push(model.clone());
        }
    }
    conn.model_list
        .retain(|m| !not_stored.contains(m) || !selected.contains(m));
    if discovery.ok {
        conn.synced_models = discovery.models.clone();
        for (model, metadata) in &discovery.metadata {
            conn.model_metadata.insert(model.clone(), metadata.clone());
        }
        conn.synced_at_ms = crate::server::security::now_ms();
    } else if conn.synced_models.is_empty() {
        conn.synced_models = stored.clone();
    }
    conn.hidden_models.retain(|m| !stored.contains(m));
    for model in &not_stored {
        if !conn.hidden_models.contains(model) {
            conn.hidden_models.push(model.clone());
        }
    }

    if let Err(e) = crate::server::admin::internal_arming_gate(
        &state,
        &headers,
        prior_conn.as_ref(),
        &conn,
    ) {
        return e.into();
    }
    if let Err(e) = crate::server::admin::free_lane_designation_gate(
        &state,
        &headers,
        prior_conn.as_ref(),
        &conn,
    ) {
        return e.into();
    }
    if crate::server::admin::connection_probe_is_internal(&state, &conn) {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "onboarding an internal provider connection",
        ) {
            return e.into();
        }
    }
    if let Err(message) = crate::server::admin::apply_connection(&state, &mut conn) {
        state.audit(
            "free_catalog.onboarding_add",
            format!("provider={catalog_id} id={planned_id} rejected: {message}"),
            false,
        );
        return err(400, message);
    }
    *applied_overlay.borrow_mut() = Some(
        state
            .credentials_overlay
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&connection_provider)
            .cloned(),
    );
    match state
        .provider_connections
        .upsert_if_unchanged(prior_conn.as_ref(), conn.clone())
    {
        Ok(true) => {
            *installed_conn.borrow_mut() = Some(conn.clone());
        }
        Ok(false) => {
            rollback(&state);
            state.audit(
                "free_catalog.onboarding_add",
                format!("provider={catalog_id} id={planned_id} concurrent edit; refused"),
                false,
            );
            return err(
                409,
                "connection changed while onboarding was probing; retry the add",
            );
        }
        Err(message) => {
            rollback(&state);
            state.audit(
                "free_catalog.onboarding_add",
                format!("provider={catalog_id} id={planned_id} persist failed; rolled back"),
                false,
            );
            return err(500, format!("could not persist connection (rolled back): {message}"));
        }
    }
    crate::server::admin::refresh_account_pool(&state, &connection_provider);

    // Stored provenance: record that this connection belongs to this
    // catalog provider, so a later add recognises it (collision
    // fallback slugs included) without suffix/host guessing. The
    // whole load-modify-save runs under the provenance lock so a
    // concurrent add's record survives; the guard drops before any
    // rollback, which takes the lock itself.
    let provenance_result = update_onboarding_provenance(&state.config.data_dir, |provenance_now| {
        let prior_entry = provenance_now.get(&planned_id).cloned();
        let installed_entry = ProvenanceEntry {
            catalog_provider: provider.id.clone(),
            connection_provider: conn.provider.clone(),
        };
        provenance_now.insert(planned_id.clone(), installed_entry.clone());
        (true, (prior_entry, installed_entry))
    });
    match provenance_result {
        Ok(installed) => {
            *installed_provenance.borrow_mut() = Some(installed);
        }
        Err(message) => {
            rollback(&state);
            state.audit(
                "free_catalog.onboarding_add",
                format!("provider={catalog_id} id={planned_id} provenance failed; rolled back"),
                false,
            );
            return err(
                500,
                format!("could not persist onboarding provenance (rolled back): {message}"),
            );
        }
    }

    // Quota defaults. Existing operator limits are kept unless overwrite
    // was asked for: onboarding must not silently widen or narrow a budget
    // the operator already tuned.
    if req.apply_quota && (!plan.account.is_empty() || !plan.pools.is_empty()) {
        // Apply the plan to the document live at write time, under the
        // update lock: `prior_quota` predates the connection write and
        // any unrelated quota edit that landed meanwhile must survive.
        // An edit to the very entries this plan writes is a 409
        // instead: applying (especially with quota overwrite) would
        // clobber it, and the pre-write check above cannot see edits
        // landing while the connection/provenance writes ran.
        let _update = state.quota.lock_limits_update();
        let base_quota: QuotaLimits = state.quota.limits();
        if quota_plan_targets_changed(&prior_quota, &base_quota, &planned_id, &plan) {
            drop(_update);
            rollback(&state);
            state.audit(
                "free_catalog.onboarding_add",
                format!("provider={catalog_id} id={planned_id} quota concurrent edit; refused"),
                false,
            );
            return err(
                409,
                "quota limits changed during onboarding; retry the add (rolled back)",
            );
        }
        let mut doc: QuotaLimits = base_quota.clone();
        let prior_account = doc.accounts.get(&planned_id).cloned();
        let mut overwritten_pools: Vec<PoolInstall> = Vec::new();
        let installed_account = if !plan.account.is_empty()
            && (req.quota_overwrite || !doc.accounts.contains_key(&planned_id))
        {
            doc.accounts
                .insert(planned_id.clone(), plan.account.clone());
            Some(plan.account.clone())
        } else {
            None
        };
        for (pool_key, set) in &plan.pools {
            let id = pool_id(pool_key, &planned_id);
            let installed_member = PoolMember {
                provider: Some(connection_provider.clone()),
                connection_id: planned_id.clone(),
            };
            match doc.pools.iter_mut().find(|p| p.id == id) {
                Some(existing) => {
                    let prior_member = existing
                        .members
                        .iter()
                        .find(|m| m.connection_id == planned_id)
                        .cloned();
                    let overwritten_limits = if req.quota_overwrite {
                        let prior = existing.limits.clone();
                        existing.limits = set.clone();
                        Some((prior, set.clone()))
                    } else {
                        None
                    };
                    overwritten_pools.push(PoolInstall {
                        id: id.clone(),
                        pool_existed: true,
                        prior_member: prior_member.clone(),
                        installed_member: installed_member.clone(),
                        overwritten_limits,
                        installed_pool: None,
                    });
                    if prior_member.is_none() {
                        existing.members.push(installed_member);
                    }
                }
                None => {
                    let pool = QuotaPool {
                        id: id.clone(),
                        name: format!("{} free pool ({pool_key})", provider.name)
                            .chars()
                            .take(120)
                            .collect(),
                        members: vec![installed_member.clone()],
                        limits: set.clone(),
                        enabled: true,
                    };
                    overwritten_pools.push(PoolInstall {
                        id,
                        pool_existed: false,
                        prior_member: None,
                        installed_member,
                        overwritten_limits: None,
                        installed_pool: Some(pool.clone()),
                    });
                    doc.pools.push(pool);
                }
            }
        }
        let quota_result = doc.validate().map_err(|e| (400, e)).and_then(|()| {
            doc.save(&state.config.data_dir)
                .map_err(|e| (500, format!("could not write quota limits: {e}")))
        });
        match quota_result {
            Ok(()) => {
                *written_quota.borrow_mut() = Some((
                    base_quota.clone(),
                    doc.clone(),
                    prior_account,
                    installed_account,
                    overwritten_pools,
                ));
                state.quota.set_limits(doc);
            }
            Err((status, message)) => {
                rollback(&state);
                state.audit(
                    "free_catalog.onboarding_add",
                    format!("provider={catalog_id} id={planned_id} quota write failed; rolled back"),
                    false,
                );
                return err(status, format!("{message} (rolled back)"));
            }
        }
    }

    // Optional combo, targets pinned to this connection so a sibling
    // account is never substituted for the verified one.
    let mut combo_result = Value::Null;
    if req.combo_create {
        let mut combo = prior_combo.clone().unwrap_or(ManagedCombo {
            id: String::new(),
            name: combo_name.clone(),
            strategy: None,
            providers: Vec::new(),
            models: Vec::new(),
            targets: Vec::new(),
            enabled: true,
            default_model: None,
            tags: vec!["free-catalog".to_string()],
            created_at_ms: 0,
            ..Default::default()
        });
        if let Some(strategy) = &req.combo_strategy {
            combo.strategy = Some(strategy.clone());
        } else if combo.strategy.is_none() {
            combo.strategy = Some("priority".to_string());
        }
        combo.enabled = true;
        for spec in &combo_targets {
            if !combo.targets.iter().any(|t| &t.target == spec) {
                combo.targets.push(ComboTarget {
                    target: spec.clone(),
                    connection_id: Some(planned_id.clone()),
                    enabled: true,
                    ..Default::default()
                });
            }
        }
        if let Err(message) = validate_combo(&combo).and_then(|()| {
            crate::server::combos_admin::validate_combo_pins(
                &combo,
                |pin| {
                    state
                        .provider_connections
                        .get(pin)
                        .map(|connection| connection.provider)
                },
                |provider_id| state.registry.contains(provider_id),
            )
        }) {
            rollback(&state);
            state.audit(
                "free_catalog.onboarding_add",
                format!("provider={catalog_id} id={planned_id} combo rejected; rolled back"),
                false,
            );
            return err(400, format!("{message} (rolled back)"));
        }
        let created = prior_combo.is_none();
        // Re-gate at commit under the gate-apply lock against the
        // combo as it stands now: an operator edit (or internal
        // creation) during probing must not be overwritten by
        // this stale merge.
        let _gate = crate::server::admin::gate_apply_lock();
        let fresh_combo = state.combos.get(&combo_name);
        if combo_snapshot_changed(&prior_combo, &fresh_combo) {
            rollback(&state);
            return err(
                409,
                format!("combo '{combo_name}' changed during onboarding; retry (rolled back)"),
            );
        }
        if let Err(e) = crate::server::dashboard::combo_write_gate(
            &state,
            &headers,
            fresh_combo.as_ref(),
            Some(&combo),
        ) {
            rollback(&state);
            return e.into();
        }
        let saved = match state.combos.try_upsert(combo) {
            Ok(saved) => saved,
            Err(e) => {
                let status = match e {
                    crate::server::combos_admin::ComboUpsertError::DuplicateName(_) => 409,
                    crate::server::combos_admin::ComboUpsertError::Invalid(_) => 400,
                    crate::server::combos_admin::ComboUpsertError::Persist(_) => 500,
                };
                rollback(&state);
                state.audit(
                    "free_catalog.onboarding_add",
                    format!("provider={catalog_id} id={planned_id} combo persist failed; rolled back"),
                    false,
                );
                return err(status, format!("{e} (rolled back)"));
            }
        };
        *installed_combo.borrow_mut() = Some(saved.clone());
        combo_result = json!({
            "id": saved.id,
            "name": saved.name,
            "strategy": saved.strategy,
            "created": created,
            "targets": saved.member_specs(),
        });
    }

    state.audit(
        "free_catalog.onboarding_add",
        format!(
            "provider={catalog_id} id={planned_id} connection={connection_provider} models={} verified={} quota={} combo={}",
            routable.len(),
            counts.get("verified").copied().unwrap_or(0),
            req.apply_quota,
            req.combo_create,
        ),
        true,
    );
    let created = prior_conn.is_none();
    (
        axum::http::StatusCode::CREATED,
        Json(base_response(true, created, combo_result)),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::free_catalog::QuotaHint;

    fn model(id: &str, pool: Option<&str>, hint: QuotaHint) -> CatalogModel {
        CatalogModel {
            id: id.to_string(),
            category: Some("permanent".to_string()),
            status: "active".to_string(),
            quota_hint: hint,
            pool_key: pool.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn shared_pool_budget_is_taken_once_not_summed() {
        let hint = QuotaHint {
            rpm: Some(20),
            rpd: Some(50),
            monthly_tokens: Some(1_200_000),
            shared_pool: true,
            ..Default::default()
        };
        let a = model("a:free", Some("openrouter-free"), hint.clone());
        let b = model("b:free", Some("openrouter-free"), hint);
        let plan = quota_plan(&[&a, &b]);
        assert!(plan.account.is_empty(), "shared hints belong to the pool");
        assert_eq!(plan.pools.len(), 1);
        let set = &plan.pools[0].1;
        assert_eq!(set.rpm, Some(20));
        assert_eq!(set.rpd, Some(50));
        assert_eq!(set.tp_month, Some(1_200_000), "pool budget must not double");
    }

    #[test]
    fn account_limits_take_the_most_restrictive_model() {
        let a = model(
            "a",
            None,
            QuotaHint { rpm: Some(30), tpd: Some(500_000), ..Default::default() },
        );
        let b = model(
            "b",
            None,
            QuotaHint { rpm: Some(10), tpd: Some(200_000), ..Default::default() },
        );
        let plan = quota_plan(&[&a, &b]);
        assert_eq!(plan.account.rpm, Some(10));
        assert_eq!(plan.account.tpd, Some(200_000));
        assert!(plan.pools.is_empty());
    }

    #[test]
    fn credits_and_neurons_are_reported_not_enforced() {
        let a = model(
            "a",
            Some("seek"),
            QuotaHint {
                credit_tokens: Some(100_000_000),
                neurons_per_day: Some(10_000),
                shared_pool: true,
                uncertain: true,
                ..Default::default()
            },
        );
        let plan = quota_plan(&[&a]);
        assert!(plan.account.is_empty() && plan.pools.is_empty());
        let kinds: Vec<&str> = plan
            .unenforced
            .iter()
            .filter_map(|u| u["kind"].as_str())
            .collect();
        assert_eq!(kinds, ["creditTokens", "neuronsPerDay"]);
    }

    #[test]
    fn pool_id_is_per_connection_and_within_caps() {
        let a = pool_id("openrouter-free", "conn-abc123");
        let b = pool_id("openrouter-free", "conn-def456");
        assert_ne!(a, b, "two accounts must not share one free-quota pool");
        assert!(a.len() <= 64);
        // Lossless ids keep their pre-hash shape, so pools created
        // before the hash suffix stay idempotent on re-add.
        assert_eq!(a, "free-openrouter-free-conn-abc123");
        let long = pool_id(&"x".repeat(200), "conn-abc123");
        assert!(long.len() <= 64, "{long}");
        // Distinct long pool keys / connection ids must not collide
        // through truncation into one shared budget.
        assert_ne!(
            pool_id(&format!("{}-a", "x".repeat(200)), "conn-abc123"),
            pool_id(&format!("{}-b", "x".repeat(200)), "conn-abc123"),
        );
        assert_ne!(
            pool_id("pool", &format!("{}-a", "c".repeat(200))),
            pool_id("pool", &format!("{}-b", "c".repeat(200))),
        );
        assert!(pool_id("pool", &"c".repeat(200)).len() <= 64);
        // Nor may sanitisation collide distinct keys into one pool.
        assert_ne!(pool_id("a/b", "conn-1"), pool_id("a-b", "conn-1"));
        assert_ne!(pool_id("Pool", "conn-1"), pool_id("pool", "conn-1"));
        let pool = QuotaPool {
            id: a,
            name: "x".into(),
            members: vec![PoolMember {
                provider: Some("openrouter".into()),
                connection_id: "conn-abc123".into(),
            }],
            limits: LimitSet {
                rpm: Some(20),
                ..Default::default()
            },
            enabled: true,
        };
        assert!(pool.validate().is_ok());
    }

    #[test]
    fn quota_plan_targets_changed_only_for_entries_the_plan_writes() {
        let plan = QuotaPlan {
            account: LimitSet {
                rpm: Some(20),
                ..Default::default()
            },
            pools: vec![(
                "poolkey".to_string(),
                LimitSet {
                    rpd: Some(50),
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        let pool = QuotaPool {
            id: pool_id("poolkey", "conn-1"),
            name: "pool".into(),
            members: Vec::new(),
            limits: LimitSet {
                rpd: Some(50),
                ..Default::default()
            },
            enabled: true,
        };
        let prior = QuotaLimits {
            accounts: HashMap::from([
                (
                    "conn-1".to_string(),
                    LimitSet {
                        rpm: Some(10),
                        ..Default::default()
                    },
                ),
                (
                    "other".to_string(),
                    LimitSet {
                        rpm: Some(5),
                        ..Default::default()
                    },
                ),
            ]),
            pools: vec![pool.clone()],
            ..Default::default()
        };
        // Unrelated edits survive via the fresh-document apply:
        // they must not refuse the add.
        let mut unrelated = prior.clone();
        unrelated.accounts.insert(
            "other".to_string(),
            LimitSet {
                rpm: Some(99),
                ..Default::default()
            },
        );
        unrelated.pools.push(QuotaPool {
            id: "unrelated".into(),
            ..pool.clone()
        });
        assert!(!quota_plan_targets_changed(
            &prior, &unrelated, "conn-1", &plan
        ));
        assert!(!quota_plan_targets_changed(&prior, &prior, "conn-1", &plan));

        // The account entry and the plan's pool are the clobber
        // surface: any change there refuses the add for a retry.
        let mut account_edited = prior.clone();
        account_edited.accounts.insert(
            "conn-1".to_string(),
            LimitSet {
                rpm: Some(7),
                ..Default::default()
            },
        );
        assert!(quota_plan_targets_changed(
            &prior,
            &account_edited,
            "conn-1",
            &plan
        ));
        let mut pool_edited = prior.clone();
        pool_edited.pools[0].limits = LimitSet {
            rpd: Some(1),
            ..Default::default()
        };
        assert!(quota_plan_targets_changed(
            &prior,
            &pool_edited,
            "conn-1",
            &plan
        ));
        let mut pool_deleted = prior.clone();
        pool_deleted.pools.clear();
        assert!(quota_plan_targets_changed(
            &prior,
            &pool_deleted,
            "conn-1",
            &plan
        ));
        // A pool appearing where the snapshot had none counts too.
        assert!(quota_plan_targets_changed(
            &QuotaLimits::default(),
            &prior,
            "conn-1",
            &plan
        ));
    }

    #[test]
    fn combo_snapshot_changed_detects_create_edit_and_delete() {
        let combo = ManagedCombo {
            name: "free-x".into(),
            ..Default::default()
        };
        assert!(!combo_snapshot_changed(&None, &None));
        assert!(!combo_snapshot_changed(
            &Some(combo.clone()),
            &Some(combo.clone())
        ));
        assert!(combo_snapshot_changed(&None, &Some(combo.clone())));
        assert!(combo_snapshot_changed(&Some(combo.clone()), &None));
        let edited = ManagedCombo {
            enabled: !combo.enabled,
            ..combo
        };
        assert!(combo_snapshot_changed(
            &Some(ManagedCombo {
                name: "free-x".into(),
                ..Default::default()
            }),
            &Some(edited)
        ));
    }

    #[test]
    fn quota_rollback_preserves_prior_pool_membership_and_empty_pool() {
        let member = PoolMember {
            provider: Some("prov".into()),
            connection_id: "conn-1".into(),
        };
        let other = PoolMember {
            provider: Some("prov".into()),
            connection_id: "conn-2".into(),
        };
        let install = |id: &str, existed: bool, prior: Option<PoolMember>| PoolInstall {
            id: id.into(),
            pool_existed: existed,
            prior_member: prior,
            installed_member: member.clone(),
            overwritten_limits: None,
            installed_pool: (!existed).then(|| QuotaPool {
                id: id.into(),
                name: String::new(),
                members: vec![member.clone()],
                limits: LimitSet::default(),
                enabled: true,
            }),
        };
        // Concurrent doc: pre-existing membership pool, pre-existing
        // empty pool we filled, pool we created, pool we created
        // that a concurrent edit also joined.
        let doc = QuotaLimits {
            pools: vec![
                QuotaPool {
                    id: "prior-member".into(),
                    name: String::new(),
                    members: vec![member.clone()],
                    limits: LimitSet::default(),
                    enabled: true,
                },
                QuotaPool {
                    id: "prior-empty".into(),
                    name: String::new(),
                    members: vec![member.clone()],
                    limits: LimitSet::default(),
                    enabled: true,
                },
                QuotaPool {
                    id: "created".into(),
                    name: String::new(),
                    members: vec![member.clone()],
                    limits: LimitSet::default(),
                    enabled: true,
                },
                QuotaPool {
                    id: "created-joined".into(),
                    name: String::new(),
                    members: vec![member.clone(), other.clone()],
                    limits: LimitSet::default(),
                    enabled: true,
                },
            ],
            ..Default::default()
        };
        let installs = vec![
            install("prior-member", true, Some(member.clone())),
            install("prior-empty", true, None),
            install("created", false, None),
            install("created-joined", false, None),
        ];
        let restored = undo_quota_install(doc, "conn-1", None, &None, &installs);
        let ids: Vec<&str> = restored.pools.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["prior-member", "prior-empty", "created-joined"]);
        assert_eq!(restored.pools[0].members, vec![member]);
        assert!(
            restored.pools[1].members.is_empty(),
            "prior empty pool kept"
        );
        assert_eq!(restored.pools[2].members, vec![other]);
    }

    #[test]
    fn probe_classification_separates_quota_from_auth_from_failure() {
        assert_eq!(classify_probe(Some(200), false), ProbeStatus::Verified);
        assert_eq!(classify_probe(Some(200), true), ProbeStatus::Failed);
        assert_eq!(classify_probe(Some(429), false), ProbeStatus::QuotaBlocked);
        assert_eq!(
            classify_probe(Some(402), false),
            ProbeStatus::PaymentRequired
        );
        assert_eq!(classify_probe(Some(401), false), ProbeStatus::AuthFailed);
        assert_eq!(classify_probe(Some(404), false), ProbeStatus::Failed);
        assert_eq!(classify_probe(None, false), ProbeStatus::Failed);
        // Only probed-ok verdicts route: verified, or 429 with the
        // credential accepted. Unprobed/skipped/402/failed/auth never do.
        assert!(ProbeStatus::Verified.routable());
        assert!(ProbeStatus::QuotaBlocked.routable());
        for status in [
            ProbeStatus::PaymentRequired,
            ProbeStatus::AuthFailed,
            ProbeStatus::Failed,
            ProbeStatus::Unprobed,
            ProbeStatus::Skipped,
        ] {
            assert!(!status.routable(), "{status:?}");
        }
    }

    #[test]
    fn scrub_removes_the_key_from_upstream_snippets() {
        let text = "bad key sk-secret-1234 supplied\nretry";
        let out = scrub(text, Some("sk-secret-1234"));
        assert!(!out.contains("sk-secret-1234"), "{out}");
        assert!(out.contains("[redacted]"));
        assert!(!out.contains('\n'));
    }

    #[test]
    fn request_caps_are_enforced_not_trusted() {
        let req = parse_request(
            br#"{"apiKey":"k","probeLimit":999,"probeTimeoutMs":999999,"probeMaxTokens":9999,
                 "quota":{"apply":false},"combo":{"create":true,"name":"free-x"}}"#,
        )
        .unwrap();
        assert_eq!(req.probe_limit, MAX_PROBE_MODELS);
        assert_eq!(req.probe_timeout_ms, MAX_PROBE_TIMEOUT_MS);
        assert_eq!(req.probe_max_tokens, MAX_PROBE_TOKENS);
        assert!(!req.apply_quota);
        assert!(req.combo_create);
        assert_eq!(req.combo_name.as_deref(), Some("free-x"));
        assert!(parse_request(br#"{"models":[]}"#).is_err());
        assert!(parse_request(br#"{"connectionId":"has space"}"#).is_err());
    }

    #[test]
    fn wrong_typed_fields_are_rejected_not_defaulted() {
        // The dangerous defaults: a string "true" dryRun must not
        // write, a string "false" probe must not probe.
        for body in [
            &br#"{"dryRun":"true"}"#[..],
            br#"{"probe":"false"}"#,
            br#"{"discover":1}"#,
            br#"{"enabled":"yes"}"#,
            br#"{"allowInternal":"true"}"#,
            br#"{"apiKey":42}"#,
            br#"{"baseUrl":true}"#,
            br#"{"probeLimit":"5"}"#,
            br#"{"probeLimit":-1}"#,
            br#"{"probeTimeoutMs":1.5}"#,
            br#"{"quota":"apply"}"#,
            br#"{"quota":{"apply":"false"}}"#,
            br#"{"combo":{"create":"true"}}"#,
            br#"{"combo":{"name":7}}"#,
            br#"{"models":"ok-model"}"#,
            br#"{"modelIds":[42]}"#,
            // A wrong-typed alias cannot hide behind a correct one.
            br#"{"dryRun":true,"dry_run":"true"}"#,
            br#"{"quota":{"apply":false},"applyQuota":"false"}"#,
        ] {
            assert!(
                parse_request(body).is_err(),
                "{} must be rejected",
                String::from_utf8_lossy(body)
            );
        }
        // Absent and explicit null stay unset; correct types parse.
        let req = parse_request(br#"{"dryRun":null,"probe":false,"apiKey":null}"#).unwrap();
        assert!(!req.dry_run && !req.probe && req.api_key.is_none());
    }
}
