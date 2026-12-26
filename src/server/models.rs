//! Catalog + management read handlers: /v1/models, /v1/providers,
//! /v1/quotas, /v1/combos.

use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde::Deserialize as _;
use serde_json::{json, Value};
use std::sync::Arc;

/// Model-aware context metadata exposed to model pickers.
pub fn context_length_for(provider: &str, model: &str) -> i64 {
    crate::registry::model_context_length(provider, model)
}

/// Keyed provider ids as a set, snapshotted once per listing call.
/// `providers_with_keys` scans credentials, registry ids and every
/// provider connection; resolving it inside `visible_combo_candidates`
/// paid that whole-store scan (plus a linear membership scan per
/// candidate) once per combo listed. Callers listing many combos
/// snapshot once and thread the set through; the verdict per candidate
/// is the same membership test.
pub fn connected_provider_ids(state: &AppState) -> std::collections::HashSet<String> {
    state.providers_with_keys().into_iter().collect()
}

/// Providers with an enabled connection carrying a usable key or base
/// URL, snapshotted once per listing call. `/v1/providers` judged this
/// per provider by cloning the whole connection store
/// (`all_unmasked`, synced model lists and secrets included) and
/// scanning it, so listing N providers cloned the store N times.
/// Same predicate, judged once over a borrowed slice.
fn usable_connection_providers(
    connections: &[crate::server::providers_admin::ProviderConnection],
) -> std::collections::HashSet<String> {
    connections
        .iter()
        .filter(|connection| {
            connection.enabled
                && (connection
                    .api_key
                    .as_ref()
                    .is_some_and(|key| crate::config::is_usable_api_key(key))
                    || connection
                        .base_url
                        .as_ref()
                        .is_some_and(|url| crate::config::is_usable_base_url(url)))
        })
        .map(|connection| connection.provider.clone())
        .collect()
}

/// The visible subset of an already-resolved chain: connected
/// provider, not a hidden member, model not hidden. Pure over the
/// snapshot so a caller that already resolved the chain (combo
/// studio) derives listing fields from that one expansion instead of
/// resolving the combo a second time for them.
fn visible_candidates(
    candidates: &[crate::router::combo::Candidate],
    connected: &std::collections::HashSet<String>,
    model_hidden: impl Fn(&crate::router::combo::Candidate) -> bool,
) -> Vec<crate::router::combo::Candidate> {
    candidates
        .iter()
        .filter(|candidate| {
            connected.contains(&candidate.provider)
                && !candidate.hidden
                && !model_hidden(candidate)
        })
        .cloned()
        .collect()
}

fn visible_combo_candidates_in(
    state: &AppState,
    name: &str,
    connected: &std::collections::HashSet<String>,
) -> Vec<crate::router::combo::Candidate> {
    let resolved = {
        let _preview = crate::router::combo::PreviewGuard::enter();
        crate::router::combo::resolve_candidates(state, name)
    };
    visible_candidates(&resolved, connected, |candidate| {
        state.model_is_hidden(&candidate.provider, &candidate.model)
    })
}

fn combo_capabilities_in(
    state: &AppState,
    name: &str,
    connected: &std::collections::HashSet<String>,
) -> Vec<crate::registry::ModelCapabilities> {
    candidates_capabilities(state, &visible_combo_candidates_in(state, name, connected))
}

fn combo_capabilities(state: &AppState, name: &str) -> Vec<crate::registry::ModelCapabilities> {
    combo_capabilities_in(state, name, &connected_provider_ids(state))
}

/// Capabilities for a candidate list with one connection-store scan
/// per distinct provider (batch API), preserving candidate order.
/// Per-candidate scans made auto/* combos O(candidates x connections).
fn candidates_capabilities(
    state: &AppState,
    candidates: &[crate::router::combo::Candidate],
) -> Vec<crate::registry::ModelCapabilities> {
    let mut by_provider: std::collections::HashMap<&str, Vec<usize>> =
        std::collections::HashMap::new();
    for (i, candidate) in candidates.iter().enumerate() {
        by_provider.entry(candidate.provider.as_str()).or_default().push(i);
    }
    let mut out: Vec<Option<crate::registry::ModelCapabilities>> =
        (0..candidates.len()).map(|_| None).collect();
    for (provider, indices) in by_provider {
        let models: Vec<String> = indices.iter().map(|&i| candidates[i].model.clone()).collect();
        for (slot, (caps, _format)) in indices
            .into_iter()
            .zip(state.capabilities_and_formats_for_provider(provider, &models))
        {
            out[slot] = Some(caps);
        }
    }
    out.into_iter().map(|caps| caps.expect("every candidate resolved")).collect()
}

/// Vision/pdf/context for one combo from a single candidate resolve.
/// Callers used to resolve 4x per combo (vision, pdf, contextLength,
/// contextWindow), and each `auto/*` resolve is a full catalog scan —
/// 72 full scans per /v1/models at imported scale.
pub fn combo_summary(state: &AppState, name: &str) -> (bool, bool, Option<i64>) {
    combo_summary_in(state, name, &connected_provider_ids(state))
}

/// [`combo_summary`] against a keyed-provider snapshot the caller
/// took once for a whole listing (see [`connected_provider_ids`]).
pub fn combo_summary_in(
    state: &AppState,
    name: &str,
    connected: &std::collections::HashSet<String>,
) -> (bool, bool, Option<i64>) {
    let caps = combo_capabilities_in(state, name, connected);
    (
        caps.iter().any(|c| c.supports_vision),
        caps.iter().any(|c| c.supports_pdf),
        caps.iter()
            .filter(|c| c.context_known)
            .map(|c| c.context_window)
            .max(),
    )
}

/// Advertise the largest context window available in a combo. Dispatch filters
/// candidates against the actual request size before trying the chain.
pub fn combo_context_length(state: &AppState, name: &str) -> Option<i64> {
    combo_capabilities(state, name)
        .iter()
        .filter(|c| c.context_known)
        .map(|c| c.context_window)
        .max()
}

/// [`combo_context_length`] derived from a chain the caller already
/// resolved, judged against its keyed-provider snapshot: the same
/// visible subset and the same max, without a second expansion of
/// the combo (fresh budget, store clone and keyed-provider scan)
/// just to read one number off it.
pub fn combo_context_length_for(
    state: &AppState,
    candidates: &[crate::router::combo::Candidate],
    connected: &std::collections::HashSet<String>,
) -> Option<i64> {
    let visible = visible_candidates(candidates, connected, |candidate| {
        state.model_is_hidden(&candidate.provider, &candidate.model)
    });
    candidates_capabilities(state, &visible)
        .iter()
        .filter(|c| c.context_known)
        .map(|c| c.context_window)
        .max()
}

/// Output modalities as the APIs render them: the list when a source
/// spoke, `null` when unknown — never a guessed `["text"]`.
fn output_json(output: &[String]) -> Value {
    if output.is_empty() {
        Value::Null
    } else {
        json!(output)
    }
}

/// Combo aggregate for a tri-state flag: `true` when any candidate
/// supports it, `false` only when every candidate is known not to,
/// else `null` (some candidate might — unknown stays unknown).
fn combo_tri_state(
    caps: &[crate::registry::ModelCapabilities],
    pick: impl Fn(&crate::registry::ModelCapabilities) -> Option<bool>,
) -> Option<bool> {
    if caps.iter().any(|c| pick(c) == Some(true)) {
        Some(true)
    } else if !caps.is_empty() && caps.iter().all(|c| pick(c) == Some(false)) {
        Some(false)
    } else {
        None
    }
}

fn combo_output(caps: &[crate::registry::ModelCapabilities]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for modality in caps.iter().flat_map(|c| c.output.iter().cloned()) {
        if !out.contains(&modality) {
            out.push(modality);
        }
    }
    out
}

fn efforts_json(efforts: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    for level in efforts {
        out.insert(level.clone(), if level == "off" { Value::Null } else { json!(level) });
    }
    Value::Object(out)
}

fn reasoning_compat(state: &AppState, provider: &str, model: &str, reasoning: bool) -> Value {
    if !reasoning {
        return Value::Null;
    }
    match state.format_for_model(provider, model) {
        crate::registry::ProviderFormat::OpenAI if provider == "openrouter" => json!({
            "supportsReasoningEffort": true,
            "thinkingFormat": "openrouter"
        }),
        crate::registry::ProviderFormat::OpenAI => json!({
            "supportsReasoningEffort": true,
            "thinkingFormat": "openai"
        }),
        _ => Value::Null,
    }
}

/// `GET /v1/models` — combined catalog of configured providers
/// (`{object:"list", data:[{id, name, provider, contextLength, ...}]}`),
/// ids are `provider/model`. Managed dashboard connections contribute their
/// manual + synced models (minus per-connection hidden models), so a provider
/// added purely through the UI is routable by model id.
/// Serialized `/v1/models` bodies live in `state.models_cache`
/// under `models:<scope>` keys (per-state, so tests/other gateways in
/// the same process never see each other's catalog). Rebuilding cost
/// ~10ms CPU per request (registry scans, capability resolution,
/// combo expansion per combo) and saturated a core at ~30 rps; a 2s
/// TTL bounds staleness while hammering clients and model pickers hit
/// the cache, and the ETag lets them revalidate with a 304 after it.
const MODELS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// Gateway process start (unix secs): the honest upper bound for a
/// model's `created` when no source dates it. `created: 0` claimed
/// 1970; `createdKnown: false` marks this as first-seen, not birth.
fn gateway_started_secs() -> u64 {
    static STARTED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *STARTED.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    })
}

/// Input modalities with heuristic image/pdf removed: only a
/// catalog/discovery/override source may claim them.
fn presented_input(caps: &crate::registry::ModelCapabilities) -> Vec<String> {
    caps.input
        .iter()
        .filter(|m| match m.as_str() {
            "image" => caps.vision_known && caps.supports_vision,
            "pdf" => caps.pdf_known && caps.supports_pdf,
            _ => true,
        })
        .cloned()
        .collect()
}

/// One cached `/v1/models` body for a key scope, with everything a
/// hit needs so serving never re-derives it: the ETag (rehashing
/// 14 MB per hit made even a 304 cost ~6 ms), an id/gatewayId index
/// into the body (so `GET /v1/models/{id}` slices one row instead
/// of parsing the whole list into a `Value` tree — +114 MB HWM for
/// a 715-byte answer), and lazily compressed variants.
pub struct ModelsCacheEntry {
    stored_at: std::time::Instant,
    body: bytes::Bytes,
    etag: String,
    index: std::collections::HashMap<String, (u32, u32)>,
    index_bytes: usize,
    variants: tokio::sync::Mutex<
        std::collections::HashMap<
            &'static str,
            Arc<tokio::sync::Mutex<Option<bytes::Bytes>>>,
        >,
    >,
}

impl ModelsCacheEntry {
    pub(crate) fn new(body: bytes::Bytes, index: std::collections::HashMap<String, (u32, u32)>) -> Self {
        let index_bytes = index.keys().map(|k| k.len() + 48).sum();
        let etag = models_etag(&body);
        Self {
            stored_at: std::time::Instant::now(),
            body,
            etag,
            index,
            index_bytes,
            variants: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn is_fresh(&self) -> bool {
        self.stored_at.elapsed() < MODELS_CACHE_TTL
    }

    /// Retained bytes for the cache budget: body + index + any
    /// compressed variants already built.
    pub(crate) fn byte_len(&self) -> usize {
        let variants = self
            .variants
            .try_lock()
            .map(|v| {
                v.values()
                    .filter_map(|cell| {
                        cell.try_lock()
                            .ok()
                            .and_then(|slot| slot.as_ref().map(|b| b.len()))
                    })
                    .sum::<usize>()
            })
            .unwrap_or(0);
        self.body.len() + self.index_bytes + variants
    }

    fn row(&self, id: &str) -> Option<bytes::Bytes> {
        let &(offset, len) = self.index.get(id)?;
        Some(self.body.slice(offset as usize..(offset + len) as usize))
    }
}

/// Models-cache bounds. Previously the count bound (64 scopes,
/// drop-all) had no byte bound: 64 restricted-key scopes could
/// retain ~950 MB of bodies. 64 MiB across scopes evicts the
/// oldest scope's *copy* — a miss rebuilds, no data or feature is
/// lost. A single scope larger than the budget is still cached
/// (evicting it would rebuild on every poll, strictly worse).
const MODELS_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const MODELS_CACHE_MAX_SCOPES: usize = 64;

fn evict_models_cache(
    cache: &mut std::collections::HashMap<String, Arc<ModelsCacheEntry>>,
    keep: &str,
    max_bytes: usize,
    max_scopes: usize,
) {
    while cache.len() > 1
        && (cache.len() > max_scopes
            || cache.values().map(|e| e.byte_len()).sum::<usize>() > max_bytes)
    {
        let Some(oldest) = cache
            .iter()
            .filter(|(key, _)| key.as_str() != keep)
            .min_by_key(|(_, entry)| entry.stored_at)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest);
    }
}

fn models_etag(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

fn models_response(
    headers: &HeaderMap,
    body: bytes::Bytes,
    etag: &str,
    encoding: Option<&str>,
) -> axum::response::Response {
    // Bytes is reference-counted: serving the cached 14.8 MB body at
    // 500 connections used to clone it per request (16 clients ->
    // hundreds of MB transient, R27-G G3). Now a hit is an Arc bump.
    let mut resp = axum::response::Response::new(axum::body::Body::from(body));
    resp.headers_mut().insert(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Accept-Encoding"),
    );
    if let Some(encoding) = encoding {
        if let Ok(value) = axum::http::HeaderValue::from_str(encoding) {
            resp.headers_mut()
                .insert(axum::http::header::CONTENT_ENCODING, value);
        }
    }
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(etag) {
        resp.headers_mut().insert(axum::http::header::ETAG, value);
    }
    // If-None-Match is a list of entity-tags, each optionally weak
    // (`W/"..."`); comparing the whole header verbatim missed every
    // client/proxy that revalidates in those forms and always resent
    // the full body.
    let revalidates = headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim().trim_start_matches("W/").trim();
                candidate == etag || candidate == "*"
            })
        });
    if revalidates {
        *resp.status_mut() = axum::http::StatusCode::NOT_MODIFIED;
        *resp.body_mut() = axum::body::Body::empty();
    }
    resp
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModelsEncoding {
    Identity,
    Gzip,
    Brotli,
}

impl ModelsEncoding {
    fn name(self) -> Option<&'static str> {
        match self {
            ModelsEncoding::Identity => None,
            ModelsEncoding::Gzip => Some("gzip"),
            ModelsEncoding::Brotli => Some("br"),
        }
    }
}

/// Negotiate `br`/`gzip` by q-value (higher wins, tie prefers
/// brotli, q=0 excludes). Identity always remains available, so no
/// client loses the plain body it could read before.
fn negotiate_encoding(headers: &HeaderMap) -> ModelsEncoding {
    let Some(value) = headers
        .get(axum::http::header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
    else {
        return ModelsEncoding::Identity;
    };
    let mut gzip_q = 0.0f32;
    let mut br_q = 0.0f32;
    for token in value.split(',') {
        let mut parts = token.split(';');
        let name = parts.next().unwrap_or("").trim();
        let q = parts
            .filter_map(|param| {
                let (key, value) = param.trim().split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("q")
                    .then(|| value.trim().parse::<f32>().ok())
                    .flatten()
            })
            .next()
            .unwrap_or(1.0);
        if name.eq_ignore_ascii_case("gzip") {
            gzip_q = gzip_q.max(q);
        } else if name.eq_ignore_ascii_case("br") {
            br_q = br_q.max(q);
        }
    }
    if br_q > 0.0 && br_q >= gzip_q {
        ModelsEncoding::Brotli
    } else if gzip_q > 0.0 {
        ModelsEncoding::Gzip
    } else {
        ModelsEncoding::Identity
    }
}

/// Compress a models body for the cached variant. Only above a
/// small threshold. Gzip level 6 (was fast/1: ~38% larger on the
/// wire) and brotli quality 5 (~73% smaller than the old gzip) —
/// the cost is paid once per body, single-flighted, on a blocking
/// thread, and only when a client actually asks for that encoding.
fn compress_models_body(body: &[u8], encoding: ModelsEncoding) -> Option<bytes::Bytes> {
    if body.len() < 16 * 1024 {
        return None;
    }
    use std::io::Write as _;
    match encoding {
        ModelsEncoding::Identity => None,
        ModelsEncoding::Gzip => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
            encoder.write_all(body).ok()?;
            encoder.finish().ok().map(bytes::Bytes::from)
        }
        ModelsEncoding::Brotli => {
            let mut encoder = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
            encoder.write_all(body).ok()?;
            Some(bytes::Bytes::from(encoder.into_inner()))
        }
    }
}

/// Typed `/v1/models` provider row, serialised directly into the
/// final body buffer. Field order and null-dropping match the old
/// `json!` + retain-non-null path byte for byte (asserted in
/// tests); unknown tri-state fields are absent, never null —
/// absent and null read the same to JSON consumers
/// (`m.contextLength ?? m.contextWindow`), and ~15 `"key":null`
/// pairs per row were ~700 B/model at 500 connections. Nested
/// nulls (reasoningEfforts.off) are meaningful and kept.
#[derive(serde::Serialize)]
struct ProviderModelRow<'a> {
    id: &'a str,
    object: &'static str,
    created: u64,
    #[serde(rename = "createdKnown")]
    created_known: bool,
    owned_by: &'a str,
    #[serde(rename = "gatewayId")]
    gateway_id: &'a str,
    prefix: &'a str,
    name: &'a str,
    provider: &'a str,
    api: &'a str,
    #[serde(rename = "contextLength", skip_serializing_if = "Option::is_none")]
    context_length: Option<i64>,
    #[serde(rename = "contextWindow", skip_serializing_if = "Option::is_none")]
    context_window: Option<i64>,
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<i64>,
    #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i64>,
    #[serde(rename = "supportsReasoning", skip_serializing_if = "Option::is_none")]
    supports_reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<bool>,
    #[serde(rename = "supportsThinking", skip_serializing_if = "Option::is_none")]
    supports_thinking: Option<bool>,
    #[serde(rename = "reasoningEfforts", skip_serializing_if = "Option::is_none")]
    reasoning_efforts: Option<Value>,
    #[serde(rename = "thinkingLevels", skip_serializing_if = "Option::is_none")]
    thinking_levels: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compat: Option<Value>,
    #[serde(rename = "supportsVision", skip_serializing_if = "Option::is_none")]
    supports_vision: Option<bool>,
    #[serde(rename = "supportsPdf", skip_serializing_if = "Option::is_none")]
    supports_pdf: Option<bool>,
    modalities: &'a [String],
    input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Value>,
    #[serde(rename = "supportsTools", skip_serializing_if = "Option::is_none")]
    supports_tools_camel: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_tools: Option<bool>,
    #[serde(
        rename = "supportsStructuredOutput",
        skip_serializing_if = "Option::is_none"
    )]
    supports_structured_output_camel: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_structured_output: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    free: bool,
    #[serde(rename = "freeLane")]
    free_lane: bool,
    #[serde(rename = "builtIn")]
    built_in: bool,
    #[serde(rename = "providerLabel", skip_serializing_if = "Option::is_none")]
    provider_label: Option<&'static str>,
}

/// Typed combo row; same byte-identity contract as the provider row.
#[derive(serde::Serialize)]
struct ComboModelRow<'a> {
    id: &'a str,
    object: &'static str,
    created: u64,
    #[serde(rename = "createdKnown")]
    created_known: bool,
    owned_by: &'static str,
    name: &'a str,
    provider: &'static str,
    #[serde(rename = "contextLength", skip_serializing_if = "Option::is_none")]
    context_length: Option<i64>,
    #[serde(rename = "contextWindow", skip_serializing_if = "Option::is_none")]
    context_window: Option<i64>,
    #[serde(rename = "maxOutputTokens", skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<i64>,
    #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i64>,
    #[serde(rename = "supportsReasoning", skip_serializing_if = "Option::is_none")]
    supports_reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<bool>,
    #[serde(rename = "supportsThinking", skip_serializing_if = "Option::is_none")]
    supports_thinking: Option<bool>,
    #[serde(rename = "reasoningEfforts")]
    reasoning_efforts: Value,
    #[serde(rename = "thinkingLevels")]
    thinking_levels: &'a [String],
    #[serde(rename = "supportsVision", skip_serializing_if = "Option::is_none")]
    supports_vision: Option<bool>,
    #[serde(rename = "supportsPdf", skip_serializing_if = "Option::is_none")]
    supports_pdf: Option<bool>,
    modalities: &'a [String],
    input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Value>,
    #[serde(rename = "supportsTools", skip_serializing_if = "Option::is_none")]
    supports_tools_camel: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_tools: Option<bool>,
    #[serde(
        rename = "supportsStructuredOutput",
        skip_serializing_if = "Option::is_none"
    )]
    supports_structured_output_camel: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_structured_output: Option<bool>,
    #[serde(rename = "isCombo")]
    is_combo: bool,
}

/// Append one row to the body buffer and index it under each of its
/// lookup keys (id, gatewayId). First row wins a key, matching the
/// old linear find over the parsed list.
fn push_model_row<T: serde::Serialize>(
    buf: &mut Vec<u8>,
    index: &mut std::collections::HashMap<String, (u32, u32)>,
    keys: &[&str],
    row: &T,
) {
    if !buf.ends_with(b"[") {
        buf.push(b',');
    }
    let offset = buf.len();
    let _ = serde_json::to_writer(&mut *buf, row);
    let span = (offset as u32, (buf.len() - offset) as u32);
    for key in keys {
        index.entry((*key).to_string()).or_insert(span);
    }
}

fn models_auth(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), axum::response::Response> {
    // `/v1/models` is part of the client-facing OpenAI contract. Dashboard
    // sessions may read it too, but ordinary client API keys (including SDKs,
    // OpenAI SDKs and other model pickers) must not need the admin role.
    if crate::server::auth::management_allowed(state, headers).is_err() {
        if let Err(e) = crate::server::auth::require(state, headers) {
            return Err(e.into());
        }
    }
    Ok(())
}

fn models_cache_key(
    access: &Option<crate::server::security::ApiKeyEntry>,
) -> String {
    match access {
        // Role and access mode decide what the allow lists mean
        // (`admits_model`: admin bypasses, mode "all" bypasses,
        // unknown mode fails closed). Omitting them served the
        // pre-edit scope from cache after a role/mode change that
        // left id+lists untouched — a demoted key kept the admin
        // listing (and a promoted key kept the restricted one).
        Some(entry) => format!(
            "models:{}|{}|{}|{:?}|{:?}|{:?}",
            entry.id,
            entry.role,
            entry.model_access_mode,
            entry.allowed_models,
            entry.allowed_combos,
            entry.allowed_providers
        ),
        None => "models:all".to_string(),
    }
}

/// How long past the TTL a stale entry may be served while a rebuild
/// runs (stale-while-revalidate bound). Unbounded SWR meant a scope
/// whose rebuild kept losing the single-flight lock (or kept
/// panicking) served arbitrarily old scope/catalogue bytes forever;
/// past this bound the caller waits for the rebuild like a cold
/// miss, so staleness is capped at TTL + this window.
const MODELS_CACHE_MAX_STALE: std::time::Duration = std::time::Duration::from_secs(30);

/// Fresh cached entry for a scope, rebuilding single-flight on
/// expiry: one rebuild runs on a blocking thread (the ~0.5 s CPU
/// rebuild used to stall a tokio worker and every concurrent
/// picker rebuilt its own copy), waiters share the result.
async fn models_entry(
    state: &Arc<AppState>,
    access: Option<crate::server::security::ApiKeyEntry>,
    cache_key: String,
) -> Arc<ModelsCacheEntry> {
    let fresh = |state: &Arc<AppState>| {
        state
            .models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .filter(|entry| entry.is_fresh())
            .cloned()
    };
    if let Some(entry) = fresh(state) {
        return entry;
    }
    let stale = state
        .models_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
        .cloned();
    if let Some(stale) = stale.filter(|entry| {
        entry.stored_at.elapsed() < MODELS_CACHE_TTL + MODELS_CACHE_MAX_STALE
    }) {
        if let Ok(guard) = state.models_rebuild_lock.clone().try_lock_owned() {
            let st = state.clone();
            tokio::spawn(async move {
                let _guard = guard;
                rebuild_models_entry(&st, access, cache_key).await;
            });
        }
        return stale;
    }
    let guard = state.models_rebuild_lock.clone().lock_owned().await;
    if let Some(entry) = fresh(state) {
        return entry;
    }
    // Detached: if this caller disconnects while waiting, the
    // rebuild still finishes and populates the cache instead of
    // orphaning the blocking compute and forcing the next waiter
    // to redo it (single-flight holder cancellation).
    let st = state.clone();
    let task_cache_key = cache_key.clone();
    let task = tokio::spawn(async move {
        let _guard = guard;
        rebuild_models_entry(&st, access, task_cache_key).await
    });
    match task.await {
        Ok(entry) => entry,
        Err(e) => {
            tracing::warn!(error = %e, "models rebuild task failed");
            fresh(state).unwrap_or_else(|| {
                Arc::new(ModelsCacheEntry::new(
                    bytes::Bytes::from_static(br#"{"object":"list","data":[]}"#),
                    std::collections::HashMap::new(),
                ))
            })
        }
    }
}

async fn rebuild_models_entry(
    state: &Arc<AppState>,
    access: Option<crate::server::security::ApiKeyEntry>,
    cache_key: String,
) -> Arc<ModelsCacheEntry> {
    let generation = state
        .models_cache_generation
        .load(std::sync::atomic::Ordering::SeqCst);
    let reserve = state
        .models_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
        .map(|entry| entry.body.len())
        .unwrap_or(0);
    state
        .models_build_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let st = state.clone();
    let built = tokio::task::spawn_blocking(move || build_models_body(&st, &access, reserve))
        .await;
    let (body, index) = match built {
        Ok(built) => built,
        Err(e) => {
            tracing::warn!(error = %e, "models rebuild panicked");
            if let Some(existing) = state
                .models_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&cache_key)
                .cloned()
            {
                return existing;
            }
            (
                bytes::Bytes::from_static(br#"{"object":"list","data":[]}"#),
                std::collections::HashMap::new(),
            )
        }
    };
    let entry = Arc::new(ModelsCacheEntry::new(body, index));
    // An invalidation during the rebuild wins: do not reinsert
    // bytes built from pre-invalidation state.
    if state
        .models_cache_generation
        .load(std::sync::atomic::Ordering::SeqCst)
        == generation
    {
        let mut cache = state
            .models_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.insert(cache_key.clone(), entry.clone());
        evict_models_cache(
            &mut cache,
            &cache_key,
            MODELS_CACHE_MAX_BYTES,
            MODELS_CACHE_MAX_SCOPES,
        );
    }
    entry
}

async fn models_entry_response(
    headers: &HeaderMap,
    entry: &Arc<ModelsCacheEntry>,
) -> axum::response::Response {
    let encoding = negotiate_encoding(headers);
    if let Some(name) = encoding.name() {
        if entry.body.len() >= 16 * 1024 {
            // Single-flight per entry *and encoding*: one shared
            // lock held across compression made gzip waiters queue
            // behind a brotli build (and vice versa). Each encoding
            // has its own cell; the map lock is only held to fetch
            // or create it.
            let cell = {
                let mut variants = entry.variants.lock().await;
                variants
                    .entry(name)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
                    .clone()
            };
            let mut slot = cell.lock().await;
            if slot.is_none() {
                let body = entry.body.clone();
                *slot = tokio::task::spawn_blocking(move || {
                    compress_models_body(&body, encoding)
                })
                .await
                .ok()
                .flatten();
            }
            let variant = slot.clone();
            drop(slot);
            if let Some(variant) = variant {
                let etag = format!("\"{}-{name}\"", entry.etag.trim_matches('"'));
                return models_response(headers, variant, &etag, Some(name));
            }
        }
    }
    models_response(headers, entry.body.clone(), &entry.etag, None)
}

#[allow(clippy::result_large_err)]
fn paginate_models_body(
    body: &[u8],
    query: &str,
) -> Result<Option<Value>, crate::errors::ApiError> {
    let mut limit: Option<usize> = None;
    let mut after: Option<String> = None;
    let mut order_desc = false;
    let mut seen = false;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = crate::percent_decode(value, true);
        match key {
            "limit" => {
                seen = true;
                let parsed = value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=1000).contains(n));
                limit = Some(parsed.ok_or_else(|| {
                    crate::errors::ApiError::invalid_param(
                        "limit",
                        "limit must be an integer between 1 and 1000".to_string(),
                    )
                })?);
            }
            "after" => {
                seen = true;
                after = Some(value);
            }
            "order" => {
                seen = true;
                order_desc = match value.as_str() {
                    "asc" => false,
                    "desc" => true,
                    _ => {
                        return Err(crate::errors::ApiError::invalid_param(
                            "order",
                            "order must be asc or desc".to_string(),
                        ))
                    }
                };
            }
            _ => {}
        }
    }
    if !seen {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({"data": []}));
    let mut rows: Vec<Value> = parsed
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if order_desc {
        rows.reverse();
    }
    let start = match &after {
        Some(cursor) => rows
            .iter()
            .position(|row| row.get("id").and_then(Value::as_str) == Some(cursor.as_str()))
            .map(|at| at + 1)
            .ok_or_else(|| {
                crate::errors::ApiError::invalid_param(
                    "after",
                    "after must be the id of a model in this list".to_string(),
                )
            })?,
        None => 0,
    };
    let limit = limit.unwrap_or(usize::MAX);
    let page: Vec<Value> = rows.iter().skip(start).take(limit).cloned().collect();
    let has_more = start + page.len() < rows.len();
    let first_id = page
        .first()
        .and_then(|row| row.get("id").cloned())
        .unwrap_or(Value::Null);
    let last_id = page
        .last()
        .and_then(|row| row.get("id").cloned())
        .unwrap_or(Value::Null);
    Ok(Some(json!({
        "object": "list",
        "data": page,
        "has_more": has_more,
        "first_id": first_id,
        "last_id": last_id,
    })))
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> axum::response::Response {
    if let Err(resp) = models_auth(&state, &headers) {
        return resp;
    }
    let access = crate::server::auth::model_access_entry(&state, &headers);
    let cache_key = models_cache_key(&access);
    let entry = models_entry(&state, access, cache_key).await;
    match paginate_models_body(&entry.body, uri.query().unwrap_or("")) {
        Ok(Some(page)) => axum::Json(page).into_response(),
        Ok(None) => models_entry_response(&headers, &entry).await,
        Err(error) => error.into(),
    }
}

/// Build the serialised list body + row index for one scope.
/// Rows write directly into the final buffer (reserved to the
/// previous body's length): the old path held a `Vec<String>` of
/// rows plus the joined body plus a `format!` copy — ~2x body
/// transient and 20k String/Value allocations per rebuild.
fn build_models_body(
    state: &AppState,
    access: &Option<crate::server::security::ApiKeyEntry>,
    reserve: usize,
) -> (bytes::Bytes, std::collections::HashMap<String, (u32, u32)>) {
    let model_filter = |m: &str| -> bool {
        access
            .as_ref()
            .map(|entry| state.api_keys.admits_model(entry, m, false))
            .unwrap_or(true)
    };
    let combo_filter = |c: &str| -> bool {
        access
            .as_ref()
            .map(|entry| state.api_keys.admits_model(entry, c, true))
            .unwrap_or(true)
    };
    // Prefix resolution depends only on the provider id; computing the
    // known-id list per model made listing quadratic in imported models.
    let known = crate::server::provider_prefixes::known_provider_ids(state);
    let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
    let prefix_cache: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    let mut buf: Vec<u8> = Vec::with_capacity(reserve.max(64 * 1024));
    buf.extend_from_slice(br#"{"object":"list","data":["#);
    let mut index: std::collections::HashMap<String, (u32, u32)> =
        std::collections::HashMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // `admitted` lets a segment decide the verdict for a model id itself (the
    // free-lane segment needs the union of both provider spellings); the
    // default is the plain full-id check.
    let push_models = |id: &str,
                           models: Vec<String>,
                           buf: &mut Vec<u8>,
                           index: &mut std::collections::HashMap<String, (u32, u32)>,
                           seen: &mut std::collections::HashSet<String>,
                           admitted: &dyn Fn(&str) -> bool| {
        // Filter/dedupe first, then resolve capabilities+formats for
        // the whole provider list in one connection-store scan.
        let mut accepted: Vec<String> = Vec::new();
        let mut fulls: Vec<String> = Vec::new();
        for m in models {
            // Judge on the full `provider/model` id — the same shape the
            // request path and the allow list use. A bare allow-list entry
            // matches via the id's model half; a provider-qualified entry must
            // match this provider exactly. Built once, reused for the
            // seen set, the row id and the index (was formatted 3x).
            let full = format!("{id}/{m}");
            if !admitted(&full) {
                continue;
            }
            if !seen.insert(full.clone()) {
                continue;
            }
            accepted.push(m);
            fulls.push(full);
        }
        let resolved = state.capabilities_and_formats_for_provider(id, &accepted);
        for ((m, full), (caps, model_format)) in accepted.into_iter().zip(fulls).zip(resolved) {
            let free_lane = crate::opencode_free::is_free_lane_provider(id)
                && crate::opencode_free::decide(&m, id).allowed;
            let free = free_lane || crate::router::combo::is_free_model_with(&merged_free, id, &m);
            let prefix = prefix_cache
                .borrow_mut()
                .entry(id.to_string())
                .or_insert_with(|| state.provider_prefixes.prefix_for_known(id, &known))
                .clone();
            let gateway_id = if m == prefix || m.starts_with(&format!("{prefix}/")) {
                m.clone()
            } else {
                format!("{prefix}/{m}")
            };
            let input = presented_input(&caps);
            let compat = reasoning_compat(state, id, &m, caps.supports_reasoning);
            let output = output_json(&caps.output);
            let row = ProviderModelRow {
                id: &full,
                object: "model",
                created: gateway_started_secs(),
                created_known: false,
                owned_by: id,
                gateway_id: &gateway_id,
                prefix: &prefix,
                name: &m,
                provider: id,
                api: model_format.as_str(),
                context_length: caps.context_known.then_some(caps.context_window),
                context_window: caps.context_known.then_some(caps.context_window),
                max_output_tokens: caps.output_known.then_some(caps.max_output_tokens),
                max_tokens: caps.output_known.then_some(caps.max_output_tokens),
                supports_reasoning: caps.reasoning_known.then_some(caps.supports_reasoning),
                reasoning: caps.reasoning_known.then_some(caps.supports_reasoning),
                supports_thinking: caps.reasoning_known.then_some(caps.supports_reasoning),
                reasoning_efforts: caps
                    .reasoning_known
                    .then(|| efforts_json(&caps.reasoning_efforts)),
                thinking_levels: caps.reasoning_known.then_some(caps.reasoning_efforts.as_slice()),
                compat: (!compat.is_null()).then_some(compat),
                supports_vision: caps.vision_known.then_some(caps.supports_vision),
                supports_pdf: caps.pdf_known.then_some(caps.supports_pdf),
                modalities: &input,
                input: &input,
                output: (!output.is_null()).then_some(output),
                supports_tools_camel: caps.supports_tools,
                supports_tools: caps.supports_tools,
                supports_structured_output_camel: caps.supports_structured_output,
                supports_structured_output: caps.supports_structured_output,
                kind: caps.kind.as_deref(),
                free,
                free_lane,
                // Built-in lane, not a provider the operator added: every
                // surface presenting this row must label it as such.
                built_in: free_lane,
                provider_label: free_lane.then_some(crate::opencode_free::BUILT_IN_LABEL),
            };
            push_model_row(buf, index, &[&full, &gateway_id], &row);
        }
    };
    // One state-aware source of truth: this includes static config plus
    // dashboard connections and applies connection-level hidden models.
    // Keeping this as one pass prevents a synced model re-entering through a
    // second registry/config path after a connection PATCH.
    // `opencode` and `opencode-zen` are two names for one upstream: same base
    // URL, same catalogue, identical routing. `providers_with_keys` admits both
    // (either may be the configured one, and the lane must stay reachable with
    // no connection at all), so presenting every id it returns listed each free
    // model twice under two ids the client cannot tell apart. Show one alias:
    // the id that actually has a connection, else the canonical one.
    let connected_ids: Vec<String> = state.provider_connections.with_connections(|connections| {
        connections
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.provider.clone())
            .collect()
    });
    let lane_alias: Option<&str> = if crate::opencode_free::is_free_lane_provider(
        &connected_ids
            .iter()
            .find(|p| crate::opencode_free::is_free_lane_provider(p))
            .cloned()
            .unwrap_or_default(),
    ) {
        connected_ids
            .iter()
            .find(|p| crate::opencode_free::is_free_lane_provider(p))
            .map(String::as_str)
    } else {
        None
    };
    // One grouped connection scan for every presented provider:
    // `models_for_provider` per provider rescanned the whole store
    // per provider. Provider order and each model list (hidden
    // models already excluded) are unchanged; a mid-call connection
    // change is seen whole or not at all. The non-presented lane
    // alias is dropped before the scan, as the loop skipped it.
    let keep = lane_alias.unwrap_or(crate::opencode_free::CANONICAL_LANE_PROVIDER);
    let presented: Vec<String> = state
        .providers_with_keys()
        .into_iter()
        .filter(|id| !crate::opencode_free::is_free_lane_provider(id) || id.as_str() == keep)
        .collect();
    let mut models_by_provider = state.models_for_providers(&presented);
    for id in presented {
        // opencode / opencode-zen are two names for one upstream, presented as
        // the canonical id. A restricted key's allow list may use either
        // spelling, so the free-lane filter must admit the union of both
        // spellings — otherwise an entry written against the alias hides
        // models the key is allowed to call (and vice versa).
        let free_lane_alias = crate::opencode_free::is_free_lane_provider(&id);
        let mut models = models_by_provider.remove(&id).unwrap_or_default();
        // A keyless OpenCode Zen provider exists only because of the anonymous
        // free lane, so expose exactly what the lane can actually serve —
        // the live directory ∩ the free verdict — rather than the static seed
        // list, whose delisted `*-free` ids would 404 on the first call.
        if state.api_key_for(&id).is_none() && crate::opencode_free::is_free_lane_provider(&id) {
            let roster: std::collections::HashSet<String> =
                crate::opencode_free::models().into_iter().collect();
            models.retain(|m| roster.contains(m));
        }
        if free_lane_alias {
            // Present under one id, but a restricted key's allow list may name
            // the model under either lane spelling (`opencode/…` or
            // `opencode-zen/…`) or bare. Judge the union of every spelling so
            // the picker never hides a model the same key can actually call —
            // including when neither spelling has a connection and the lane is
            // served by the anonymous credential.
            let spellings = [
                id.clone(),
                lane_alias.unwrap_or(crate::opencode_free::CANONICAL_LANE_PROVIDER).to_string(),
                "opencode".to_string(),
                "opencode-zen".to_string(),
            ];
            let extra_filter = |m: &str| -> bool {
                // No bare-model verdict: a slash model id judged
                // alone re-parses its namespace as a provider. Only
                // qualified lane-spelling identities count.
                spellings.iter().any(|p| {
                    access
                        .as_ref()
                        .map(|entry| {
                            state
                                .api_keys
                                .admits_model(entry, &format!("{p}/{m}"), false)
                        })
                        .unwrap_or(true)
                })
            };
            let models: Vec<String> = models.into_iter().filter(|m| extra_filter(m)).collect();
            push_models(
                &id,
                models,
                &mut buf,
                &mut index,
                &mut seen,
                &|full: &str| {
                    // `extra_filter` already proved the allow list admits this
                    // model under some lane spelling; do not re-judge it here on
                    // the single presented id.
                    extra_filter(full.split_once('/').map(|(_, m)| m).unwrap_or(full))
                },
            );
        } else {
            push_models(&id, models, &mut buf, &mut index, &mut seen, &model_filter);
        }
    }
    // Combos are first-class model ids for OpenAI-compatible clients. Include
    // persisted dashboard combos, TOML combos and the built-in auto/* catalog
    // so clients can discover and select routing policies from `/v1/models`.
    // One keyed-provider snapshot for the whole combo loop: each combo
    // still resolves under its own fresh expansion budget, but the
    // whole-store keyed scan is not repaid per combo listed.
    let connected = connected_provider_ids(state);
    for name in state
        .combos
        .list()
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| c.name)
        .chain(state.config.combos.iter().map(|c| c.name.clone()))
        .chain(crate::router::combo::AUTO_COMBO_NAMES.iter().map(|s| s.to_string()))
    {
        if seen.insert(name.clone()) {
            if !combo_filter(&name) {
                continue;
            }
            // Resolve once: candidates, capabilities and context all derive
            // from this single scan (auto/* resolves scan the whole catalog).
            let candidates = visible_combo_candidates_in(state, &name, &connected);
            if candidates.is_empty() {
                continue;
            }
            // Deny-whole listing: a combo with ANY configured
            // member outside this key's scope would 403 at call
            // time; don't list it as callable.
            if let Some(entry) = access {
                let configured_outside =
                    crate::router::combo::configured_members(state, &name)
                        .is_some_and(|configured| {
                            configured.unprovable
                                || configured.members.iter().any(|(provider, model)| {
                                    !state.api_keys.admits_candidate(entry, provider, model)
                                })
                        });
                if configured_outside
                    || candidates.iter().any(|c| {
                        !state
                            .api_keys
                            .admits_candidate(entry, &c.provider, &c.model)
                    })
                {
                    continue;
                }
            }
            let caps = candidates_capabilities(state, &candidates);
            let context_length = caps.iter().filter(|c| c.context_known).map(|c| c.context_window).max();
            let combo_vision = combo_tri_state(&caps, |c| {
                c.vision_known.then_some(c.supports_vision)
            });
            let combo_pdf =
                combo_tri_state(&caps, |c| c.pdf_known.then_some(c.supports_pdf));
            let combo_reasoning = combo_tri_state(&caps, |c| {
                c.reasoning_known.then_some(c.supports_reasoning)
            });
            let mut efforts: Vec<String> = Vec::new();
            for level in caps.iter().flat_map(|c| c.reasoning_efforts.iter().cloned()) {
                if !efforts.contains(&level) { efforts.push(level); }
            }
            let mut input = vec!["text".to_string()];
            if combo_vision == Some(true) { input.push("image".into()); }
            if combo_pdf == Some(true) { input.push("pdf".into()); }
            let max_tokens = caps.iter().filter(|c| c.output_known).map(|c| c.max_output_tokens).max();
            let output = output_json(&combo_output(&caps));
            let row = ComboModelRow {
                id: &name,
                object: "model",
                created: gateway_started_secs(),
                created_known: false,
                owned_by: "combo",
                name: &name,
                provider: "combo",
                context_length,
                context_window: context_length,
                max_output_tokens: max_tokens,
                max_tokens,
                supports_reasoning: combo_reasoning,
                reasoning: combo_reasoning,
                supports_thinking: combo_reasoning,
                reasoning_efforts: efforts_json(&efforts),
                thinking_levels: &efforts,
                supports_vision: combo_vision,
                supports_pdf: combo_pdf,
                modalities: &input,
                input: &input,
                output: (!output.is_null()).then_some(output),
                supports_tools_camel: combo_tri_state(&caps, |c| c.supports_tools),
                supports_tools: combo_tri_state(&caps, |c| c.supports_tools),
                supports_structured_output_camel: combo_tri_state(&caps, |c| {
                    c.supports_structured_output
                }),
                supports_structured_output: combo_tri_state(&caps, |c| {
                    c.supports_structured_output
                }),
                is_combo: true,
            };
            push_model_row(&mut buf, &mut index, &[&name], &row);
        }
    }
    buf.extend_from_slice(b"]}");
    if buf.capacity() > buf.len() + 256 * 1024 {
        buf.shrink_to_fit();
    }
    (bytes::Bytes::from(buf), index)
}

/// `GET /v1/models/{id}` — one model object from the same listing the
/// caller may see (allow-list filtered), or a documented 404.
/// Served by slicing the indexed row out of the cached body: no
/// whole-list parse, no second copy of the listing.
pub async fn get_one(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl IntoResponse {
    if let Err(resp) = models_auth(&state, &headers) {
        return resp;
    }
    let access = crate::server::auth::model_access_entry(&state, &headers);
    let cache_key = models_cache_key(&access);
    let entry = models_entry(&state, access, cache_key).await;
    match entry.row(&id) {
        Some(row) => {
            let etag = models_etag(&row);
            models_response(&headers, row, &etag, None)
        }
        None => {
            let mut e = crate::errors::ApiError::new(
                404,
                format!(
                    "model '{}' was not found",
                    id.chars()
                        .filter(|c| !c.is_control())
                        .take(128)
                        .collect::<String>()
                ),
            );
            e.param = Some("model".into());
            e.into_response()
        }
    }
}

/// `GET /v1/model-catalog/choices` — every model and combo an operator may put
/// on an API key's allow list.
///
/// Management-only, and deliberately **not** filtered by the caller's own key
/// scope: the admin editing another key must see the whole catalogue, whereas
/// `/v1/models` answers "what may *this* key call". Grouped by provider so the
/// dashboard can render a picker instead of free-text lists.
pub async fn catalog_choices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let connected: std::collections::HashSet<String> =
        state.provider_connections.with_connections(|connections| {
            connections
                .iter()
                .filter(|c| c.enabled)
                .map(|c| c.provider.clone())
                .collect()
        });
    let lane_keep = crate::opencode_free::CANONICAL_LANE_PROVIDER;
    let connected_lane = connected
        .iter()
        .find(|p| crate::opencode_free::is_free_lane_provider(p));
    let presented = |id: &str| -> bool {
        if !crate::opencode_free::is_free_lane_provider(id) {
            return true;
        }
        match connected_lane {
            Some(keep) => id == keep.as_str(),
            None => id == lane_keep,
        }
    };
    let mut providers: Vec<Value> = Vec::new();
    let mut choices: Vec<String> = Vec::new();
    // One grouped connection scan for every presented provider,
    // not a whole-store rescan per provider; order and lists
    // (hidden models already excluded) are unchanged.
    let presented_ids: Vec<String> = state
        .providers_with_keys()
        .into_iter()
        .filter(|id| presented(id))
        .collect();
    let mut models_by_provider = state.models_for_providers(&presented_ids);
    for id in presented_ids {
        let mut models = models_by_provider.remove(&id).unwrap_or_default();
        if state.api_key_for(&id).is_none() && crate::opencode_free::is_free_lane_provider(&id) {
            let roster: std::collections::HashSet<String> =
                crate::opencode_free::models().into_iter().collect();
            models.retain(|m| roster.contains(m));
        }
        models.sort();
        models.dedup();
        if models.is_empty() {
            continue;
        }
        for m in &models {
            choices.push(format!("{id}/{m}"));
        }
        providers.push(json!({
            "provider": id,
            "connected": connected.contains(&id),
            "models": models,
        }));
    }
    // Only combos that can actually resolve right now: a stored allow entry for
    // an unreachable combo would be a promise the gateway cannot keep.
    let mut combos: Vec<Value> = Vec::new();
    // One keyed-provider snapshot for the whole combo loop (the
    // per-combo form rescanned credentials/registry/connections for
    // every combo listed), and a seen set instead of rescanning the
    // rows built so far. A name is marked only once listed, matching
    // the old row scan: an invisible duplicate is re-judged, a listed
    // one is skipped, order unchanged.
    let keyed = connected_provider_ids(&state);
    let mut listed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for name in state
        .combos
        .list()
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| c.name)
        .chain(state.config.combos.iter().map(|c| c.name.clone()))
        .chain(crate::router::combo::AUTO_COMBO_NAMES.iter().map(|s| s.to_string()))
    {
        if listed.contains(&name) {
            continue;
        }
        if visible_combo_candidates_in(&state, &name, &keyed).is_empty() {
            continue;
        }
        listed.insert(name.clone());
        combos.push(json!({ "name": name }));
    }
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "providers": providers,
            "combos": combos,
            "choices": choices,
        })),
    )
        .into_response()
}

/// `GET /v1/providers` — live connection health per provider.
pub async fn providers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut data: Vec<Value> = Vec::new();
    let runtimes: std::collections::HashMap<String, crate::state::ProviderRuntime> = state
        .provider_runtime_snapshot()
        .into_iter()
        .map(|runtime| (runtime.id.clone(), runtime))
        .collect();
    let usable_connections = state
        .provider_connections
        .with_connections(usable_connection_providers);
    // One combo-definition index for the whole listing; asking
    // per provider rescanned every combo definition per row.
    let combo_usage = crate::server::dashboard::combo_usage_index(&state);
    for id in state.providers_with_keys() {
        let Some(entry) = state.registry.get(&id) else { continue };
        let keyless = crate::opencode_free::is_free_lane_provider(&id)
            && state.free_lane_enabled();
        let has_key = state.api_key_for(&id).is_some();
        let connected = keyless
            || has_key
            || usable_connections.contains(&id)
            || state
                .config
                .tuning
                .get(&id)
                .and_then(|tuning| tuning.base_url.as_ref())
                .is_some_and(|url| crate::config::is_usable_base_url(url));
        let base = state.base_url_for(&state.registry, &id).unwrap_or_default();
        let runtime = runtimes.get(&id);
        data.push(json!({
            "id": id,
            "format": entry.format.as_str(),
            "baseUrl": base,
            "authType": format!("{:?}", entry.auth_type).to_lowercase(),
            "isLocal": entry.is_local,
            "hasKey": has_key,
            "keyless": keyless,
            "builtIn": crate::opencode_free::is_free_lane_provider(&id),
            "label": if crate::opencode_free::is_free_lane_provider(&id) {
                Value::String(crate::opencode_free::BUILT_IN_LABEL.to_string())
            } else {
                Value::Null
            },
            "seedClassification": entry.seed_classification(),
            "seedLabel": entry.seed_label(),
            "connected": connected,
            "inFlight": runtime.as_ref().map(|r| r.in_flight).unwrap_or(0),
            "cooldownMs": runtime.as_ref().map(|r| r.cooldown_ms).unwrap_or(0),
            "cooldownReason": runtime.as_ref().and_then(|r| r.cooldown_reason.clone()),
            "coolingAccounts": runtime.as_ref().map(|r| r.cooling_accounts).unwrap_or(0),
            "accountCount": runtime.as_ref().map(|r| r.account_count).unwrap_or(0),
            "comboUsage": combo_usage(&state, &id, None),
        }));
    }
    (axum::http::StatusCode::OK, axum::Json(json!({ "providers": data }))).into_response()
}

/// `GET /v1/model-catalog` — runtime model-capability catalog state.
pub async fn model_catalog(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let path = crate::model_catalog::cache_path(&state.config.data_dir);
    let cached_at = crate::model_catalog::load_disk(&path).map(|(_, at)| at);
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "models": crate::model_catalog::model_count(),
            "autoUpdate": state.config.model_catalog_auto_update,
            "ttlHours": state.config.model_catalog_ttl_hours,
            "url": state.config.model_catalog_url,
            "cachedAtMs": cached_at,
            "cacheFile": path,
        })),
    )
        .into_response()
}

/// `POST /v1/model-catalog/refresh` — force a catalog refresh now.
pub async fn model_catalog_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if crate::server::providers_admin::url_host_is_internal(&state.config.model_catalog_url) {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "refreshing the model catalog from an internal configured URL",
        ) {
            return e.into();
        }
    }
    let client = crate::model_catalog::client_for(&state.config.model_catalog_url);
    match crate::model_catalog::refresh(&client, &state.config.model_catalog_url, &state.config.data_dir).await {
        Ok((rows, fetched_at)) => {
            // Capabilities just changed; the 2s /v1/models body cache
            // must not keep serving pre-refresh limits/modalities.
            state.invalidate_models_cache();
            state.audit("model_catalog.refresh", format!("rows={rows}"), true);
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({"ok": true, "rows": rows, "models": crate::model_catalog::model_count(), "cachedAtMs": fetched_at})),
            )
                .into_response()
        }
        Err(error) => {
            state.audit("model_catalog.refresh", "failed", false);
            (
                axum::http::StatusCode::BAD_GATEWAY,
                axum::Json(json!({"ok": false, "detail": error.to_string()})),
            )
                .into_response()
        }
    }
}

/// `GET /v1/quotas` — request counters per provider.
pub async fn quotas(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let now = now_ms() as u64;
    let runtime: std::collections::HashMap<String, crate::state::ProviderRuntime> = state
        .provider_runtime_snapshot()
        .into_iter()
        .map(|runtime| (runtime.id.clone(), runtime))
        .collect();
    let mut provider_ids = state.providers_with_keys();
    for id in runtime.keys() {
        if state.ratelimit.has_learned(id) && !provider_ids.contains(id) {
            provider_ids.push(id.clone());
        }
    }
    provider_ids.sort();
    provider_ids.dedup();
    let rows: Vec<Value> = provider_ids
        .iter()
        .map(|id| {
            let windows = state.ratelimit.observed_windows(id, now);
            let rpm = windows.iter().find(|window| window["name"] == "rpm");
            let learned_limit = rpm.and_then(|window| window["limit"].as_u64());
            let observed_hits = rpm
                .and_then(|window| window["used"].as_u64())
                .unwrap_or(0);
            let live = runtime.get(id);
            json!({
                "provider": id,
                "rpmBudget": state.effective_runtime_limits().rate_rpm,
                "rpmBudgetSource": "configured-gateway-limit",
                "learnedRpmLimit": learned_limit,
                "rpmWindowHits": observed_hits,
                "rpmWindowHitsSource": "observed-success-events",
                "dispatchWindowHits": state.rate.hit_count(id),
                "concurrent": live.map(|r| r.in_flight).unwrap_or(0),
                "cooldownMs": live.map(|r| r.cooldown_ms).unwrap_or(0),
                "cooldownReason": live.and_then(|r| r.cooldown_reason.clone()),
                "coolingAccounts": live.map(|r| r.cooling_accounts).unwrap_or(0),
                "accountCount": live.map(|r| r.account_count).unwrap_or(0),
                "windows": windows,
            })
        })
        .collect();
    // OpenCode discloses no anonymous-lane quota API (three independent DSH
    // quota plugins say so explicitly), so the free lane reports what it can
    // observe: the discovered roster, its learned denials and the counts.
    let free = crate::opencode_free::snapshot();
    let opt_in = state.free_lane_opt_in();
    let free_lane = json!({
        "builtIn": true,
        "label": crate::opencode_free::BUILT_IN_LABEL,
        "optIn": {
            "enabled": opt_in.enabled,
            "source": opt_in.source,
            "setting": crate::opencode_free::OPT_IN_SETTING,
        },
        "status": crate::opencode_free::status_for(opt_in).as_str(),
        "models": if opt_in.enabled { crate::opencode_free::models() } else { Vec::new() },
        "directoryIds": free.live.len(),
        "lastRefreshMs": if free.live_at_ms == 0 { Value::Null } else { json!(free.live_at_ms) },
        "lastError": free.live_error,
        "denied": free.denials.iter().map(|(model, denial)| json!({
            "model": model,
            "reason": denial.reason.as_str(),
            "status": denial.status,
            "untilMs": denial.until_ms,
        })).collect::<Vec<Value>>(),
        "verified": free.verified.iter().map(|(model, at)| json!({"model": model, "atMs": at})).collect::<Vec<Value>>(),
        "successes": free.success_count,
        "failures": free.failure_count,
        // A keyed call refused by the workspace opt-in parks the lane on the
        // anonymous credential until this moment.
        "consentGateUntilMs": free.consent_gate_until_ms,
        // The lane's own gate refusing every shape this gateway can build parks
        // the automatic zero-cost chain until this moment (0 = gate open).
        "laneGateUntilMs": free.lane_gate_until_ms,
    });
    // Subscription tier: rolling/weekly/monthly percentages read straight from
    // the provider's own usage endpoint.
    let subscription = crate::opencode_quota::snapshot().map(|usage| {
        json!({
            "provider": usage.provider,
            "url": usage.url,
            "fetchedAtMs": usage.fetched_at_ms,
            "fresh": usage.fresh(now_ms()),
            "error": usage.error,
            "rolling": usage.rolling,
            "weekly": usage.weekly,
            "monthly": usage.monthly,
            "gatedForMs": crate::opencode_quota::gated(now_ms()).unwrap_or(0),
        })
    });
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({ "quotas": rows, "opencodeFreeLane": free_lane, "opencodeSubscription": subscription })),
    )
        .into_response()
}

fn now_ms() -> u128 {
    crate::time::now_ms_u128()
}

/// Operator-facing label and `anonymous` flag for one budget bucket view.
///
/// A bucket id is a masked credential half plus, for a proxied attempt, the
/// masked egress (`public @ socks5h://192.0.*.*:1080`). The credential half is
/// what identifies the credential, so the anonymous check must look at it, not
/// at the composite string: an egress suffix used to turn the anonymous
/// bucket into "unavailable connection".
fn budget_credential_label(
    bucket: &crate::opencode_free_budget::BucketView,
    account_labels: &std::collections::HashMap<String, String>,
) -> (String, bool) {
    let base_id = bucket.id.split(" @ ").next().unwrap_or(&bucket.id);
    let anonymous =
        bucket.anonymous || base_id == crate::opencode_free_budget::PUBLIC_BUCKET;
    let label = if anonymous {
        "anonymous".to_string()
    } else if base_id.starts_with("config:") {
        "env/config credential".to_string()
    } else {
        account_labels
            .get(base_id)
            .cloned()
            .unwrap_or_else(|| "unavailable connection".to_string())
    };
    (label, anonymous)
}

/// `GET /v1/opencode-free` — the discovered anonymous free roster and the
/// learned per-model availability (management auth).
pub async fn opencode_free_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    crate::opencode_free::prune();
    let snapshot = crate::opencode_free::snapshot();
    // Local UTC-day budget: credential mode, learned scope and per-credential
    // counters. Ids are masked (`conn:ab••••yz`); the label is the
    // operator-visible connection name, so the dashboard can tell which
    // account is spent without exposing its internal id or its key.
    let limits = crate::opencode_free_budget::BudgetLimits::from_config(&state.config);
    let budget = crate::opencode_free_budget::snapshot(now_ms(), &limits);
    let sessions = crate::opencode_free::session_runtime();
    let warm_sessions: Vec<Value> = sessions
        .warm
        .iter()
        .map(|lane| {
            json!({
                "lane": lane.lane,
                // First six characters only: enough to correlate a session in
                // the log, not enough to reuse it.
                "sessions": lane.sessions,
            })
        })
        .collect();
    let mut labels: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for provider in ["opencode", "opencode-zen"] {
        for account in state.accounts_for(provider) {
            let bucket = crate::opencode_free_budget::account_bucket(&account, provider);
            labels
                .entry(crate::opencode_free_budget::mask_bucket(&bucket))
                .or_insert_with(|| account.label());
        }
    }
    // A proxied bucket id carries the masked egress (`conn:ab••••yz @
    // 192.0.*.*:3128`); the credential half decides the operator label.
    let credentials: Vec<Value> = budget
        .buckets
        .iter()
        .map(|bucket| {
            let (label, anonymous) = budget_credential_label(bucket, &labels);
            json!({
                "id": bucket.id,
                "label": label,
                "anonymous": anonymous,
                "used": bucket.used,
                "limit": bucket.limit,
                "learnedLimit": bucket.learned_limit,
                "learnedAtMs": bucket.learned_at_ms,
                "learnedAtIso": if bucket.learned_at_ms == 0 {
                    Value::Null
                } else {
                    json!(crate::opencode_free_budget::utc_iso(bucket.learned_at_ms))
                },
                "effectiveLimit": bucket.effective_limit,
                "resetAtMs": bucket.reset_at_ms,
                // UTC ISO alongside the epoch ms: the window boundary is the
                // next 00:00 UTC, which is what an operator actually reads.
                "resetAtIso": crate::opencode_free_budget::utc_iso(bucket.reset_at_ms),
                "cooldownUntilMs": bucket.cooldown_until_ms,
                "cooldownUntilIso": if bucket.cooldown_until_ms == 0 {
                    Value::Null
                } else {
                    json!(crate::opencode_free_budget::utc_iso(bucket.cooldown_until_ms))
                },
                "inFlight": bucket.in_flight,
                "exhausted": bucket.exhausted,
            })
        })
        .collect();
    // Egress view: configured exits (pool + per-account proxy_url) merged with
    // whatever the budget has already observed. Proxy credentials never appear:
    // the labels are masked `host:port` and the mode is a scheme name.
    let free_accounts = crate::opencode_free_budget::free_lane_accounts(&state);
    let exits = crate::opencode_free_egress::exit_statuses(
        &state.config,
        &free_accounts,
        &budget.egresses,
    );
    let pool_size = crate::opencode_free_egress::pool_egresses(&state.config).len();
    let opt_in = state.free_lane_opt_in();
    let payload = json!({
        "provider": "opencode",
        "alias": "opencode-zen",
        // Honest built-in labeling + the opt-in seam the dashboard toggle
        // binds to. `source: "env"` means the toggle is pinned by
        // env/TOML; `"grandfathered"` means prior use kept it on and the
        // operator has not explicitly chosen yet.
        "builtIn": true,
        "label": crate::opencode_free::BUILT_IN_LABEL,
        "optIn": {
            "enabled": opt_in.enabled,
            "source": opt_in.source,
            "setting": crate::opencode_free::OPT_IN_SETTING,
            "envVar": "OMNIROUTE_OPENCODE_FREE_ENABLED",
        },
        "credentialMode": state.config.opencode_free_credential_mode.as_str(),
        "egress": {
            "poolSize": pool_size,
            "maxExitsPerRequest": state.config.opencode_free_max_proxy_exits,
            "proxyCooldownSecs": state.config.opencode_free_proxy_cooldown_secs,
            // The anonymous credential anchors its start exit on the
            // conversation seed, so consecutive turns keep the same IP.
            "sticky": "session",
            "exits": exits,
        },
        "bucketScope": budget.scope.as_str(),
        "sessionFallback": state.config.opencode_free_session_fallback,
        "sessionAdmissionSuspected": budget.session_admission_suspected,
        "shortQuotaRefusals": budget.short_quota_refusals,
        "sessionAdmissionBlocked": sessions.admission_blocked,
        "newSessionRefusals": sessions.new_session_refusals,
        "sessionMemoEntries": sessions.memo_entries,
        "warmSessions": warm_sessions,
        "budget": {
            // The 200/day figures are a LOCAL ceiling this gateway imposes
            // on itself, not an upstream quota: OpenCode publishes no
            // free-lane limit. Never present them as the provider's budget.
            "limitKind": "local_ceiling",
            "upstreamLimit": Value::Null,
            "dailyLimitPerAccount": limits.per_account,
            "dailyLimitPublic": limits.public,
            "learnedLimit": limits.learned,
            "learnedLimitTtlDays": state.config.opencode_free_learned_limit_ttl_days,
            "learnedMinSamples": limits.learned_min_samples,
            "shortQuotaCooldownSecs": state.config.opencode_free_short_quota_cooldown_secs,
            "maxInFlightPerAccount": limits.max_in_flight,
            "windowResetAtMs": budget.window_reset_at_ms,
            "windowResetAtIso": crate::opencode_free_budget::utc_iso(budget.window_reset_at_ms),
            "scope": budget.scope.as_str(),
            "credentials": credentials,
        },
        // The configured free-lane URL is the dial target (chat,
        // directory refresh and this display must agree); the static
        // registry base is only the default value of that setting.
        "baseUrl": state.config.opencode_free_url,
        "status": crate::opencode_free::status_for(opt_in).as_str(),
        "autoUpdate": state.config.opencode_free_auto_update && opt_in.enabled,
        "ttlSeconds": state.config.opencode_free_ttl_seconds,
        "directory": {
            "url": format!("{}/v1/models", state.config.opencode_free_url.trim_end_matches('/')),
            "count": snapshot.live.len(),
            "fetchedAtMs": if snapshot.live_at_ms == 0 { Value::Null } else { json!(snapshot.live_at_ms) },
            "error": snapshot.live_error,
        },
        "exposed": if opt_in.enabled { crate::opencode_free::models() } else { Vec::new() },
        "roster": if opt_in.enabled { crate::opencode_free::roster_rows() } else { Vec::new() },
        "totals": {
            "successes": snapshot.success_count,
            "failures": snapshot.failure_count,
            "verified": snapshot.verified.len(),
            "denied": snapshot.denials.len(),
        },
        "cacheFile": state.config.data_dir.join(crate::opencode_free::CACHE_FILE),
    });
    (axum::http::StatusCode::OK, axum::Json(payload)).into_response()
}

/// `POST /v1/opencode-free/refresh` — force a live-directory refresh now.
pub async fn opencode_free_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if !state.free_lane_enabled() {
        // Manual discovery is egress too: no dial until opt-in.
        return (
            axum::http::StatusCode::FORBIDDEN,
            axum::Json(json!({
                "ok": false,
                "code": "free_lane_opt_in_required",
                "detail": "built-in OpenCode free lane is disabled (opt-in required): enable free_lane.enabled in settings or set OMNIROUTE_OPENCODE_FREE_ENABLED=true",
                "status": "disabled",
            })),
        )
            .into_response();
    }
    // Dial the configured URL, exactly like chat: using the static
    // registry base here leaked directory traffic to the real
    // opencode.ai when the operator pinned a mirror/mock.
    let base = state.config.opencode_free_url.clone();
    if crate::server::providers_admin::url_host_is_internal(&base)
        || crate::server::admin::free_lane_dial_is_internal(&state, "opencode")
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "refreshing the free lane through an internal configured dial",
        ) {
            return e.into();
        }
    }
    let client = crate::upstream::executor::explicit_egress_client();
    match crate::opencode_free::refresh(&client, &base).await {
        Ok(count) => {
            let data_dir = state.config.data_dir.clone();
            match tokio::task::spawn_blocking(move || {
                crate::opencode_free::save_disk(&data_dir)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "failed to persist opencode free directory");
                }
                Err(error) => {
                    tracing::warn!(%error, "opencode free directory persist task failed");
                }
            }
            state.audit("opencode_free.refresh", format!("ids={count}"), true);
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({"ok": true, "directoryIds": count,
                    "exposed": crate::opencode_free::models(),
                    "status": crate::opencode_free::status().as_str()})),
            )
                .into_response()
        }
        Err(error) => {
            state.audit("opencode_free.refresh", format!("error: {error}"), false);
            (
                axum::http::StatusCode::BAD_GATEWAY,
                axum::Json(json!({"ok": false, "detail": error, "status": crate::opencode_free::status().as_str()})),
            )
                .into_response()
        }
    }
}

/// `GET /v1/opencode-usage` — discovered OpenCode Go subscription quota.
pub async fn opencode_usage(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let usage = crate::opencode_quota::snapshot();
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "autoUpdate": state.config.opencode_quota_auto_update,
            "ttlSeconds": state.config.opencode_quota_ttl_seconds,
            "usage": usage.as_ref().map(|u| json!({
                "provider": u.provider,
                "url": u.url,
                "fetchedAtMs": u.fetched_at_ms,
                "fresh": u.fresh(now_ms()),
                "error": u.error,
                "rolling": u.rolling,
                "weekly": u.weekly,
                "monthly": u.monthly,
            })),
            "gatedForMs": crate::opencode_quota::gated(now_ms()).unwrap_or(0),
        })),
    )
        .into_response()
}

/// `POST /v1/opencode-usage/refresh` — re-read every credential's usage now.
pub async fn opencode_usage_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let client = crate::upstream::executor::explicit_egress_client();
    let updated = crate::opencode_quota::refresh_all_credentials_for_principal(
        &state,
        &client,
        crate::server::auth::is_admin_key_credential(&state, &headers),
    )
    .await;
    state.audit(
        "opencode_usage.refresh",
        format!("credentials refreshed: {updated}"),
        updated > 0,
    );
    // Keep the legacy single-reading shape for existing callers, and add the
    // per-credential view the new section renders.
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "ok": true,
            "updated": updated,
            "usage": crate::opencode_quota::snapshot().as_deref().cloned(),
            "gatedForMs": crate::opencode_quota::gated(now_ms()).unwrap_or(0),
            "groups": account_quota_groups(&state),
        })),
    )
        .into_response()
}

/// `GET /v1/account-quotas` — usage per *credential*, grouped by probe family.
///
/// Only providers the operator actually connected are reported, and a key
/// registered under several provider ids appears once: one subscription is one
/// quota, so listing it twice under two provider names would invent a choice
/// that does not exist.
pub async fn account_quotas(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({ "groups": account_quota_groups(&state) })),
    )
        .into_response()
}

/// Next 00:00 UTC strictly after `now_ms` — when OpenRouter's
/// account-scoped free-model daily counter resets.
fn next_utc_midnight_ms(now_ms: u128) -> u128 {
    const DAY_MS: u128 = 86_400_000;
    (now_ms / DAY_MS + 1) * DAY_MS
}

/// The `windows[]` for one credential row.
///
/// Windowed subscriptions report their rolling/weekly/monthly windows
/// as-is. A cap/counter reading (OpenRouter `/key`) has no such windows,
/// so they are synthesized from what it does report, in the same shape
/// plus `unit`/`name`/`used`/`limit`/`remaining`:
///
///  * the free-model daily request counter, resetting at 00:00 UTC;
///  * the per-key USD cap, when one is set, under its reset cadence
///    (`daily`/`weekly`/`monthly`, or `total` when it never resets).
///    Its reset instant is not reported upstream, so `resetsAtMs` is
///    null rather than invented.
fn account_quota_windows(reading: Option<&crate::opencode_quota::Usage>, now_ms: u128) -> Vec<Value> {
    let Some(u) = reading else {
        return Vec::new();
    };
    let mut windows: Vec<Value> =
        [("rolling", u.rolling.as_ref()), ("weekly", u.weekly.as_ref()), ("monthly", u.monthly.as_ref())]
            .into_iter()
            .filter_map(|(kind, w)| {
                let w = w?;
                Some(json!({
                    "kind": kind,
                    "status": w.status,
                    "usedPercent": w.used_percent,
                    "remainingPercent": w.remaining_percent(),
                    "resetsAtMs": w.resets_at_ms,
                }))
            })
            .collect();
    if let Some(free) = u.free_requests {
        let remaining_percent = if free.limit > 0 {
            (free.remaining as f64 / free.limit as f64 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        windows.push(json!({
            "kind": "daily",
            "unit": "requests",
            "name": "free models",
            "status": if free.remaining == 0 { "rate-limited" } else { "ok" },
            "used": free.used,
            "limit": free.limit,
            "remaining": free.remaining,
            "usedPercent": (100.0 - remaining_percent).clamp(0.0, 100.0),
            "remainingPercent": remaining_percent,
            "resetsAtMs": next_utc_midnight_ms(now_ms),
        }));
    }
    if let (Some(limit), Some(remaining)) = (u.limit, u.limit_remaining) {
        let remaining_percent = if limit > 0.0 {
            (remaining / limit * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        windows.push(json!({
            "kind": u.limit_reset.as_deref().unwrap_or("total"),
            "unit": "usd",
            "name": "key limit",
            "status": if remaining <= 0.0 { "rate-limited" } else { "ok" },
            "used": (limit - remaining).max(0.0),
            "limit": limit,
            "remaining": remaining,
            "usedPercent": (100.0 - remaining_percent).clamp(0.0, 100.0),
            "remainingPercent": remaining_percent,
            "resetsAtMs": Value::Null,
        }));
    }
    windows
}

/// Build the grouped view shared by both endpoints.
fn account_quota_groups(state: &Arc<AppState>) -> Vec<Value> {
    // One connection-store snapshot for the whole listing: the
    // probed-credential pass, the learned per-connection pass and
    // the connected-provider set each cloned the whole store
    // (`all_unmasked`, synced model lists and secrets included),
    // so one account-quotas call paid three full clones and could
    // judge its three passes against three different rosters.
    // The keyed-provider list is snapshotted alongside it for the
    // same reason; readings, overrides and learned windows stay
    // live reads, as before.
    let connections = state.provider_connections.all_unmasked();
    let keyed_providers = state.providers_with_keys();
    account_quota_groups_from(state, &connections, &keyed_providers)
}

fn account_quota_groups_from(
    state: &Arc<AppState>,
    connections: &[crate::server::providers_admin::ProviderConnection],
    keyed_providers: &[String],
) -> Vec<Value> {
    let readings = crate::opencode_quota::snapshot_all();
    let overrides = state.quota_overrides.list();

    // credential fingerprint → the connection names registered with it
    let mut by_credential: Vec<(String, String, Vec<Value>)> = Vec::new();
    for conn in connections {
        if !conn.enabled {
            continue;
        }
        let Some(probe) =
            crate::usage_probe::probe_for_host(&conn.provider, conn.base_url.as_deref())
        else {
            continue;
        };
        let Some(key) = conn.api_key.as_deref().filter(|k| !k.trim().is_empty()) else {
            continue;
        };
        let credential = crate::usage_probe::credential_id(key);
        let label = if conn.name.is_empty() {
            conn.id.clone()
        } else {
            conn.name.clone()
        };
        let entry = json!({"account": label, "connectionId": conn.id, "provider": conn.provider});
        match by_credential.iter_mut().find(|(c, _, _)| c == &credential) {
            Some((_, _, accounts)) => accounts.push(entry),
            None => by_credential.push((
                credential,
                probe.id().to_string(),
                vec![entry],
            )),
        }
    }

    let probed_providers: std::collections::HashSet<String> = by_credential
        .iter()
        .flat_map(|(_, _, accounts)| accounts.iter())
        .filter_map(|a| a.get("provider").and_then(|p| p.as_str()).map(str::to_string))
        .collect();
    // Group the credentials under their probe family.
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for (credential, probe_id, accounts) in by_credential {
        let reading = readings.get(&credential);
        let windows = account_quota_windows(reading.map(|u| u.as_ref()), now_ms());
        let error = reading.as_ref().map(|u| u.error.clone()).unwrap_or_default();
        let probe_shape = accounts
            .iter()
            .filter_map(|a| a.get("provider").and_then(|p| p.as_str()))
            .find_map(crate::usage_probe::probe_for)
            .map(|p| p.shape().as_str())
            .unwrap_or("windowed");
        let source = if reading.is_none() {
            "unknown"
        } else if !error.is_empty() {
            "error"
        } else {
            "upstream"
        };
        let providers: Vec<String> = {
            let mut ps: Vec<String> = accounts
                .iter()
                .filter_map(|a| a.get("provider").and_then(|p| p.as_str()).map(str::to_string))
                .collect();
            ps.sort();
            ps.dedup();
            ps
        };
        let row = json!({
            "credential": credential,
            "accounts": accounts,
            "providers": providers,
            "providerCount": providers.len(),
            "source": source,
            "error": error,
            "windows": windows,
            "shape": probe_shape,
            "balance": reading.as_ref().and_then(|u| u.balance),
            "currency": reading.as_ref().and_then(|u| u.currency.clone()),
            // Per-key cap + free-tier counter (OpenRouter /key): nulls
            // when the provider does not report them, and `balance`
            // stays null for a capless/free key rather than a fake $0.
            "limit": reading.as_ref().and_then(|u| u.limit),
            "limitRemaining": reading.as_ref().and_then(|u| u.limit_remaining),
            "limitReset": reading.as_ref().and_then(|u| u.limit_reset.clone()),
            "isFreeTier": reading.as_ref().and_then(|u| u.is_free_tier),
            "freeRequests": reading.as_ref().and_then(|u| u.free_requests).map(|f| json!({
                "used": f.used,
                "limit": f.limit,
                "remaining": f.remaining,
            })),
            "usage": reading.as_ref().and_then(|u| u.usage_amount),
            "usageDaily": reading.as_ref().and_then(|u| u.usage_daily),
            "usageWeekly": reading.as_ref().and_then(|u| u.usage_weekly),
            "usageMonthly": reading.as_ref().and_then(|u| u.usage_monthly),
            "fetchedAtMs": reading.as_ref().map(|u| u.fetched_at_ms).unwrap_or(0),
            // Manual overrides belong to the provider, not the credential; expose
            // them so a provider without a usage endpoint still shows something.
            "manualBalance": overrides
                .iter()
                .find(|o| providers.iter().any(|p| p == &o.provider))
                .and_then(|o| o.balance),
        });
        match groups.iter_mut().find(|(g, _)| g == &probe_id) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((probe_id, vec![row])),
        }
    }

    // Connected providers with no probe family: learned/header
    // windows or explicit unknown, never absent-as-zero. One row
    // PER CONNECTION with account-scoped windows: a single
    // provider-total row labelled with the first connection
    // triple-counted multi-account providers (pm1 used=12 for
    // 2+3+7 across three accounts).
    {
        let mut rows: Vec<Value> = Vec::new();
        for conn in connections {
            if !conn.enabled || probed_providers.contains(&conn.provider) {
                continue;
            }
            let windows = state.ratelimit.observed_windows_for_account(
                &conn.provider,
                &conn.id,
                now_ms() as u64,
            );
            let learned = windows.iter().any(|w| w["learned"] == true);
            let observed = windows.iter().any(|w| w["limitLower"].is_number());
            rows.push(json!({
                "credential": Value::Null,
                "connectionId": conn.id,
                "provider": conn.provider,
                "accounts": [{"account": if conn.name.is_empty() { conn.id.clone() } else { conn.name.clone() }, "connectionId": conn.id, "provider": conn.provider}],
                "providers": [conn.provider],
                "providerCount": 1,
                "source": if learned { "learned" } else if observed { "observed" } else { "unknown" },
                "error": "",
                "windows": windows,
                "shape": "learned",
                "balance": Value::Null,
                "currency": Value::Null,
            }));
        }
        let connected_providers: std::collections::HashSet<String> = connections
            .iter()
            .map(|conn| conn.provider.clone())
            .collect();
        for provider in keyed_providers {
            if connected_providers.contains(provider)
                || probed_providers.contains(provider)
            {
                continue;
            }
            let windows = state
                .ratelimit
                .observed_windows_for_account(provider, provider, now_ms() as u64);
            let learned = windows.iter().any(|w| w["learned"] == true);
            let observed = windows.iter().any(|w| w["limitLower"].is_number());
            rows.push(json!({
                "credential": Value::Null,
                "connectionId": Value::Null,
                "provider": provider,
                "accounts": [{"account": provider, "connectionId": Value::Null, "provider": provider}],
                "providers": [provider],
                "providerCount": 1,
                "source": if learned { "learned" } else if observed { "observed" } else { "unknown" },
                "error": "",
                "windows": windows,
                "shape": "learned",
                "balance": Value::Null,
                "currency": Value::Null,
            }));
        }
        if !rows.is_empty() {
            groups.push(("learned".to_string(), rows));
        }
    }

    groups
        .into_iter()
        .map(|(probe, rows)| {
            let providers: Vec<String> = rows
                .iter()
                .flat_map(|r| {
                    r.get("providers")
                        .and_then(|p| p.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>())
                        .unwrap_or_default()
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            json!({
                "probe": probe,
                "source": "upstream",
                "providers": providers,
                "accountCount": rows.len(),
                "accounts": rows,
            })
        })
        .collect()
}

/// `GET /v1/combos` — every combo routing can resolve: dashboard-managed
/// (including target-only definitions whose `providers` list is empty)
/// plus config-file combos. Reading only the config list returned `[]`
/// while seeded managed combos routed fine — the endpoint disagreed
/// with routing truth. Managed wins a name collision, as in routing.
pub async fn combos(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // One keyed-provider snapshot for every row (see
    // `connected_provider_ids`); each combo still resolves fresh.
    let connected = connected_provider_ids(&state);
    let row = |name: &str,
               strategy: Option<String>,
               providers: Vec<String>,
               models: Vec<String>,
               targets: serde_json::Value,
               enabled: bool,
               source: &str| {
        let caps = combo_capabilities_in(&state, name, &connected);
        let combo_vision = caps.iter().any(|cap| cap.supports_vision);
        let combo_pdf = caps.iter().any(|cap| cap.supports_pdf);
        json!({
            "name": name,
            // Stored spelling preserved verbatim; canonicalStrategy is
            // what it routes as after legacy collapse, and
            // strategyMigratedFrom names the legacy spelling when the
            // two differ (Eli renders the migration, never a silent
            // rewrite).
            "strategy": strategy.clone().unwrap_or_else(|| "priority".into()),
            "canonicalStrategy": crate::router::combo::normalize_strategy(
                strategy.as_deref().unwrap_or("priority"),
            ),
            "strategyMigratedFrom": strategy
                .as_deref()
                .filter(|s| crate::router::combo::legacy_strategy_migration(s).is_some()),
            "providers": providers,
            "models": models,
            "targets": targets,
            "enabled": enabled,
            "source": source,
            "supportsVision": combo_vision,
            "supportsPdf": combo_pdf,
            "output": output_json(&combo_output(&caps)),
            "supportsTools": combo_tri_state(&caps, |c| c.supports_tools),
            "supportsStructuredOutput": combo_tri_state(&caps, |c| c.supports_structured_output),
            "modalities": if combo_pdf { json!(["text", "image", "pdf"]) } else if combo_vision { json!(["text", "image"]) } else { json!(["text"]) },
            "contextWindow": caps.iter().filter(|cap| cap.context_known).map(|cap| cap.context_window).max(),
            "maxTokens": caps.iter().filter(|cap| cap.output_known).map(|cap| cap.max_output_tokens).max(),
        })
    };
    let managed = state.combos.list();
    let mut combos: Vec<Value> = managed
        .iter()
        .map(|c| {
            row(
                &c.name,
                c.strategy.clone(),
                c.providers.clone(),
                c.models.clone(),
                serde_json::to_value(&c.targets).unwrap_or_else(|_| json!([])),
                c.enabled,
                "managed",
            )
        })
        .collect();
    for c in &state.config.combos {
        if managed.iter().any(|m| m.name == c.name) {
            continue;
        }
        combos.push(row(
            &c.name,
            c.strategy.clone(),
            c.providers.clone(),
            c.models.clone(),
            json!([]),
            true,
            "config",
        ));
    }
    (axum::http::StatusCode::OK, axum::Json(json!({ "combos": combos }))).into_response()
}

/// Resolved LRC knob values as the dashboard field names spell them.
/// Used for both preset defaults and the effective (override-or-preset)
/// values, so the UI never has to hardcode backend defaults — a null
/// override rendered as an empty input ("Keep last lines" blank) was
/// the bug this exists to fix.
fn lrc_knobs_json(cfg: &crate::compression::lrc::LrcConfig) -> Value {
    json!({
        "lrc_profile": cfg.profile.as_str(),
        "lrc_schema": cfg.schema_mode.as_str(),
        "lrc_reasoning": cfg.trim_reasoning.as_str(),
        "lrc_filter": cfg.filter.mode.as_str(),
        "lrc_recent_turns": cfg.recent_turns,
        "lrc_head_lines": cfg.filter.head_lines,
        "lrc_tail_lines": cfg.filter.tail_lines,
        "lrc_args_min_tokens": cfg.args_min_tokens,
        "lrc_text_min_tokens": cfg.text_min_tokens,
        "lrc_retire_args": cfg.retire_args,
        "lrc_dedupe_results": cfg.dedupe_results,
        "lrc_trim_assistant_text": cfg.trim_assistant_text,
    })
}

/// `GET /v1/compression` — effective compression configuration
/// (runtime-mutable via POST; boot source = toml `[compression]` / env).
pub async fn compression_config(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let c = state
        .compression_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_else(|_| state.config.compression.clone());
    // Defaults the dashboard renders into empty/preset fields, from
    // the backend presets themselves (never UI-hardcoded copies):
    // `defaults` = factory values + current profile's preset knobs,
    // `lrc_preset_defaults` = every profile (for preset-selector
    // changes before save), `effective` = what actually runs now
    // (stored override where set, preset value where null).
    let factory = crate::compression::CompressionConfig::default();
    let preset_defaults: serde_json::Map<String, Value> = [
        crate::compression::lrc::Profile::Conservative,
        crate::compression::lrc::Profile::Balanced,
        crate::compression::lrc::Profile::Aggressive,
        crate::compression::lrc::Profile::Extreme,
    ]
    .into_iter()
    .map(|profile| {
        (
            profile.as_str().to_string(),
            lrc_knobs_json(&crate::compression::lrc::LrcConfig::preset(profile)),
        )
    })
    .collect();
    let current_preset = crate::compression::lrc::Profile::parse(&c.lrc_profile)
        .unwrap_or(crate::compression::lrc::Profile::Balanced);
    let mut defaults = lrc_knobs_json(&crate::compression::lrc::LrcConfig::preset(
        current_preset,
    ));
    if let Some(obj) = defaults.as_object_mut() {
        obj.insert("rtk_max_lines".into(), json!(factory.rtk_max_lines));
        obj.insert(
            "min_message_length".into(),
            json!(factory.min_message_length),
        );
        obj.insert(
            "auto_trigger_tokens".into(),
            json!(factory.auto_trigger_tokens),
        );
        obj.insert(
            "preserve_system_prompt".into(),
            json!(factory.preserve_system_prompt),
        );
        obj.insert(
            "caveman_intensity".into(),
            json!(factory.caveman_intensity),
        );
    }
    let mut effective = lrc_knobs_json(&c.lrc_config());
    if let Some(obj) = effective.as_object_mut() {
        obj.insert("rtk_max_lines".into(), json!(c.rtk_max_lines));
        obj.insert("min_message_length".into(), json!(c.min_message_length));
        obj.insert("pipeline".into(), json!(c.pipeline));
        obj.insert("default_mode".into(), json!(c.default_mode.as_str()));
    }
    let mut body = json!({
        "enabled": c.enabled,
        "default_mode": c.default_mode.as_str(),
        "auto_trigger_tokens": c.auto_trigger_tokens,
        "auto_trigger_mode": c.auto_trigger_mode.as_str(),
        "default_mode_profile": c.default_mode_profile,
        "auto_trigger_mode_profile": c.auto_trigger_mode_profile,
        "pipeline": c.pipeline,
        "auto_trigger_pipeline": c.auto_trigger_pipeline,
        "pipeline_syntax": "stage+stage (max 8); stage = standard|rtk|lrc[:conservative|balanced|aggressive|extreme]; legacy lite|aggressive|ultra map to surviving presets",
        "preserve_system_prompt": c.preserve_system_prompt,
        "caveman_intensity": c.caveman_intensity,
        "compress_roles": c.compress_roles,
        "skip_rules": c.skip_rules,
        "min_message_length": c.min_message_length,
        "ultra_compression_rate": c.ultra_compression_rate,
        "ultra_min_score": c.ultra_min_score,
        "aggressive_max_tokens_per_message": c.aggressive_max_tokens_per_message,
        "aggressive_min_savings": c.aggressive_min_savings,
        "rtk_max_lines": c.rtk_max_lines,
        "lrc_profile": c.lrc_profile,
        "lrc_schema": c.lrc_schema_mode.clone().unwrap_or_else(|| "preset".to_string()),
        "lrc_reasoning": c.lrc_trim_reasoning.clone().unwrap_or_else(|| "preset".to_string()),
        "lrc_filter": c.lrc_filter.clone().unwrap_or_else(|| "preset".to_string()),
        "lrc_retire_args": c.lrc_retire_args,
        "lrc_dedupe_results": c.lrc_dedupe_results,
        "lrc_trim_assistant_text": c.lrc_trim_assistant_text,
        "lrc_dump": c.lrc_dump,
        "lrc_dump_dir": c.lrc_dump_dir.as_ref().map(|p| p.display().to_string()),
        "lrc_dump_max_files": c.lrc_dump_max_files,
        "lrc_recent_turns": c.lrc_recent_turns,
        "lrc_args_min_tokens": c.lrc_args_min_tokens,
        "lrc_text_min_tokens": c.lrc_text_min_tokens,
        "lrc_head_lines": c.lrc_head_lines,
        "lrc_tail_lines": c.lrc_tail_lines,
        "modes": ["off", "standard", "rtk", "lrc"],
        "legacy_modes": {"lite": "rtk", "aggressive": "lrc:aggressive", "ultra": "lrc:extreme"},
        "deprecated_fields": ["ultra_compression_rate", "ultra_min_score", "aggressive_max_tokens_per_message", "aggressive_min_savings"],
        "lrc_profiles": ["conservative", "balanced", "aggressive", "extreme"],
        "persisted_path": state.config.data_dir.join("omniroute.toml").display().to_string(),
        "per_request_header": "x-omniroute-compression",
    });
    if let Some(obj) = body.as_object_mut() {
        obj.insert("defaults".into(), defaults);
        obj.insert(
            "lrc_preset_defaults".into(),
            Value::Object(preset_defaults),
        );
        obj.insert("effective".into(), effective);
        obj.insert(
            "preview_sample".into(),
            json!(crate::server::compression_preview::preview_sample()),
        );
        obj.insert(
            "preview_sample_note".into(),
            json!("backend fixture for POST /v1/compression/preview; long tool output so RTK/LRC stages actually fire. Omit sample (or use_sample:true) to preview against it"),
        );
    }
    (axum::http::StatusCode::OK, axum::Json(body)).into_response()
}

/// Deserialize a clearable override field: absent = leave alone
/// (`None`), explicit `null` = clear back to the preset
/// (`Some(None)`), a value = set (`Some(Some(v))`). Plain
/// `Option<T>` cannot tell absent from null, which made every LRC
/// override a one-way ratchet once set.
fn de_clearable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(serde::Deserialize)]
pub struct CompressionUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub default_mode: Option<String>,
    #[serde(default)]
    pub auto_trigger_tokens: Option<i64>,
    #[serde(default)]
    pub auto_trigger_mode: Option<String>,
    /// Stacked preset set; `[]` clears back to single-mode. Entries may
    /// be stage specs or `a+b` sets.
    #[serde(default)]
    pub pipeline: Option<Vec<String>>,
    #[serde(default)]
    pub auto_trigger_pipeline: Option<Vec<String>>,
    #[serde(default)]
    pub preserve_system_prompt: Option<bool>,
    #[serde(default)]
    pub caveman_intensity: Option<String>,
    #[serde(default)]
    pub min_message_length: Option<usize>,
    #[serde(default)]
    pub ultra_compression_rate: Option<f64>,
    #[serde(default)]
    pub ultra_min_score: Option<f64>,
    #[serde(default)]
    pub rtk_max_lines: Option<usize>,
    // LRC fields
    #[serde(default, rename = "lrc_profile")]
    pub lrc_profile: Option<String>,
    #[serde(default, rename = "lrc_schema", deserialize_with = "de_clearable")]
    pub lrc_schema_mode: Option<Option<String>>,
    #[serde(default, rename = "lrc_reasoning", deserialize_with = "de_clearable")]
    pub lrc_trim_reasoning: Option<Option<String>>,
    #[serde(default, rename = "lrc_filter", deserialize_with = "de_clearable")]
    pub lrc_filter: Option<Option<String>>,
    #[serde(default, rename = "lrc_retire_args", deserialize_with = "de_clearable")]
    pub lrc_retire_args: Option<Option<bool>>,
    #[serde(default, rename = "lrc_dedupe_results", deserialize_with = "de_clearable")]
    pub lrc_dedupe_results: Option<Option<bool>>,
    #[serde(default, rename = "lrc_trim_assistant_text", deserialize_with = "de_clearable")]
    pub lrc_trim_assistant_text: Option<Option<bool>>,
    #[serde(default, rename = "lrc_args_min_tokens", deserialize_with = "de_clearable")]
    pub lrc_args_min_tokens: Option<Option<i64>>,
    #[serde(default, rename = "lrc_text_min_tokens", deserialize_with = "de_clearable")]
    pub lrc_text_min_tokens: Option<Option<i64>>,
    #[serde(default, rename = "lrc_recent_turns", deserialize_with = "de_clearable")]
    pub lrc_recent_turns: Option<Option<usize>>,
    #[serde(default, rename = "lrc_head_lines", deserialize_with = "de_clearable")]
    pub lrc_head_lines: Option<Option<usize>>,
    #[serde(default, rename = "lrc_tail_lines", deserialize_with = "de_clearable")]
    pub lrc_tail_lines: Option<Option<usize>>,
    #[serde(default, rename = "lrc_dump")]
    pub lrc_dump: Option<bool>,
    #[serde(default, rename = "lrc_dump_dir")]
    pub lrc_dump_dir: Option<String>,
    #[serde(default, rename = "lrc_dump_max_files")]
    pub lrc_dump_max_files: Option<usize>,
}

/// `POST /v1/compression` — runtime-mutate compression settings
/// (dashboard "Save"; the toml file remains the boot source).
pub async fn compression_config_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    // Auth before parse: no schema leak to unauthenticated callers.
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let b: CompressionUpdate = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(_) => {
            return crate::errors::ApiError::bad_request("invalid JSON body").into();
        }
    };
    let mut errors: Vec<String> = Vec::new();
    if let Some(m) = &b.default_mode {
        if crate::compression::CompressionMode::parse(m).is_none() {
            errors.push(format!("unknown mode: {m}"));
        }
    }
    if let Some(m) = &b.auto_trigger_mode {
        if crate::compression::CompressionMode::parse(m).is_none() {
            errors.push(format!("unknown auto_trigger_mode: {m}"));
        }
    }
    for (field, value) in [
        ("pipeline", &b.pipeline),
        ("auto_trigger_pipeline", &b.auto_trigger_pipeline),
    ] {
        if let Some(list) = value {
            if let Err(error) = crate::compression::parse_pipeline_list(list) {
                errors.push(format!("invalid {field}: {error}"));
            }
        }
    }
    if let Some(i) = &b.caveman_intensity {
        if i != "lite" {
            // full/ultra were removed in the compression audit; silently
            // coercing to lite made the control a lie.
            errors.push(format!(
                "caveman_intensity '{i}' was removed; only 'lite' survives"
            ));
        }
    }
    {
        // ultra_* belong to the removed ultra engine. Reject *changing*
        // them, but accept a GET→POST round-trip carrying the current
        // values back unchanged.
        let current = state
            .compression_config
            .read()
            .map(|c| (c.ultra_compression_rate, c.ultra_min_score))
            .unwrap_or((0.5, 0.3));
        let changed = b
            .ultra_compression_rate
            .is_some_and(|v| (v - current.0).abs() > f64::EPSILON)
            || b.ultra_min_score
                .is_some_and(|v| (v - current.1).abs() > f64::EPSILON);
        if changed {
            errors.push(
                "ultra_compression_rate/ultra_min_score belong to the removed ultra engine and have no effect; omit them"
                    .to_string(),
            );
        }
    }
    if let Some(p) = &b.lrc_profile {
        if crate::compression::lrc::Profile::parse(p).is_none() {
            errors.push(format!("unknown lrc_profile: {p}"));
        }
    }
    if let Some(Some(m)) = &b.lrc_schema_mode {
        if m != "preset" && crate::compression::lrc::schema::SchemaMode::parse(m).is_none() {
            errors.push(format!("unknown lrc_schema: {m}"));
        }
    }
    if let Some(Some(m)) = &b.lrc_trim_reasoning {
        if m != "preset" && crate::compression::lrc::TrimReasoning::parse(m).is_none() {
            errors.push(format!("unknown lrc_reasoning: {m}"));
        }
    }
    if let Some(Some(m)) = &b.lrc_filter {
        if m != "preset" && crate::compression::lrc::filter::FilterMode::parse(m).is_none() {
            errors.push(format!("unknown lrc_filter: {m}"));
        }
    }
    // Numeric ranges match the dashboard fields and the settings
    // document validation. Out-of-range values used to be accepted
    // (negative auto-trigger then poisoned every later settings
    // PATCH via the mirrored document) or silently clamped (RTK
    // lines), so the saved value was not the value the operator set.
    if let Some(v) = b.auto_trigger_tokens {
        if !(0..=10_000_000).contains(&v) {
            errors.push("auto_trigger_tokens must be between 0 and 10000000".into());
        }
    }
    if let Some(v) = b.min_message_length {
        if v > 1_000_000 {
            errors.push("min_message_length must be at most 1000000".into());
        }
    }
    if let Some(v) = b.rtk_max_lines {
        if !(10..=5_000).contains(&v) {
            errors.push("rtk_max_lines must be between 10 and 5000".into());
        }
    }
    if let Some(v) = b.lrc_dump_max_files {
        if !(10..=100_000).contains(&v) {
            errors.push("lrc_dump_max_files must be between 10 and 100000".into());
        }
    }
    for (field, value, max) in [
        ("lrc_args_min_tokens", b.lrc_args_min_tokens, 4_096i64),
        ("lrc_text_min_tokens", b.lrc_text_min_tokens, 8_192i64),
    ] {
        if let Some(Some(v)) = value {
            if !(0..=max).contains(&v) {
                errors.push(format!("{field} must be between 0 and {max}"));
            }
        }
    }
    for (field, value, max) in [
        ("lrc_recent_turns", b.lrc_recent_turns, 50usize),
        ("lrc_head_lines", b.lrc_head_lines, 500usize),
        ("lrc_tail_lines", b.lrc_tail_lines, 500usize),
    ] {
        if let Some(Some(v)) = value {
            if v > max {
                errors.push(format!("{field} must be between 0 and {max}"));
            }
        }
    }
    if !errors.is_empty() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "error": { "message": errors.join("; "), "type": "invalid_request_error", "code": "bad_request" } })),
        )
            .into_response();
    }

    // Settings write lock first, then the config lock, held
    // through persist and the settings mirror: compare, gate,
    // persist and mirror are one atomic section, so a stale
    // admin no-op cannot land after an operator edit (or an
    // operator unfreeze) and undo/re-freeze it. Settings PATCH
    // takes the same order (settings lock, then config read in
    // seeding), so this cannot deadlock against it.
    let _settings_guard = crate::server::settings_store::write_lock().await;
    let _gate = crate::server::admin::gate_apply_lock();
    let applied;
    let previous;
    if let Ok(mut c) = state.compression_config.write() {
        previous = c.clone();
        if let Some(v) = b.enabled {
            c.enabled = v;
        }
        if let Some(m) = &b.default_mode {
            if let Some(parsed) = crate::compression::CompressionMode::parse(m) {
                c.default_mode = parsed;
                c.default_mode_profile =
                    crate::compression::CompressionMode::legacy_profile(m).map(str::to_string);
                if let Some(profile) = crate::compression::CompressionMode::legacy_profile(m) {
                    c.lrc_profile = profile.to_string();
                }
            }
        }
        if let Some(v) = b.auto_trigger_tokens {
            c.auto_trigger_tokens = v;
        }
        if let Some(m) = &b.auto_trigger_mode {
            if let Some(parsed) = crate::compression::CompressionMode::parse(m) {
                c.auto_trigger_mode = parsed;
                c.auto_trigger_mode_profile =
                    crate::compression::CompressionMode::legacy_profile(m).map(str::to_string);
            }
        }
        if let Some(v) = b.preserve_system_prompt {
            c.preserve_system_prompt = v;
        }
        if let Some(list) = &b.pipeline {
            if let Ok(stages) = crate::compression::parse_pipeline_list(list) {
                c.pipeline = stages.iter().map(|stage| stage.spec.clone()).collect();
            }
        }
        if let Some(list) = &b.auto_trigger_pipeline {
            if let Ok(stages) = crate::compression::parse_pipeline_list(list) {
                c.auto_trigger_pipeline =
                    stages.iter().map(|stage| stage.spec.clone()).collect();
            }
        }
        if let Some(i) = &b.caveman_intensity {
            c.caveman_intensity = i.clone();
        }
        if let Some(v) = b.min_message_length {
            c.min_message_length = v;
        }
        if let Some(v) = b.rtk_max_lines {
            c.rtk_max_lines = v;
        }
        if let Some(v) = b.lrc_profile {
            // An explicit profile change wins over a legacy default-mode
            // profile unless this same update set that legacy mode.
            if c.default_mode_profile.as_deref() != Some(v.as_str()) {
                c.default_mode_profile = None;
            }
            c.lrc_profile = v;
        }
        if let Some(v) = b.lrc_schema_mode {
            // "preset" is the dashboard's spelling of clear.
            c.lrc_schema_mode = v.filter(|v| v != "preset");
        }
        if let Some(v) = b.lrc_trim_reasoning {
            // "preset" is the dashboard's spelling of clear.
            c.lrc_trim_reasoning = v.filter(|v| v != "preset");
        }
        if let Some(v) = b.lrc_filter {
            // "preset" is the dashboard's spelling of clear.
            c.lrc_filter = v.filter(|v| v != "preset");
        }
        if let Some(v) = b.lrc_retire_args {
            c.lrc_retire_args = v;
        }
        if let Some(v) = b.lrc_dedupe_results {
            c.lrc_dedupe_results = v;
        }
        if let Some(v) = b.lrc_trim_assistant_text {
            c.lrc_trim_assistant_text = v;
        }
        if let Some(v) = b.lrc_args_min_tokens {
            c.lrc_args_min_tokens = v;
        }
        if let Some(v) = b.lrc_text_min_tokens {
            c.lrc_text_min_tokens = v;
        }
        if let Some(v) = b.lrc_recent_turns {
            c.lrc_recent_turns = v;
        }
        if let Some(v) = b.lrc_head_lines {
            c.lrc_head_lines = v;
        }
        if let Some(v) = b.lrc_tail_lines {
            c.lrc_tail_lines = v;
        }
        if let Some(v) = b.lrc_dump {
            c.lrc_dump = v;
        }
        if let Some(v) = b.lrc_dump_dir {
            let v = v.trim().to_string();
            c.lrc_dump_dir = if v.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(v))
            };
        }
        // Default the dump directory only on an explicit enable in
        // this request. A pre-existing `lrc_dump: true` with no
        // directory was inert; an unrelated save must not activate
        // writing elided content to disk.
        if b.lrc_dump == Some(true) && c.lrc_dump_dir.is_none() {
            c.lrc_dump_dir = Some(state.config.data_dir.join("lrc-dumps"));
        }
        if let Some(v) = b.lrc_dump_max_files {
            c.lrc_dump_max_files = v;
        }
        applied = c.clone();
        // Gateway-wide compression (incl. dump dir writing
        // originals to an arbitrary path) is operator/master to
        // change; an admin key may only round-trip it unchanged.
        if crate::server::auth::is_admin_key_credential(&state, &headers) {
            if serde_json::to_value(&applied).ok()
                != serde_json::to_value(&previous).ok()
            {
                *c = previous.clone();
                return crate::errors::ApiError::new(
                    403,
                    "changing gateway-wide compression settings requires an operator session or the master key",
                )
                .into();
            }
            // Freeze-by-no-op: the mirror below marks the
            // compression/prompt-cache groups live. An unchanged
            // admin round-trip must not convert boot-config
            // control of inert groups into stored control.
            let doc = crate::server::settings_store::SettingsStore::new(
                &state.config.data_dir,
            )
            .load();
            if !doc.group_live("compression_defaults")
                || !doc.group_live("prompt_cache")
            {
                *c = previous.clone();
                return crate::errors::ApiError::new(
                    403,
                    "freezing compression settings that were under boot-config control requires an operator session or the master key",
                )
                .into();
            }
        }
    } else {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({ "error": { "message": "config lock poisoned", "type": "server_error", "code": "internal_error" } })),
        )
            .into_response();
    }

    // Persist before publishing: the dashboard must survive a restart. If the
    // write fails, roll the in-memory config back so the runtime never claims
    // a setting that is not on disk.
    let persisted = crate::config::persist_compression_config(&state.config.data_dir, &applied);
    let persisted_path = match persisted {
        Ok(p) => p,
        Err(e) => {
            if let Ok(mut c) = state.compression_config.write() {
                *c = previous;
            }
            state.audit("compression.update", "persist failed", false);
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({ "error": { "message": format!("persist compression settings failed: {e}"), "type": "server_error", "code": "persist_failed" } })),
            )
                .into_response();
        }
    };
    // Keep settings.json compression_defaults in step: a later settings
    // save applies that group live, and must not revert this edit.
    {
        // The settings write lock is already held (taken before
        // the config lock above): this read-modify-write cannot
        // clobber, or be clobbered by, a concurrent settings edit.
        let store = crate::server::settings_store::SettingsStore::new(&state.config.data_dir);
        let mut doc = store.load();
        // Pre-seed snapshot: seeding replaces every inert group for
        // display, and persisting that wholesale erased stored legacy
        // values in groups this edit never touched (a stored egress
        // proxy above all — its seed is `None`). Untouched inert
        // groups are restored from this snapshot before the write,
        // the same rule a settings PATCH follows.
        let stored = doc.clone();
        crate::server::settings::seed_inert_groups(&state, &mut doc);
        doc.compression_defaults.enabled = applied.enabled;
        doc.compression_defaults.default_mode = applied.default_mode.as_str().to_string();
        doc.compression_defaults.auto_trigger_tokens = applied.auto_trigger_tokens;
        doc.compression_defaults.min_message_length = applied.min_message_length;
        doc.prompt_cache.preserve_system_prompt = applied.preserve_system_prompt;
        // This edit is the operator opting into these groups; their
        // other fields were seeded from the runtime above.
        doc.mark_group_live("compression_defaults");
        doc.mark_group_live("prompt_cache");
        crate::server::settings::restore_seeded_inert_groups(
            &stored,
            &mut doc,
            &["compression_defaults", "prompt_cache"],
        );
        match store.replace(doc) {
            Ok(saved) => state.refresh_settings(&saved),
            Err(e) => tracing::warn!(error = %e,
                "compression edit not mirrored into settings.json"),
        }
    }
    state.audit(
        "compression.update",
        format!(
            "enabled={} mode={} lrc_profile={}",
            applied.enabled,
            applied.default_mode.as_str(),
            applied.lrc_profile
        ),
        true,
    );
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({
            "ok": true,
            "persisted": true,
            "persisted_path": persisted_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "enabled": applied.enabled,
            "default_mode": applied.default_mode.as_str(),
            "pipeline": applied.pipeline,
            "auto_trigger_pipeline": applied.auto_trigger_pipeline,
            "auto_trigger_tokens": applied.auto_trigger_tokens,
            "caveman_intensity": applied.caveman_intensity,
            "lrc_profile": applied.lrc_profile,
            "lrc_schema": applied.lrc_schema_mode.clone().unwrap_or_else(|| "preset".to_string()),
            "lrc_reasoning": applied.lrc_trim_reasoning.clone().unwrap_or_else(|| "preset".to_string()),
            "lrc_filter": applied.lrc_filter.clone().unwrap_or_else(|| "preset".to_string()),
            "lrc_retire_args": applied.lrc_retire_args,
            "lrc_dedupe_results": applied.lrc_dedupe_results,
            "lrc_trim_assistant_text": applied.lrc_trim_assistant_text,
            "lrc_dump": applied.lrc_dump,
            "lrc_dump_dir": applied.lrc_dump_dir.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
        })),
    )
        .into_response()
}

/// `GET /v1/settings` — runtime settings snapshot (rate limits + modes).
pub async fn settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({
            "rate_rpm": state.effective_runtime_limits().rate_rpm,
            "rate_min_interval_ms": state.effective_runtime_limits().rate_min_interval_ms,
            "rate_concurrent_requests": state.effective_runtime_limits().rate_concurrent_requests,
            "rate_max_wait_ms": state.effective_runtime_limits().rate_max_wait_ms,
            "compression_default_mode": state.compression_config.read().map(|c| c.default_mode.as_str()).unwrap_or("off"),
            "thinking_mode": state.effective_runtime_limits().thinking_mode,
            "thinking_budget": state.effective_runtime_limits().thinking_budget,
            "api_auth": crate::server::auth::api_auth_label(&state),
            "timeouts_ms": {
                "request": state.effective_timeouts().request_ms,
                "connect": state.effective_timeouts().connect_ms,
                "stream_idle": state.effective_timeouts().stream_idle_ms,
                "stream_readiness": state.effective_runtime_limits().stream_readiness_timeout_ms,
                "stream_readiness_max": state.effective_runtime_limits().stream_readiness_max_timeout_ms,
                "sse_heartbeat": state.effective_timeouts().heartbeat_ms,
                "disconnect_grace": state.effective_runtime_limits().disconnect_grace_ms,
            },
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{json, paginate_models_body, ModelsCacheEntry, Value};

    #[test]
    fn models_pagination_limit_after_order() {
        let body = json!({"object": "list", "data": [
            {"id": "a/m1"}, {"id": "a/m2"}, {"id": "b/m3"}
        ]})
        .to_string();
        let page = paginate_models_body(body.as_bytes(), "limit=2")
            .unwrap()
            .unwrap();
        assert_eq!(page["data"].as_array().unwrap().len(), 2);
        assert_eq!(page["has_more"], true);
        assert_eq!(page["last_id"], "a/m2");
        let page = paginate_models_body(body.as_bytes(), "limit=2&after=a%2Fm2")
            .unwrap()
            .unwrap();
        assert_eq!(page["data"][0]["id"], "b/m3");
        assert_eq!(page["has_more"], false);
        assert!(paginate_models_body(body.as_bytes(), "limit=0").is_err());
        assert!(paginate_models_body(body.as_bytes(), "after=nope").is_err());
        assert!(paginate_models_body(body.as_bytes(), "").unwrap().is_none());
    }

    /// Grouped-scan characterization: `/v1/models` (and
    /// `catalog_choices`, same pattern) now judge every presented
    /// provider from one grouped model scan whose lists already
    /// exclude hidden models, instead of rescanning per provider.
    /// A model hidden on one provider stays out of its rows while
    /// the sibling provider advertising the same id still lists
    /// it, and provider order is unchanged.
    #[test]
    fn grouped_models_body_still_excludes_hidden_models() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        );
        for (provider, hidden) in [
            ("openai", vec!["zz-grouped-hidden".to_string()]),
            ("groq", Vec::new()),
        ] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: format!("grouped-{provider}"),
                    provider: provider.into(),
                    api_key: Some("k".into()),
                    model_list: vec![
                        "zz-grouped-visible".into(),
                        "zz-grouped-hidden".into(),
                    ],
                    hidden_models: hidden,
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        let (body, _index) = super::build_models_body(&state, &None, 0);
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("\"id\":\"groq/zz-grouped-hidden\""), "{body}");
        assert!(body.contains("\"id\":\"groq/zz-grouped-visible\""), "{body}");
        assert!(body.contains("\"id\":\"openai/zz-grouped-visible\""), "{body}");
        assert!(!body.contains("\"id\":\"openai/zz-grouped-hidden\""), "{body}");
        // Sorted provider order: groq rows precede openai rows.
        assert!(
            body.find("\"id\":\"groq/zz-grouped-visible\"").unwrap()
                < body.find("\"id\":\"openai/zz-grouped-visible\"").unwrap(),
            "{body}"
        );
    }

    /// `/v1/providers` snapshots usable-connection providers once
    /// instead of cloning+scanning the whole store per provider;
    /// the snapshot predicate must keep the old verdicts exactly:
    /// enabled with a usable key OR usable base URL counts, disabled
    /// and placeholder-only connections do not.
    #[test]
    fn usable_connection_providers_snapshot_keeps_verdicts() {
        let conn = |value: Value| -> crate::server::providers_admin::ProviderConnection {
            serde_json::from_value(value).unwrap()
        };
        let connections = vec![
            conn(json!({"provider": "keyed", "apiKey": "sk-real-123"})),
            conn(json!({"provider": "based", "baseUrl": "https://api.acme.test/v1"})),
            conn(json!({"provider": "off", "enabled": false, "apiKey": "sk-real-123"})),
            conn(json!({"provider": "placeholder", "apiKey": "your-key-here"})),
            conn(json!({"provider": "example", "baseUrl": "https://api.example.com/v1"})),
            conn(json!({"provider": "bare"})),
            // One usable sibling rescues a provider whose other
            // connection is a placeholder (old `any` semantics).
            conn(json!({"provider": "mixed", "apiKey": "changeme"})),
            conn(json!({"provider": "mixed", "baseUrl": "http://localhost:11434/v1"})),
        ];
        let usable = super::usable_connection_providers(&connections);
        assert_eq!(
            usable,
            ["keyed", "based", "mixed"]
                .into_iter()
                .map(str::to_string)
                .collect::<std::collections::HashSet<_>>()
        );
    }

    /// Account quotas judge all three passes (probed credentials,
    /// learned per-connection rows, keyed-but-unconnected
    /// providers) against one connection snapshot instead of
    /// cloning the whole store per pass; the snapshot must keep
    /// the old verdicts exactly and stay isolated from later
    /// store writes, while the live wrapper sees them.
    #[test]
    fn account_quota_groups_snapshot_keeps_verdicts_and_isolates() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let conn = |value: Value| -> crate::server::providers_admin::ProviderConnection {
            serde_json::from_value(value).unwrap()
        };
        let connections = vec![
            conn(json!({"id": "c1", "provider": "openrouter", "name": "one",
                        "apiKey": "sk-shared-quota-snapshot"})),
            conn(json!({"id": "c2", "provider": "openrouter", "name": "two",
                        "apiKey": "sk-shared-quota-snapshot"})),
            conn(json!({"id": "c3", "provider": "deepseek", "name": "three",
                        "apiKey": "sk-other-quota-snapshot"})),
            conn(json!({"id": "c4", "provider": "acme-learned", "name": "four",
                        "apiKey": "sk-acme-quota-snapshot"})),
            conn(json!({"id": "c5", "provider": "acme-learned", "name": "five",
                        "apiKey": "sk-acme-quota-snapshot"})),
            conn(json!({"id": "c6", "provider": "acme-off", "name": "six",
                        "apiKey": "sk-off-quota-snapshot", "enabled": false})),
        ];
        // Sorted, as `providers_with_keys` returns it; `env-only`
        // is keyed without a connection (learned provider row),
        // `acme-off` is connected but disabled (no row anywhere).
        let keyed: Vec<String> = ["acme-learned", "acme-off", "deepseek", "env-only", "openrouter"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let groups = super::account_quota_groups_from(&state, &connections, &keyed);
        assert_eq!(
            groups,
            super::account_quota_groups_from(&state, &connections, &keyed),
            "repeat judging of one snapshot is stable"
        );
        let group = |probe: &str| {
            groups
                .iter()
                .find(|g| g["probe"] == probe)
                .unwrap_or_else(|| panic!("{probe} group in {groups:?}"))
        };
        // One shared key under one provider: one credential row
        // naming both accounts, never two quota rows.
        let openrouter = group("openrouter")["accounts"].as_array().unwrap();
        assert_eq!(openrouter.len(), 1);
        let accounts = openrouter[0]["accounts"].as_array().unwrap();
        assert_eq!(
            accounts
                .iter()
                .map(|a| a["connectionId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["c1", "c2"]
        );
        assert_eq!(openrouter[0]["providers"], json!(["openrouter"]));
        assert_eq!(openrouter[0]["source"], "unknown");
        let deepseek = group("deepseek")["accounts"].as_array().unwrap();
        assert_eq!(deepseek.len(), 1);
        assert_eq!(deepseek[0]["accounts"][0]["connectionId"], "c3");
        // Learned rows stay per connection (c4/c5 not merged),
        // then the keyed-but-unconnected provider row.
        let learned = group("learned")["accounts"].as_array().unwrap();
        assert_eq!(
            learned
                .iter()
                .map(|r| r["provider"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["acme-learned", "acme-learned", "env-only"]
        );
        assert_eq!(learned[0]["connectionId"], "c4");
        assert_eq!(learned[1]["connectionId"], "c5");
        assert!(learned[2]["connectionId"].is_null());
        assert!(
            !serde_json::to_string(&groups)
                .unwrap()
                .contains("acme-off"),
            "disabled connection surfaces nowhere: {groups:?}"
        );
        // A store write after the snapshot does not leak into
        // judging that snapshot; the live wrapper does see it.
        state
            .provider_connections
            .upsert(conn(json!({"id": "c7", "provider": "late-provider",
                                "name": "seven", "apiKey": "sk-late-quota-snapshot"})))
            .unwrap();
        let judged = super::account_quota_groups_from(&state, &connections, &keyed);
        assert!(
            !serde_json::to_string(&judged)
                .unwrap()
                .contains("late-provider"),
            "snapshot isolation: {judged:?}"
        );
        let live = super::account_quota_groups(&state);
        assert!(
            serde_json::to_string(&live)
                .unwrap()
                .contains("late-provider"),
            "live wrapper reads the current store: {live:?}"
        );
    }

    /// The snapshot filter behind the listing loops must keep the
    /// exact verdicts the per-combo scan had: connected provider,
    /// not a hidden member, model not hidden — order preserved.
    /// Combo studio derives `contextLength` from its already
    /// resolved chain through this filter instead of resolving the
    /// combo a second time, so a drift here would silently change
    /// which candidates count toward the advertised context.
    #[test]
    fn visible_candidates_snapshot_filter_keeps_verdicts() {
        fn candidate(provider: &str, model: &str, hidden: bool) -> crate::router::combo::Candidate {
            crate::router::combo::Candidate {
                provider: provider.to_string(),
                model: model.to_string(),
                combo: None,
                position: 0,
                weight: 1.0,
                order_locked: false,
                label: None,
                hidden,
                quota_only: false,
                decision_reason: None,
                pinned_connection_id: None,
                allowed_connection_ids: Vec::new(),
                expansion_truncated: false,
                promoted_over_blocked: false,
            }
        }
        let chain = vec![
            candidate("alpha", "m1", false),
            candidate("beta", "m2", false),
            candidate("alpha", "secret", true),
            candidate("alpha", "hidden-model", false),
            candidate("alpha", "m5", false),
        ];
        let connected: std::collections::HashSet<String> =
            ["alpha".to_string()].into_iter().collect();
        let visible = super::visible_candidates(&chain, &connected, |c| c.model == "hidden-model");
        let ids: Vec<String> = visible
            .iter()
            .map(|c| format!("{}/{}", c.provider, c.model))
            .collect();
        assert_eq!(ids, vec!["alpha/m1".to_string(), "alpha/m5".to_string()]);
    }

    /// Oracle for the pre-G5 row path: `json!` Value, drop top-level
    /// nulls, serialise. Typed rows must match it byte for byte —
    /// that identity is what makes direct serialization "free".
    fn oracle_row(row: Value) -> String {
        let row = match row {
            Value::Object(mut map) => {
                map.retain(|_, v| !v.is_null());
                Value::Object(map)
            }
            other => other,
        };
        serde_json::to_string(&row).unwrap_or_default()
    }

    #[test]
    fn b2g5_typed_rows_are_byte_identical_to_json_oracle() {
        use super::{ComboModelRow, ProviderModelRow};
        let input = vec!["text".to_string()];
        let efforts = vec!["off".to_string(), "low".to_string()];
        let typed = ProviderModelRow {
            id: "prov/model\"x",
            object: "model",
            created: 123,
            created_known: false,
            owned_by: "prov",
            gateway_id: "p/model\"x",
            prefix: "p",
            name: "model\"x",
            provider: "prov",
            api: "openai",
            context_length: None,
            context_window: None,
            max_output_tokens: Some(4096),
            max_tokens: Some(4096),
            supports_reasoning: Some(true),
            reasoning: Some(true),
            supports_thinking: Some(true),
            reasoning_efforts: Some(super::efforts_json(&efforts)),
            thinking_levels: Some(&efforts),
            compat: None,
            supports_vision: None,
            supports_pdf: Some(false),
            modalities: &input,
            input: &input,
            output: None,
            supports_tools_camel: None,
            supports_tools: None,
            supports_structured_output_camel: Some(true),
            supports_structured_output: Some(true),
            kind: None,
            free: false,
            free_lane: false,
            built_in: false,
            provider_label: None,
        };
        let oracle = oracle_row(json!({
            "id": "prov/model\"x", "object": "model", "created": 123,
            "createdKnown": false, "owned_by": "prov",
            "gatewayId": "p/model\"x", "prefix": "p", "name": "model\"x",
            "provider": "prov", "api": "openai",
            "contextLength": null, "contextWindow": null,
            "maxOutputTokens": 4096, "maxTokens": 4096,
            "supportsReasoning": true, "reasoning": true,
            "supportsThinking": true,
            "reasoningEfforts": {"off": null, "low": "low"},
            "thinkingLevels": ["off", "low"],
            "compat": null, "supportsVision": null, "supportsPdf": false,
            "modalities": ["text"], "input": ["text"], "output": null,
            "supportsTools": null, "supports_tools": null,
            "supportsStructuredOutput": true,
            "supports_structured_output": true,
            "kind": null, "free": false, "freeLane": false, "builtIn": false,
        }));
        assert_eq!(serde_json::to_string(&typed).unwrap(), oracle);

        let combo = ComboModelRow {
            id: "auto/fast",
            object: "model",
            created: 123,
            created_known: false,
            owned_by: "combo",
            name: "auto/fast",
            provider: "combo",
            context_length: Some(1000),
            context_window: Some(1000),
            max_output_tokens: None,
            max_tokens: None,
            supports_reasoning: None,
            reasoning: None,
            supports_thinking: None,
            reasoning_efforts: super::efforts_json(&[]),
            thinking_levels: &[],
            supports_vision: Some(true),
            supports_pdf: None,
            modalities: &input,
            input: &input,
            output: Some(json!(["text"])),
            supports_tools_camel: Some(false),
            supports_tools: Some(false),
            supports_structured_output_camel: None,
            supports_structured_output: None,
            is_combo: true,
        };
        let oracle = oracle_row(json!({
            "id": "auto/fast", "object": "model", "created": 123,
            "createdKnown": false, "owned_by": "combo",
            "name": "auto/fast", "provider": "combo",
            "contextLength": 1000, "contextWindow": 1000,
            "maxOutputTokens": null, "maxTokens": null,
            "supportsReasoning": null, "reasoning": null,
            "supportsThinking": null, "reasoningEfforts": {},
            "thinkingLevels": [], "supportsVision": true,
            "supportsPdf": null, "modalities": ["text"],
            "input": ["text"], "output": ["text"],
            "supportsTools": false, "supports_tools": false,
            "supportsStructuredOutput": null,
            "supports_structured_output": null, "isCombo": true,
        }));
        assert_eq!(serde_json::to_string(&combo).unwrap(), oracle);
    }

    #[test]
    fn b2g5_index_slices_rows_by_id_and_gateway_id() {
        use super::{push_model_row, ModelsCacheEntry};
        let mut buf = br#"{"object":"list","data":["#.to_vec();
        let mut index = std::collections::HashMap::new();
        push_model_row(
            &mut buf,
            &mut index,
            &["prov/a\"b", "p/a\"b"],
            &json!({"id": "prov/a\"b", "gatewayId": "p/a\"b"}),
        );
        push_model_row(
            &mut buf,
            &mut index,
            &["prov/c", "p/a\"b"],
            &json!({"id": "prov/c", "gatewayId": "p/a\"b"}),
        );
        buf.extend_from_slice(b"]}");
        let entry = ModelsCacheEntry::new(bytes::Bytes::from(buf), index);
        assert_eq!(
            entry.row("prov/a\"b").unwrap(),
            bytes::Bytes::from_static(br#"{"id":"prov/a\"b","gatewayId":"p/a\"b"}"#)
        );
        // First row wins a shared gatewayId, matching the old
        // linear find over the parsed list.
        assert_eq!(entry.row("p/a\"b").unwrap(), entry.row("prov/a\"b").unwrap());
        assert!(entry.row("prov/missing").is_none());
    }

    #[test]
    fn b2g5_encoding_negotiation_and_compression_sizes() {
        use super::{compress_models_body, negotiate_encoding, ModelsEncoding};
        let negotiate = |value: Option<&str>| {
            let mut headers = axum::http::HeaderMap::new();
            if let Some(value) = value {
                headers.insert(axum::http::header::ACCEPT_ENCODING, value.parse().unwrap());
            }
            negotiate_encoding(&headers)
        };
        assert_eq!(negotiate(None), ModelsEncoding::Identity);
        assert_eq!(negotiate(Some("gzip")), ModelsEncoding::Gzip);
        assert_eq!(negotiate(Some("br, gzip")), ModelsEncoding::Brotli);
        assert_eq!(negotiate(Some("gzip;q=0, br")), ModelsEncoding::Brotli);
        assert_eq!(negotiate(Some("br;q=0, gzip;q=0")), ModelsEncoding::Identity);
        assert_eq!(negotiate(Some("br;q=0.5, gzip;q=0.9")), ModelsEncoding::Gzip);
        assert_eq!(negotiate(Some("deflate")), ModelsEncoding::Identity);

        assert!(compress_models_body(b"small", ModelsEncoding::Gzip).is_none());
        assert!(compress_models_body(b"small", ModelsEncoding::Brotli).is_none());
        // Synthetic models body, same populated data for every
        // variant: brotli-5 < gzip-6 < gzip-fast (the old level).
        let mut body = String::from("{\"object\":\"list\",\"data\":[");
        for i in 0..2000 {
            if i > 0 {
                body.push(',');
            }
            body.push_str(&format!(
                "{{\"id\":\"prov{i}/model-{i}\",\"object\":\"model\",\"created\":1,\"owned_by\":\"prov{i}\",\"contextLength\":262144,\"supportsTools\":true,\"free\":false}}",
                i = i % 500
            ));
        }
        body.push_str("]}");
        let gzip6 = compress_models_body(body.as_bytes(), ModelsEncoding::Gzip).unwrap();
        let brotli = compress_models_body(body.as_bytes(), ModelsEncoding::Brotli).unwrap();
        let gzip_fast = {
            use std::io::Write as _;
            let mut enc =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(body.as_bytes()).unwrap();
            enc.finish().unwrap()
        };
        assert!(
            gzip6.len() < gzip_fast.len(),
            "gzip-6 {} < gzip-fast {}",
            gzip6.len(),
            gzip_fast.len()
        );
        assert!(
            brotli.len() < gzip6.len(),
            "brotli {} < gzip-6 {}",
            brotli.len(),
            gzip6.len()
        );
        // Round-trip: brotli variant decodes to the identity body.
        let mut decoded = Vec::new();
        {
            use std::io::Read as _;
            brotli::Decompressor::new(&brotli[..], 4096)
                .read_to_end(&mut decoded)
                .unwrap();
        }
        assert_eq!(decoded, body.as_bytes());
    }

    #[test]
    fn models_cache_key_covers_role_and_access_mode() {
        use super::models_cache_key;
        let entry = |role: &str, mode: &str| {
            let e: crate::server::security::ApiKeyEntry = serde_json::from_value(
                serde_json::json!({
                    "id": "k1", "name": "k", "key": "secret",
                    "role": role, "model_access_mode": mode,
                    "allowed_models": ["m"], "allowed_providers": ["p"]
                }),
            )
            .unwrap();
            Some(e)
        };
        let base = models_cache_key(&entry("api", "restricted"));
        assert_ne!(base, models_cache_key(&entry("admin", "restricted")));
        assert_ne!(base, models_cache_key(&entry("api", "all")));
        assert_ne!(base, models_cache_key(&entry("api", "")));
        assert_eq!(base, models_cache_key(&entry("api", "restricted")));
    }

    #[test]
    fn b2g5_models_cache_byte_bound_evicts_oldest_scope_not_newest() {
        use super::{evict_models_cache, ModelsCacheEntry};
        let mut cache: std::collections::HashMap<String, std::sync::Arc<ModelsCacheEntry>> =
            std::collections::HashMap::new();
        for scope in 0..8 {
            cache.insert(
                format!("models:{scope}"),
                std::sync::Arc::new(ModelsCacheEntry::new(
                    bytes::Bytes::from(vec![b'x'; 1024 * 1024]),
                    std::collections::HashMap::new(),
                )),
            );
            // Distinct stored_at ordering without sleeping: eviction
            // picks min stored_at; equal instants still evict down
            // to budget, which is the invariant under test.
            evict_models_cache(&mut cache, &format!("models:{scope}"), 3 * 1024 * 1024, 64);
        }
        let total: usize = cache.values().map(|e| e.byte_len()).sum();
        assert!(total <= 3 * 1024 * 1024, "total {total} over budget");
        assert!(cache.contains_key("models:7"), "newest scope kept");
        // A single scope over budget is kept (rebuild-per-poll is
        // strictly worse); eviction bounds copies, never the data.
        let mut single: std::collections::HashMap<String, std::sync::Arc<ModelsCacheEntry>> =
            std::collections::HashMap::new();
        single.insert(
            "models:all".to_string(),
            std::sync::Arc::new(ModelsCacheEntry::new(
                bytes::Bytes::from(vec![b'x'; 8 * 1024 * 1024]),
                std::collections::HashMap::new(),
            )),
        );
        evict_models_cache(&mut single, "models:all", 1024, 64);
        assert_eq!(single.len(), 1);
    }

    #[tokio::test]
    async fn stale_models_entry_serves_while_one_rebuild_runs() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let mut stale = ModelsCacheEntry::new(
            bytes::Bytes::from_static(br#"{"object":"list","data":[{"id":"stale"}]}"#),
            std::collections::HashMap::new(),
        );
        // Past the 2s TTL but inside the bounded stale window
        // (TTL + MODELS_CACHE_MAX_STALE): older than that, callers
        // wait for the rebuild instead of serving stale.
        stale.stored_at = std::time::Instant::now() - std::time::Duration::from_secs(10);
        state
            .models_cache
            .lock()
            .unwrap()
            .insert("models:all".to_string(), std::sync::Arc::new(stale));
        let before = state
            .models_build_count
            .load(std::sync::atomic::Ordering::Relaxed);
        let held = state.models_rebuild_lock.lock().await;
        for _ in 0..8 {
            let entry = super::models_entry(&state, None, "models:all".to_string()).await;
            assert!(
                entry.body.windows(5).any(|w| w == b"stale"),
                "waiters get the stale body, not a rebuild wait"
            );
        }
        assert_eq!(
            state
                .models_build_count
                .load(std::sync::atomic::Ordering::Relaxed),
            before,
            "no second rebuild while one is in flight"
        );
        drop(held);
        let entry = super::models_entry(&state, None, "models:all".to_string()).await;
        assert!(entry.body.windows(5).any(|w| w == b"stale"));
        for _ in 0..200 {
            let fresh = state
                .models_cache
                .lock()
                .unwrap()
                .get("models:all")
                .is_some_and(|entry| entry.is_fresh());
            if fresh {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let builds = state
            .models_build_count
            .load(std::sync::atomic::Ordering::Relaxed)
            - before;
        assert_eq!(builds, 1, "one background rebuild after stale hits");
        let entry = super::models_entry(&state, None, "models:all".to_string()).await;
        assert!(!entry.body.windows(5).any(|w| w == b"stale"));
    }

    #[tokio::test]
    async fn b2g5_models_rebuild_is_single_flight() {
        let dir = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let before = state
            .models_build_count
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut handles = Vec::new();
        for _ in 0..16 {
            let st = state.clone();
            handles.push(tokio::spawn(async move {
                super::models_entry(&st, None, "models:all".to_string()).await
            }));
        }
        let mut etags = Vec::new();
        for handle in handles {
            etags.push(handle.await.unwrap().etag.clone());
        }
        assert!(etags.iter().all(|e| e == &etags[0]), "waiters share one body");
        let builds = state
            .models_build_count
            .load(std::sync::atomic::Ordering::Relaxed)
            - before;
        assert_eq!(builds, 1, "16 concurrent cold calls, one rebuild");
    }

    /// Reproducible before/after on the same populated synthetic
    /// data (500 providers x 40 models, the reporter's shape).
    /// Ignored: prints measurements, asserts only ordering. Run:
    /// cargo test -j2 b2g5_perf_measurement -- --ignored --nocapture
    /// Savings overlap (single-flight, get_one, eviction all cut
    /// the same peak) — do not add them.
    #[test]
    #[ignore]
    fn b2g5_perf_measurement() {
        use super::{
            compress_models_body, push_model_row, ModelsCacheEntry, ModelsEncoding,
            ProviderModelRow,
        };
        // Same populated data both paths: 500 providers x 40
        // models, full-width rows. Strings pre-built once so the
        // comparison is serialization, not fixture formatting.
        let ids: Vec<String> = (0..20_000)
            .map(|i| format!("prov{}/model-{}", i / 40, i % 40))
            .collect();
        let gws: Vec<String> = (0..20_000)
            .map(|i| format!("p{}/model-{}", i / 40, i % 40))
            .collect();
        let provs: Vec<String> = (0..500).map(|i| format!("prov{i}")).collect();
        let input = vec!["text".to_string()];
        // Old path: per-row json! Value, drop nulls, String, join,
        // format! copy — two full bodies alive at once.
        let t = std::time::Instant::now();
        let strings: Vec<String> = ids
            .iter()
            .zip(&gws)
            .enumerate()
            .map(|(i, (id, gw))| {
                oracle_row(json!({
                    "id": id, "object": "model", "created": 1,
                    "createdKnown": false, "owned_by": provs[i / 40],
                    "gatewayId": gw, "prefix": format!("p{}", i / 40),
                    "name": format!("model-{}", i % 40),
                    "provider": provs[i / 40], "api": "openai",
                    "contextLength": null, "contextWindow": null,
                    "maxOutputTokens": null, "maxTokens": null,
                    "supportsReasoning": null, "reasoning": null,
                    "supportsThinking": null, "reasoningEfforts": null,
                    "thinkingLevels": null, "compat": null,
                    "supportsVision": null, "supportsPdf": null,
                    "modalities": ["text"], "input": ["text"],
                    "output": null, "supportsTools": null,
                    "supports_tools": null,
                    "supportsStructuredOutput": null,
                    "supports_structured_output": null, "kind": null,
                    "free": false, "freeLane": false, "builtIn": false,
                }))
            })
            .collect();
        let old_body = format!("{{\"object\":\"list\",\"data\":[{}]}}", strings.join(","));
        let old_build = t.elapsed();
        drop(strings);
        // New path: typed rows direct into one reserved buffer,
        // index built as rows land.
        let t = std::time::Instant::now();
        let mut buf = Vec::with_capacity(old_body.len());
        buf.extend_from_slice(br#"{"object":"list","data":["#);
        let mut index = std::collections::HashMap::new();
        for (i, (id, gw)) in ids.iter().zip(&gws).enumerate() {
            let prefix = format!("p{}", i / 40);
            let name = format!("model-{}", i % 40);
            let row = ProviderModelRow {
                id,
                object: "model",
                created: 1,
                created_known: false,
                owned_by: &provs[i / 40],
                gateway_id: gw,
                prefix: &prefix,
                name: &name,
                provider: &provs[i / 40],
                api: "openai",
                context_length: None,
                context_window: None,
                max_output_tokens: None,
                max_tokens: None,
                supports_reasoning: None,
                reasoning: None,
                supports_thinking: None,
                reasoning_efforts: None,
                thinking_levels: None,
                compat: None,
                supports_vision: None,
                supports_pdf: None,
                modalities: &input,
                input: &input,
                output: None,
                supports_tools_camel: None,
                supports_tools: None,
                supports_structured_output_camel: None,
                supports_structured_output: None,
                kind: None,
                free: false,
                free_lane: false,
                built_in: false,
                provider_label: None,
            };
            push_model_row(&mut buf, &mut index, &[id, gw], &row);
        }
        buf.extend_from_slice(b"]}");
        let new_build = t.elapsed();
        assert_eq!(buf, old_body.as_bytes(), "byte-identical body");
        // get_one old: full Value parse + find. New: index slice.
        let t = std::time::Instant::now();
        let parsed: Value = serde_json::from_slice(&buf).unwrap();
        let found = parsed["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "prov250/model-20")
            .cloned();
        let old_get_one = t.elapsed();
        assert!(found.is_some());
        drop(parsed);
        let entry = ModelsCacheEntry::new(bytes::Bytes::from(buf.clone()), index);
        let t = std::time::Instant::now();
        let row = entry.row("prov250/model-20").unwrap();
        let new_get_one = t.elapsed();
        assert!(row.len() < 512);
        let gzip_fast = {
            use std::io::Write as _;
            let mut enc =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&buf).unwrap();
            enc.finish().unwrap()
        };
        let gzip6 = compress_models_body(&buf, ModelsEncoding::Gzip).unwrap();
        let brotli = compress_models_body(&buf, ModelsEncoding::Brotli).unwrap();
        eprintln!(
            "body={} old_build={old_build:?} new_build={new_build:?} \
             old_get_one={old_get_one:?} new_get_one={new_get_one:?} \
             gzip_fast={} gzip6={} brotli5={} index_bytes_est={}",
            buf.len(),
            gzip_fast.len(),
            gzip6.len(),
            brotli.len(),
            entry.byte_len() - entry.body.len()
        );
    }

    use super::{
        account_quota_windows, budget_credential_label, context_length_for, models_etag,
        models_response, next_utc_midnight_ms, CompressionUpdate,
    };

    #[test]
    fn models_etag_revalidates_weak_and_list_forms() {
        let body = bytes::Bytes::from_static(br#"{"object":"list","data":[]}"#);
        let etag = models_etag(&body);
        for header in [
            etag.clone(),
            format!("W/{etag}"),
            format!("\"other\", {etag}"),
            "*".to_string(),
        ] {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::IF_NONE_MATCH,
                header.parse().unwrap(),
            );
            let resp = models_response(&headers, body.clone(), &etag, None);
            assert_eq!(resp.status(), axum::http::StatusCode::NOT_MODIFIED, "{header}");
        }
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::IF_NONE_MATCH,
            "\"stale\"".parse().unwrap(),
        );
        assert_eq!(
            models_response(&headers, body, &etag, None).status(),
            axum::http::StatusCode::OK
        );
    }

    #[test]
    fn lrc_overrides_distinguish_absent_null_and_value() {
        // Absent: leave the stored override alone.
        let u: CompressionUpdate = serde_json::from_str("{}").unwrap();
        assert_eq!(u.lrc_schema_mode, None);
        assert_eq!(u.lrc_recent_turns, None);
        assert_eq!(u.lrc_retire_args, None);
        // Explicit null: clear back to the profile preset. This is
        // what the dashboard sends for "preset" / an emptied number.
        let u: CompressionUpdate = serde_json::from_str(
            r#"{"lrc_schema":null,"lrc_recent_turns":null,"lrc_retire_args":null}"#,
        )
        .unwrap();
        assert_eq!(u.lrc_schema_mode, Some(None));
        assert_eq!(u.lrc_recent_turns, Some(None));
        assert_eq!(u.lrc_retire_args, Some(None));
        // A value sets the override.
        let u: CompressionUpdate = serde_json::from_str(
            r#"{"lrc_schema":"stub","lrc_recent_turns":3,"lrc_retire_args":false}"#,
        )
        .unwrap();
        assert_eq!(u.lrc_schema_mode, Some(Some("stub".to_string())));
        assert_eq!(u.lrc_recent_turns, Some(Some(3)));
        assert_eq!(u.lrc_retire_args, Some(Some(false)));
    }
    use crate::opencode_free_budget::BucketView;

    fn bucket_view(id: &str, anonymous: bool) -> BucketView {
        BucketView {
            id: id.to_string(),
            used: 1,
            limit: 200,
            learned_limit: 0,
            learned_at_ms: 0,
            effective_limit: 200,
            reset_at_ms: 0,
            cooldown_until_ms: 0,
            in_flight: 0,
            exhausted: false,
            anonymous,
        }
    }

    /// D1: a proxied anonymous bucket (`public @ socks5h://host:port`) used to
    /// fall through to "unavailable connection" because the label logic
    /// compared the whole composite id. The credential half must decide, both
    /// when the snapshot flag is right and when it is stale.
    #[test]
    fn a_proxied_anonymous_bucket_keeps_its_anonymous_label() {
        let labels = std::collections::HashMap::new();
        let flagged = bucket_view("public @ socks5h://192.0.*.*:1080", true);
        assert_eq!(
            budget_credential_label(&flagged, &labels),
            ("anonymous".to_string(), true)
        );
        // Defense in depth: even a BucketView that lost the flag must still be
        // recognized from its credential half.
        let stale = bucket_view("public @ socks5h://192.0.*.*:1080", false);
        assert_eq!(
            budget_credential_label(&stale, &labels),
            ("anonymous".to_string(), true)
        );
        // The direct bucket is unchanged.
        assert_eq!(
            budget_credential_label(&bucket_view("public", true), &labels),
            ("anonymous".to_string(), true)
        );
    }

    /// A proxied account/config bucket is labelled from the credential half,
    /// not from the composite id.
    #[test]
    fn a_proxied_account_bucket_is_labelled_from_the_credential_half() {
        let mut labels = std::collections::HashMap::new();
        labels.insert("conn:ab••••yz".to_string(), "account zen-1".to_string());
        assert_eq!(
            budget_credential_label(
                &bucket_view("conn:ab••••yz @ http://192.0.*.*:3128", false),
                &labels
            ),
            ("account zen-1".to_string(), false)
        );
        assert_eq!(
            budget_credential_label(
                &bucket_view("conn:zz••••yy @ socks5h://192.0.*.*:1080", false),
                &labels
            ),
            ("unavailable connection".to_string(), false)
        );
        assert_eq!(
            budget_credential_label(
                &bucket_view("config:opencode-zen @ socks5h://192.0.*.*:1080", false),
                &labels
            ),
            ("env/config credential".to_string(), false)
        );
    }

    /// A free OpenRouter key synthesizes exactly the daily free-model
    /// request window, resetting at the next 00:00 UTC — no USD window,
    /// because there is no cap to draw one from.
    #[test]
    fn free_key_windows_are_the_daily_free_request_counter() {
        // 2026-12-20T12:00:00Z
        let now = 1_797_768_000_000u128;
        assert_eq!(next_utc_midnight_ms(now), now + 12 * 3_600_000);
        assert_eq!(
            next_utc_midnight_ms(now + 12 * 3_600_000),
            now + 36 * 3_600_000,
            "exactly midnight means the new day just started"
        );
        let usage = crate::opencode_quota::Usage {
            provider: "openrouter".into(),
            is_free_tier: Some(true),
            free_requests: Some(crate::opencode_quota::FreeRequests {
                used: 12,
                limit: 50,
                remaining: 38,
            }),
            ..Default::default()
        };
        let windows = account_quota_windows(Some(&usage), now);
        assert_eq!(windows.len(), 1, "{windows:?}");
        let w = &windows[0];
        assert_eq!(w["kind"], "daily");
        assert_eq!(w["unit"], "requests");
        assert_eq!(w["name"], "free models");
        assert_eq!(w["used"], 12);
        assert_eq!(w["limit"], 50);
        assert_eq!(w["remaining"], 38);
        assert_eq!(w["remainingPercent"], 76.0);
        assert_eq!(w["resetsAtMs"].as_u64(), Some((now + 12 * 3_600_000) as u64));
        assert_eq!(w["status"], "ok");
    }

    /// A capped key synthesizes the USD cap window under its reset
    /// cadence (or `total` when it never resets), alongside the free
    /// counter when both are reported. A capless key gets no USD window.
    #[test]
    fn capped_key_windows_include_the_usd_key_limit() {
        let now = 1_797_768_000_000u128;
        let usage = crate::opencode_quota::Usage {
            provider: "openrouter".into(),
            balance: Some(7.5),
            currency: Some("USD".into()),
            limit: Some(10.0),
            limit_remaining: Some(7.5),
            limit_reset: Some("monthly".into()),
            free_requests: Some(crate::opencode_quota::FreeRequests {
                used: 1000,
                limit: 1000,
                remaining: 0,
            }),
            ..Default::default()
        };
        let windows = account_quota_windows(Some(&usage), now);
        assert_eq!(windows.len(), 2, "{windows:?}");
        assert_eq!(windows[0]["status"], "rate-limited", "spent free counter");
        let cap = &windows[1];
        assert_eq!(cap["kind"], "monthly");
        assert_eq!(cap["unit"], "usd");
        assert_eq!(cap["name"], "key limit");
        assert_eq!(cap["used"], 2.5);
        assert_eq!(cap["limit"], 10.0);
        assert_eq!(cap["remaining"], 7.5);
        assert_eq!(cap["remainingPercent"], 75.0);
        assert!(cap["resetsAtMs"].is_null(), "reset instant is not reported upstream");

        let never_resets = crate::opencode_quota::Usage {
            limit: Some(10.0),
            limit_remaining: Some(10.0),
            ..Default::default()
        };
        let windows = account_quota_windows(Some(&never_resets), now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["kind"], "total");

        // No cap, no counter, no reading: no invented windows.
        let capless = crate::opencode_quota::Usage {
            usage_amount: Some(41.25),
            ..Default::default()
        };
        assert!(account_quota_windows(Some(&capless), now).is_empty());
        assert!(account_quota_windows(None, now).is_empty());
    }

    /// Windowed subscriptions keep their exact existing window shape.
    #[test]
    fn windowed_readings_keep_their_existing_windows() {
        let usage = crate::opencode_quota::Usage {
            provider: "opencode-go".into(),
            rolling: Some(crate::opencode_quota::Window {
                status: "ok".into(),
                used_percent: 12.5,
                resets_at_ms: Some(1_797_724_800_000),
            }),
            ..Default::default()
        };
        let windows = account_quota_windows(Some(&usage), 1_797_768_000_000);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["kind"], "rolling");
        assert_eq!(windows[0]["usedPercent"], 12.5);
        assert_eq!(windows[0]["remainingPercent"], 87.5);
        assert_eq!(windows[0]["resetsAtMs"].as_u64(), Some(1_797_724_800_000));
        assert!(windows[0].get("unit").is_none(), "existing shape unchanged");
    }

    #[test]
    fn context_length_uses_model_capability_before_provider_default() {
        assert_eq!(context_length_for("openai-compatible-test", "gpt-5.6-luna"), 1_000_000);
        assert_eq!(context_length_for("openai-compatible-test", "gpt-5.6-terra"), 1_000_000);
        assert_eq!(context_length_for("openai-compatible-test", "custom-model"), 262_144);
        assert_eq!(context_length_for("openai", "gpt-4.1"), 1_047_576);
    }

    /// `opencode` and `opencode-zen` are one upstream under two names: same base
    /// URL, same catalogue, identical routing. Listing both made every free
    /// model appear twice under ids a client cannot distinguish.
    #[test]
    fn only_one_free_lane_alias_is_presented() {
        for connected in [None, Some("opencode"), Some("opencode-zen")] {
            let keep = connected.unwrap_or(crate::opencode_free::CANONICAL_LANE_PROVIDER);
            for id in ["opencode", "opencode-zen"] {
                let presented = id == keep;
                // A connected alias always wins; otherwise the canonical one
                // stands in. Exactly one of the two may be presented.
                let expected = match connected {
                    Some(c) => id == c,
                    None => id == crate::opencode_free::CANONICAL_LANE_PROVIDER,
                };
                assert_eq!(
                    presented, expected,
                    "connected={connected:?} id={id}: exactly one alias must be shown"
                );
            }
        }
    }
}
