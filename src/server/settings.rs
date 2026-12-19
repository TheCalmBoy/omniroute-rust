//! Editable gateway settings: schema, validation and HTTP handlers.
//!
//! Endpoints (all management-authenticated):
//!   * `GET  /v1/settings`                         — read (secrets masked)
//!   * `PATCH /v1/settings`                        — partial update (merge)
//!   * `POST /v1/settings`                         — full replace
//!
//! Scope is deliberately narrow: only keys backing features this fork actually
//! implements (compression, prompt-cache toggles, proxy defaults, provider
//! timeouts, dashboard UI preferences, log retention). There is **no** pricing,
//! budget, cost-analytics, agentic or paid-provider settings group — those
//! features are not implemented here, so exposing keys for them would be
//! fiction.
//!
//! Persistence lives in [`super::settings_store`] as a JSON document under
//! `$DATA_DIR/settings.json`, written atomically (temp file + rename) so it
//! survives a restart.

use super::settings_store::{redacted, resolve_masked_proxy_url, SettingsStore};
use crate::state::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

/// The whole editable settings document. Every field is `serde(default)` so a
/// file written by an older build — or one missing a group entirely — loads
/// cleanly and migrates in place on the next write.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub compression_defaults: CompressionDefaults,
    pub prompt_cache: PromptCache,
    pub proxy_defaults: ProxyDefaults,
    pub provider_defaults: ProviderDefaults,
    pub ui: UiPreferences,
    pub log_retention: LogRetention,
    pub runtime_limits: RuntimeLimits,
    /// Smart account selection (cache affinity + scored spread).
    pub selection: crate::router::selection::SelectionConfig,
    /// epoch ms of the last persisted edit (0 = never edited / pristine)
    #[serde(default)]
    pub updated_at_ms: u128,
    /// Settings groups the operator has explicitly edited since those
    /// groups became live. The compression/prompt-cache/proxy/provider/
    /// log-retention groups were stored-but-inert before this stack: a
    /// pre-existing edited document carries their old built-in defaults
    /// (600s timeouts, 7-day retention, compression off, a stored egress
    /// proxy, …) that the operator never opted into. A group not listed
    /// here is therefore *not* in force — boot config / live runtime
    /// wins, and the group is seeded from that runtime on read/edit —
    /// until the operator edits that group itself. `selection` was
    /// already live and needs no marker.
    #[serde(default)]
    pub live_groups: Vec<String>,
}

/// The formerly-inert groups gated by [`Settings::live_groups`].
pub const LIVE_GROUPS: [&str; 6] = [
    "compression_defaults",
    "prompt_cache",
    "proxy_defaults",
    "provider_defaults",
    "log_retention",
    "runtime_limits",
];

impl Settings {
    pub fn group_live(&self, group: &str) -> bool {
        self.live_groups.iter().any(|g| g == group)
    }

    pub fn mark_group_live(&mut self, group: &str) {
        if !self.group_live(group) {
            self.live_groups.push(group.to_string());
        }
    }

    pub fn mark_all_groups_live(&mut self) {
        for group in LIVE_GROUPS {
            self.mark_group_live(group);
        }
    }
}

/// The client-facing shape returned by GET/PATCH/POST. It is the stored
/// document (already secret-masked by [`redacted`]) plus a `timeouts_ms` view
/// of the provider-default timeouts, which the dashboard Settings→General page
/// renders and which `GET /v1/settings` has advertised since before this store
/// existed.
#[derive(Debug, Serialize)]
pub struct SettingsView {
    #[serde(flatten)]
    pub settings: Settings,
    pub timeouts_ms: TimeoutsMs,
}

#[derive(Debug, Serialize)]
pub struct TimeoutsMs {
    pub request: u64,
    pub connect: u64,
    pub stream_idle: u64,
    pub sse_heartbeat: u64,
}

impl TimeoutsMs {
    pub fn from_provider_defaults(d: &ProviderDefaults) -> Self {
        Self {
            request: d.request_timeout_ms,
            connect: d.connect_timeout_ms,
            stream_idle: d.stream_idle_timeout_ms,
            sse_heartbeat: d.heartbeat_ms,
        }
    }
}

/// Build the client-facing view of `settings` (secret-masked + timeouts block).
pub fn view(settings: &Settings) -> SettingsView {
    SettingsView {
        timeouts_ms: TimeoutsMs::from_provider_defaults(&settings.provider_defaults),
        settings: redacted(settings),
    }
}

/// Group 1 — compression defaults. Mirrors the subset of
/// `crate::compression::CompressionConfig` the dashboard edits at runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressionDefaults {
    pub enabled: bool,
    /// `off|standard|rtk|lrc` (legacy lite/aggressive/ultra map to surviving presets)
    pub default_mode: String,
    /// estimated tokens ≥ this triggers the auto-trigger mode (0 = off)
    pub auto_trigger_tokens: i64,
    /// messages shorter than this are never compressed
    pub min_message_length: usize,
    /// deprecated (ultra engine removed); accepted for old documents
    pub ultra_compression_rate: f64,
    /// deprecated (ultra engine removed); accepted for old documents
    pub ultra_min_score: f64,
}

impl Default for CompressionDefaults {
    fn default() -> Self {
        Self {
            enabled: false, // parity: compression is opt-in
            default_mode: "off".into(),
            auto_trigger_tokens: 0,
            min_message_length: 50,
            ultra_compression_rate: 0.5,
            ultra_min_score: 0.3,
        }
    }
}

/// Group 2 — prompt-cache toggles. These only cover caching behaviour the fork
/// implements: what to strip/keep so upstream prompt caches stay valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptCache {
    /// drop historical `<thinking>` blocks before replaying a conversation
    pub strip_historical_reasoning: bool,
    /// keep the system prompt byte-identical across turns
    pub preserve_system_prompt: bool,
    /// keep tool/schema definitions in a stable order across turns
    pub cache_tool_definitions: bool,
    /// keep the leading system message pinned as the first cache block
    pub cache_system_prompts: bool,
}

impl Default for PromptCache {
    fn default() -> Self {
        Self {
            strip_historical_reasoning: true,
            preserve_system_prompt: true,
            // Off until opted in: sorting tool definitions rewrites the
            // client's body, so it must never switch on by default.
            cache_tool_definitions: false,
            cache_system_prompts: false,
        }
    }
}

/// Group 3 — proxy defaults. `default_strategy` is the routing strategy id used
/// when a combo does not name one; `sticky_session_window_seconds` is how long a
/// request stays pinned to the account it started on (0 = no stickiness).
///
/// `egress_proxy_url` is secret-bearing (it may embed `user:pass@`), so it is
/// masked by [`super::settings_store::redacted`] on every read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyDefaults {
    /// one of `crate::router::combo::STRATEGIES`
    pub default_strategy: String,
    /// seconds a session stays pinned to one account (0 = no Routing
    /// override; the selection affinity TTL stands)
    pub sticky_session_window_seconds: u64,
    /// outbound egress URL for upstream traffic (`http://`/`socks5://`)
    pub egress_proxy_url: Option<String>,
}

impl Default for ProxyDefaults {
    fn default() -> Self {
        Self {
            default_strategy: "priority".into(),
            sticky_session_window_seconds: 0,
            egress_proxy_url: None,
        }
    }
}

/// Group 4 — provider defaults. Every field here is a **typed numeric** quota /
/// timeout column (milliseconds), never a prose string, so a client can set a
/// precise value and the server can bound it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderDefaults {
    /// hard ceiling on a single upstream request
    pub request_timeout_ms: u64,
    /// TCP/TLS connect timeout
    pub connect_timeout_ms: u64,
    /// give up when no bytes have arrived for this long
    pub stream_idle_timeout_ms: u64,
    /// SSE keep-alive interval
    pub heartbeat_ms: u64,
}

impl Default for ProviderDefaults {
    fn default() -> Self {
        Self {
            request_timeout_ms: crate::config::REQUEST_TIMEOUT_MS,          // 600_000
            connect_timeout_ms: crate::config::CONNECT_TIMEOUT_MS,          //  30_000
            stream_idle_timeout_ms: crate::config::STREAM_IDLE_TIMEOUT_MS,  // 600_000
            heartbeat_ms: crate::config::SSE_HEARTBEAT_INTERVAL_MS,         //  15_000
        }
    }
}

/// Group 5 — dashboard UI preferences. Pure client comfort; nothing here
/// affects routing. `locale` and `theme` are closed sets so a bad value is a
/// 400 rather than a silently broken dashboard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPreferences {
    /// `light|dark|system`
    pub theme: String,
    /// `en|zh` (the two locale packs the dashboard ships)
    pub locale: String,
    /// rows per page on the logs table
    pub log_page_size: u32,
    /// combo pre-selected in the playground
    pub default_combo: Option<String>,
    /// render the prompt/completion token breakdown
    pub show_token_breakdown: bool,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            locale: "en".into(),
            log_page_size: 50,
            default_combo: None,
            show_token_breakdown: true,
        }
    }
}

/// Group 6 — log retention. Both fields are typed numeric quota columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogRetention {
    /// drop in-memory log entries older than this many days
    pub max_age_days: u32,
    /// hard cap on retained entries before the oldest are evicted
    pub max_entries: u32,
}

impl Default for LogRetention {
    fn default() -> Self {
        Self {
            // Matches the live defaults (history retention / ring size)
            // so a pristine document describes reality.
            max_age_days: 30,
            max_entries: 500,
        }
    }
}


/// Group 7 — runtime limits formerly read-only from config/env. Seeded
/// from boot config until first edit (live_groups), then hot-applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeLimits {
    pub rate_rpm: u64,
    pub rate_min_interval_ms: u64,
    pub rate_concurrent_requests: i64,
    pub rate_max_wait_ms: u64,
    pub thinking_mode: String,
    pub thinking_budget: Option<i64>,
    pub stream_readiness_timeout_ms: u64,
    pub stream_readiness_max_timeout_ms: u64,
    pub disconnect_grace_ms: u64,
}
impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            rate_rpm: crate::config::DEFAULT_RATE_RPM,
            rate_min_interval_ms: crate::config::DEFAULT_RATE_MIN_INTERVAL_MS,
            rate_concurrent_requests: crate::config::DEFAULT_RATE_CONCURRENCY,
            rate_max_wait_ms: crate::config::DEFAULT_RATE_MAX_WAIT_MS,
            thinking_mode: "passthrough".into(),
            thinking_budget: None,
            stream_readiness_timeout_ms: crate::config::STREAM_READINESS_TIMEOUT_MS,
            stream_readiness_max_timeout_ms: crate::config::STREAM_READINESS_MAX_TIMEOUT_MS,
            disconnect_grace_ms: crate::config::DISCONNECT_GRACE_MS,
        }
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Collect every human-readable problem with `settings`. An empty vector means
/// the document is accepted. Each entry names the offending key so a client can
/// fix the exact field.
pub fn validate(settings: &Settings) -> Vec<String> {
    let mut errors = Vec::new();

    let c = &settings.compression_defaults;
    if crate::compression::CompressionMode::parse(&c.default_mode).is_none() {
        errors.push(format!(
            "compression_defaults.default_mode: unknown mode \"{}\" (expected one of off|standard|rtk|lrc; legacy lite/aggressive/ultra accepted)",
            c.default_mode
        ));
    }
    // `ultra_compression_rate` / `ultra_min_score` are deprecated (the ultra
    // engine was removed) and deliberately not validated: an old document
    // carrying an out-of-range value must not poison every later PATCH.
    // The fields are accepted and ignored.
    if !(0..=10_000_000).contains(&c.auto_trigger_tokens) {
        errors.push("compression_defaults.auto_trigger_tokens: must be between 0 and 10000000".into());
    }
    if c.min_message_length > 1_000_000 {
        errors.push("compression_defaults.min_message_length: must be at most 1000000".into());
    }

    let p = &settings.proxy_defaults;
    if !crate::router::combo::is_known_strategy(&p.default_strategy) {
        errors.push(format!(
            "proxy_defaults.default_strategy: unknown strategy \"{}\" (expected one of {})",
            p.default_strategy,
            crate::router::combo::accepted_strategy_names()
        ));
    }
    if p.sticky_session_window_seconds > 86_400 {
        errors.push("proxy_defaults.sticky_session_window_seconds: must be at most 86400".into());
    }
    if let Some(url) = &p.egress_proxy_url {
        let ok = ["http://", "https://", "socks5://", "socks5h://"]
            .iter()
            .any(|scheme| url.starts_with(scheme));
        if !ok {
            errors.push("proxy_defaults.egress_proxy_url: must start with http://, https://, socks5:// or socks5h://".into());
        }
    }

    let d = &settings.provider_defaults;
    check_range(&mut errors, "provider_defaults.request_timeout_ms", d.request_timeout_ms, 1_000, 3_600_000);
    check_range(&mut errors, "provider_defaults.connect_timeout_ms", d.connect_timeout_ms, 1_000, 600_000);
    check_range(&mut errors, "provider_defaults.stream_idle_timeout_ms", d.stream_idle_timeout_ms, 1_000, 3_600_000);
    check_range(&mut errors, "provider_defaults.heartbeat_ms", d.heartbeat_ms, 1_000, 300_000);

    let u = &settings.ui;
    if !["light", "dark", "system"].contains(&u.theme.as_str()) {
        errors.push(format!("ui.theme: unknown theme \"{}\" (expected light|dark|system)", u.theme));
    }
    if !["en", "zh"].contains(&u.locale.as_str()) {
        errors.push(format!("ui.locale: unsupported locale \"{}\" (expected en|zh)", u.locale));
    }
    check_range(&mut errors, "ui.log_page_size", u.log_page_size as u64, 10, 500);

    let r = &settings.log_retention;
    check_range(&mut errors, "log_retention.max_age_days", r.max_age_days as u64, 1, 365);
    check_range(&mut errors, "log_retention.max_entries", r.max_entries as u64, 100, 1_000_000);

    let rl = &settings.runtime_limits;
    check_range(&mut errors, "runtime_limits.rate_rpm", rl.rate_rpm, 1, 100_000);
    check_range(&mut errors, "runtime_limits.rate_min_interval_ms", rl.rate_min_interval_ms, 0, 60_000);
    if !(1..=10_000).contains(&rl.rate_concurrent_requests) {
        errors.push("runtime_limits.rate_concurrent_requests: must be between 1 and 10000".into());
    }
    check_range(&mut errors, "runtime_limits.rate_max_wait_ms", rl.rate_max_wait_ms, 0, 600_000);
    if !["passthrough", "auto", "custom", "adaptive"].contains(&rl.thinking_mode.as_str()) {
        errors.push(format!("runtime_limits.thinking_mode: unknown mode \"{}\" (expected passthrough|auto|custom|adaptive)", rl.thinking_mode));
    }
    if let Some(b) = rl.thinking_budget {
        if !(0..=1_000_000).contains(&b) {
            errors.push("runtime_limits.thinking_budget: must be between 0 and 1000000".into());
        }
    }
    check_range(&mut errors, "runtime_limits.stream_readiness_timeout_ms", rl.stream_readiness_timeout_ms, 0, 3_600_000);
    check_range(&mut errors, "runtime_limits.stream_readiness_max_timeout_ms", rl.stream_readiness_max_timeout_ms, 0, 3_600_000);
    if rl.stream_readiness_max_timeout_ms > 0 && rl.stream_readiness_timeout_ms > rl.stream_readiness_max_timeout_ms {
        errors.push("runtime_limits.stream_readiness_timeout_ms: must not exceed stream_readiness_max_timeout_ms".into());
    }
    check_range(&mut errors, "runtime_limits.disconnect_grace_ms", rl.disconnect_grace_ms, 0, 600_000);

    errors.extend(settings.selection.validate());

    errors
}

fn check_range(errors: &mut Vec<String>, key: &str, value: u64, min: u64, max: u64) {
    if !(min..=max).contains(&value) {
        errors.push(format!("{key}: must be between {min} and {max}"));
    }
}

impl Settings {
    /// Convenience wrapper so callers can validate a document without importing
    /// the free function.
    pub fn validate(&self) -> Vec<String> {
        validate(self)
    }
}

// ---------------------------------------------------------------------------
// HTTP payloads
// ---------------------------------------------------------------------------

/// Deserialize a present-but-nullable patch field: absent → `None`
/// (leave unchanged, via `#[serde(default)]`), explicit `null` →
/// `Some(None)` (clear), value → `Some(Some(value))`. Plain
/// `Option<Option<T>>` cannot express this — serde maps `null` to the
/// outer `None`, so a clear would silently keep the stored value.
fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `PATCH` body: every field optional; only the present ones are applied. A
/// `null` clears an optional field (`default_combo`, `egress_proxy_url`).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SettingsPatch {
    pub compression_defaults: Option<CompressionDefaultsPatch>,
    pub prompt_cache: Option<PromptCachePatch>,
    pub proxy_defaults: Option<ProxyDefaultsPatch>,
    pub provider_defaults: Option<ProviderDefaultsPatch>,
    pub ui: Option<UiPreferencesPatch>,
    pub log_retention: Option<LogRetentionPatch>,
    pub selection: Option<SelectionPatch>,
    pub runtime_limits: Option<RuntimeLimitsPatch>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RuntimeLimitsPatch {
    pub rate_rpm: Option<u64>,
    pub rate_min_interval_ms: Option<u64>,
    pub rate_concurrent_requests: Option<i64>,
    pub rate_max_wait_ms: Option<u64>,
    pub thinking_mode: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub thinking_budget: Option<Option<i64>>,
    pub stream_readiness_timeout_ms: Option<u64>,
    pub stream_readiness_max_timeout_ms: Option<u64>,
    pub disconnect_grace_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SelectionPatch {
    pub mode: Option<String>,
    pub affinity_ttl_seconds: Option<u64>,
    pub break_headroom_threshold: Option<f64>,
    pub hysteresis: Option<f64>,
    pub cache_groups: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CompressionDefaultsPatch {
    pub enabled: Option<bool>,
    pub default_mode: Option<String>,
    pub auto_trigger_tokens: Option<i64>,
    pub min_message_length: Option<usize>,
    pub ultra_compression_rate: Option<f64>,
    pub ultra_min_score: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct PromptCachePatch {
    pub strip_historical_reasoning: Option<bool>,
    pub preserve_system_prompt: Option<bool>,
    pub cache_tool_definitions: Option<bool>,
    pub cache_system_prompts: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProxyDefaultsPatch {
    pub default_strategy: Option<String>,
    pub sticky_session_window_seconds: Option<u64>,
    #[serde(default, deserialize_with = "double_option")]
    pub egress_proxy_url: Option<Option<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProviderDefaultsPatch {
    pub request_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub stream_idle_timeout_ms: Option<u64>,
    pub heartbeat_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct UiPreferencesPatch {
    pub theme: Option<String>,
    pub locale: Option<String>,
    pub log_page_size: Option<u32>,
    #[serde(default, deserialize_with = "double_option")]
    pub default_combo: Option<Option<String>>,
    pub show_token_breakdown: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LogRetentionPatch {
    pub max_age_days: Option<u32>,
    pub max_entries: Option<u32>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn store(state: &AppState) -> SettingsStore {
    SettingsStore::new(&state.config.data_dir)
}

fn bad_request(message: String) -> Response {
    (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "error": message })))
        .into_response()
}

/// `GET /v1/settings` — the persisted document with every secret masked.
pub async fn get_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut settings = store(&state).load();
    seed_inert_groups(&state, &mut settings);
    (StatusCode::OK, axum::Json(view(&settings))).into_response()
}

/// `GET /v1/settings/document` — the persisted settings document, in the shape
/// `PATCH /v1/settings` accepts.
///
/// `GET /v1/settings` answers the runtime rate/thinking configuration instead
/// (`state.config`), and `SettingsPatch` ignores those fields, so a client
/// cannot read that response back into a patch. This route exists so a form can
/// be rendered from the same document it saves.
pub async fn settings_document(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut settings = store(&state).load();
    seed_inert_groups(&state, &mut settings);
    (StatusCode::OK, axum::Json(view(&settings))).into_response()
}

/// `PATCH /v1/settings` — merge the supplied fields into the persisted
/// document. Unknown keys are ignored (serde default), present-but-invalid
/// values are rejected with a 400 before anything is written.
pub async fn patch_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let patch: SettingsPatch = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => return bad_request(format!("invalid JSON body: {e}")),
    };
    // Serialise the whole read-modify-write: without the lock two concurrent
    // PATCHes merge onto the same base and the second write drops the first.
    let _guard = super::settings_store::write_lock().await;

    // Validate the *result*, not just the patch: merge first onto a scratch
    // copy so a patch cannot produce an internally inconsistent document.
    let mut next = store(&state).load();
    if let Some(c) = &patch.compression_defaults {
        // ultra_* belong to the removed ultra engine. Reject *changing*
        // them (that would be a silent no-op), but accept a GET→PATCH
        // round-trip that carries the stored values back unchanged.
        let changed = c
            .ultra_compression_rate
            .is_some_and(|v| (v - next.compression_defaults.ultra_compression_rate).abs() > f64::EPSILON)
            || c.ultra_min_score
                .is_some_and(|v| (v - next.compression_defaults.ultra_min_score).abs() > f64::EPSILON);
        if changed {
            return bad_request(
                "compression_defaults.ultra_* belong to the removed ultra engine and have no effect; omit them"
                    .into(),
            );
        }
    }
    seed_inert_groups(&state, &mut next);
    if let Err(e) = apply_patch(&mut next, &patch) {
        return bad_request(e);
    }
    mark_patched_groups(&mut next, &patch);
    next.updated_at_ms = crate::server::security::now_ms();

    let errors = validate(&next);
    if !errors.is_empty() {
        return bad_request(errors.join("; "));
    }

    match store(&state).replace(next) {
        Ok(saved) => {
            refresh_selection_config(&state, &saved);
            state.audit("settings.patch", "settings document patched", true);
            (StatusCode::OK, axum::Json(view(&saved))).into_response()
        }
        Err(e) => {
            state.audit("settings.patch", "persist failed", false);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    }
}

/// `POST /v1/settings` — replace the whole document. The body is a complete
/// `Settings`; absent groups fall back to their defaults.
pub async fn replace_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut incoming: Settings = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => return bad_request(format!("invalid JSON body: {e}")),
    };
    // A full-document replace is an explicit statement of every group,
    // so all of them go live with the supplied values.
    incoming.mark_all_groups_live();

    let _guard = super::settings_store::write_lock().await;

    // A full replace built from a GET response carries the masked egress
    // URL; that mask means "keep the stored secret", not a new credential.
    let stored = store(&state).load();
    match resolve_masked_proxy_url(
        incoming.proxy_defaults.egress_proxy_url.take(),
        stored.proxy_defaults.egress_proxy_url.as_deref(),
    ) {
        Ok(resolved) => incoming.proxy_defaults.egress_proxy_url = resolved,
        Err(e) => return bad_request(e),
    }

    let errors = validate(&incoming);
    if !errors.is_empty() {
        return bad_request(errors.join("; "));
    }

    match store(&state).replace(incoming) {
        Ok(saved) => {
            refresh_selection_config(&state, &saved);
            state.audit("settings.replace", "settings document replaced", true);
            (StatusCode::OK, axum::Json(view(&saved))).into_response()
        }
        Err(e) => {
            state.audit("settings.replace", "persist failed", false);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    }
}

/// Merge `patch` into `settings`. Errors are caller errors (400): a masked
/// egress placeholder that does not match the stored secret, or an unknown
/// `selection.mode` — silently keeping the old mode would report success for
/// an edit that never happened.
fn apply_patch(settings: &mut Settings, patch: &SettingsPatch) -> Result<(), String> {
    if let Some(p) = &patch.compression_defaults {
        let c = &mut settings.compression_defaults;
        if let Some(v) = p.enabled { c.enabled = v; }
        if let Some(ref v) = p.default_mode { c.default_mode = v.clone(); }
        if let Some(v) = p.auto_trigger_tokens { c.auto_trigger_tokens = v; }
        if let Some(v) = p.min_message_length { c.min_message_length = v; }
        if let Some(v) = p.ultra_compression_rate { c.ultra_compression_rate = v; }
        if let Some(v) = p.ultra_min_score { c.ultra_min_score = v; }
    }
    if let Some(p) = &patch.prompt_cache {
        let c = &mut settings.prompt_cache;
        if let Some(v) = p.strip_historical_reasoning { c.strip_historical_reasoning = v; }
        if let Some(v) = p.preserve_system_prompt { c.preserve_system_prompt = v; }
        if let Some(v) = p.cache_tool_definitions { c.cache_tool_definitions = v; }
        if let Some(v) = p.cache_system_prompts { c.cache_system_prompts = v; }
    }
    if let Some(p) = &patch.proxy_defaults {
        let c = &mut settings.proxy_defaults;
        if let Some(ref v) = p.default_strategy { c.default_strategy = v.clone(); }
        if let Some(v) = p.sticky_session_window_seconds { c.sticky_session_window_seconds = v; }
        // `Some(None)` is the explicit "clear this credential" signal. A
        // masked value round-tripped from a GET keeps the stored secret.
        if let Some(v) = p.egress_proxy_url.clone() {
            c.egress_proxy_url =
                resolve_masked_proxy_url(v, c.egress_proxy_url.as_deref())?;
        }
    }
    if let Some(p) = &patch.provider_defaults {
        let c = &mut settings.provider_defaults;
        if let Some(v) = p.request_timeout_ms { c.request_timeout_ms = v; }
        if let Some(v) = p.connect_timeout_ms { c.connect_timeout_ms = v; }
        if let Some(v) = p.stream_idle_timeout_ms { c.stream_idle_timeout_ms = v; }
        if let Some(v) = p.heartbeat_ms { c.heartbeat_ms = v; }
    }
    if let Some(p) = &patch.ui {
        let c = &mut settings.ui;
        if let Some(ref v) = p.theme { c.theme = v.clone(); }
        if let Some(ref v) = p.locale { c.locale = v.clone(); }
        if let Some(v) = p.log_page_size { c.log_page_size = v; }
        if let Some(v) = p.default_combo.clone() { c.default_combo = v; }
        if let Some(v) = p.show_token_breakdown { c.show_token_breakdown = v; }
    }
    if let Some(p) = &patch.log_retention {
        let c = &mut settings.log_retention;
        if let Some(v) = p.max_age_days { c.max_age_days = v; }
        if let Some(v) = p.max_entries { c.max_entries = v; }
    }
    if let Some(p) = &patch.runtime_limits {
        let c = &mut settings.runtime_limits;
        if let Some(v) = p.rate_rpm { c.rate_rpm = v; }
        if let Some(v) = p.rate_min_interval_ms { c.rate_min_interval_ms = v; }
        if let Some(v) = p.rate_concurrent_requests { c.rate_concurrent_requests = v; }
        if let Some(v) = p.rate_max_wait_ms { c.rate_max_wait_ms = v; }
        if let Some(ref v) = p.thinking_mode { c.thinking_mode = v.clone(); }
        if let Some(v) = p.thinking_budget { c.thinking_budget = v; }
        if let Some(v) = p.stream_readiness_timeout_ms { c.stream_readiness_timeout_ms = v; }
        if let Some(v) = p.stream_readiness_max_timeout_ms { c.stream_readiness_max_timeout_ms = v; }
        if let Some(v) = p.disconnect_grace_ms { c.disconnect_grace_ms = v; }
    }
    if let Some(p) = &patch.selection {
        let c = &mut settings.selection;
        if let Some(ref v) = p.mode {
            match crate::router::selection::SelectionMode::parse(v) {
                Some(mode) => c.mode = mode,
                None => {
                    return Err(format!(
                        "selection.mode: unknown mode \"{v}\" (expected smart|headroom|round-robin)"
                    ))
                }
            }
        }
        if let Some(v) = p.affinity_ttl_seconds { c.affinity_ttl_seconds = v; }
        if let Some(v) = p.break_headroom_threshold { c.break_headroom_threshold = v; }
        if let Some(v) = p.hysteresis { c.hysteresis = v; }
        if let Some(ref v) = p.cache_groups { c.cache_groups = v.clone(); }
    }
    Ok(())
}
/// Seed every not-yet-live group from the live runtime. This is the
/// migration for documents edited while these groups were inert (and
/// for pristine documents): their stored values are old built-in
/// defaults the operator never opted into, so they are replaced with
/// what is actually in force before the document is shown or edited.
/// Seeding does not mark a group live — runtime stays in charge until
/// the operator edits that group — so editing one group never flips
/// the others, and a later env/toml change still wins for groups the
/// operator has never touched.
pub fn seed_inert_groups(state: &AppState, doc: &mut Settings) {
    if !doc.group_live("provider_defaults") {
        let timeouts = state.effective_timeouts();
        doc.provider_defaults.request_timeout_ms = timeouts.request_ms;
        doc.provider_defaults.connect_timeout_ms = timeouts.connect_ms;
        doc.provider_defaults.stream_idle_timeout_ms = timeouts.stream_idle_ms;
        doc.provider_defaults.heartbeat_ms = timeouts.heartbeat_ms;
    }
    if !doc.group_live("compression_defaults") || !doc.group_live("prompt_cache") {
        if let Ok(c) = state.compression_config.read() {
            if !doc.group_live("compression_defaults") {
                doc.compression_defaults.enabled = c.enabled;
                doc.compression_defaults.default_mode =
                    c.default_mode.as_str().to_string();
                doc.compression_defaults.auto_trigger_tokens = c.auto_trigger_tokens;
                doc.compression_defaults.min_message_length = c.min_message_length;
            }
            if !doc.group_live("prompt_cache") {
                doc.prompt_cache.preserve_system_prompt = c.preserve_system_prompt;
            }
        }
    }
    if !doc.group_live("prompt_cache") {
        doc.prompt_cache.strip_historical_reasoning =
            state.config.strip_historical_reasoning;
        // Both toggles are new behaviour with no runtime source; off is
        // what has actually been happening.
        doc.prompt_cache.cache_tool_definitions = false;
        doc.prompt_cache.cache_system_prompts = false;
    }
    if !doc.group_live("proxy_defaults") {
        doc.proxy_defaults.default_strategy = "priority".into();
        // Sticky 0 = no Routing override, so activating this group
        // (e.g. by editing the strategy) leaves the selection group's
        // affinity pin lifetime in charge instead of freezing a copy
        // of it here that later affinity edits could not move.
        doc.proxy_defaults.sticky_session_window_seconds = 0;
        doc.proxy_defaults.egress_proxy_url = None;
    }
    if !doc.group_live("runtime_limits") {
        let c = &state.config;
        doc.runtime_limits = RuntimeLimits {
            rate_rpm: c.rate_rpm,
            rate_min_interval_ms: c.rate_min_interval_ms,
            rate_concurrent_requests: c.rate_concurrent_requests,
            rate_max_wait_ms: c.rate_max_wait_ms,
            thinking_mode: c.thinking_mode.clone(),
            thinking_budget: c.thinking_budget,
            stream_readiness_timeout_ms: c.readiness_timeout_ms,
            stream_readiness_max_timeout_ms: c.readiness_max_timeout_ms,
            disconnect_grace_ms: c.disconnect_grace_ms,
        };
    }
    if !doc.group_live("log_retention") {
        doc.log_retention.max_age_days =
            u32::try_from(state.history.stats().retention_days).unwrap_or(30);
        doc.log_retention.max_entries =
            u32::try_from(state.request_log_capacity()).unwrap_or(500);
    }
}

/// Mark the groups a PATCH actually touched as live: that edit is the
/// operator opting into the group (its other fields were just seeded
/// from the runtime, so activation itself changes nothing else).
fn mark_patched_groups(doc: &mut Settings, patch: &SettingsPatch) {
    if patch.compression_defaults.is_some() {
        doc.mark_group_live("compression_defaults");
    }
    if patch.prompt_cache.is_some() {
        doc.mark_group_live("prompt_cache");
    }
    if patch.proxy_defaults.is_some() {
        doc.mark_group_live("proxy_defaults");
    }
    if patch.provider_defaults.is_some() {
        doc.mark_group_live("provider_defaults");
    }
    if patch.log_retention.is_some() {
        doc.mark_group_live("log_retention");
    }
    if patch.runtime_limits.is_some() {
        doc.mark_group_live("runtime_limits");
    }
}

fn refresh_selection_config(state: &AppState, settings: &Settings) {
    // Publish the whole document: selection, provider timeouts and every
    // other wired group read from the live copy, not just selection.
    state.refresh_settings(settings);
}

#[cfg(test)]
mod settings_patch_tests {
    use super::*;

    fn patch(json: serde_json::Value) -> SettingsPatch {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn unknown_selection_mode_is_rejected_not_silently_kept() {
        let mut doc = Settings::default();
        let err = apply_patch(
            &mut doc,
            &patch(serde_json::json!({"selection": {"mode": "banana"}})),
        )
        .unwrap_err();
        assert!(err.contains("selection.mode"), "unexpected error: {err}");
        // A known mode still applies.
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"selection": {"mode": "round-robin"}})),
        )
        .unwrap();
        assert_eq!(
            doc.selection.mode,
            crate::router::selection::SelectionMode::RoundRobin
        );
    }

    #[test]
    fn masked_egress_patch_keeps_stored_secret_and_null_clears() {
        let mut doc = Settings::default();
        doc.proxy_defaults.egress_proxy_url =
            Some("http://user:s3cr3t@proxy.internal:8080".into());
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({
                "proxy_defaults": {"egress_proxy_url": "http://user:****@proxy.internal:8080"}
            })),
        )
        .unwrap();
        assert_eq!(
            doc.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://user:s3cr3t@proxy.internal:8080")
        );
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"proxy_defaults": {"egress_proxy_url": null}})),
        )
        .unwrap();
        assert_eq!(doc.proxy_defaults.egress_proxy_url, None);
    }

    #[test]
    fn runtime_limits_patch_and_validation() {
        let mut doc = Settings::default();
        apply_patch(&mut doc, &patch(serde_json::json!({
            "runtime_limits": {"rate_rpm": 120, "thinking_mode": "auto", "thinking_budget": 4096}
        }))).unwrap();
        assert_eq!(doc.runtime_limits.rate_rpm, 120);
        assert!(validate(&doc).is_empty(), "{:?}", validate(&doc));
        // null clears the budget
        apply_patch(&mut doc, &patch(serde_json::json!({
            "runtime_limits": {"thinking_budget": null}
        }))).unwrap();
        assert_eq!(doc.runtime_limits.thinking_budget, None);
        doc.runtime_limits.rate_rpm = 0;
        doc.runtime_limits.thinking_mode = "banana".into();
        doc.runtime_limits.stream_readiness_timeout_ms = 200_000;
        let errors = validate(&doc);
        assert!(errors.iter().any(|e| e.contains("rate_rpm")), "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("thinking_mode")), "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("stream_readiness")), "{errors:?}");
    }

    #[test]
    fn deprecated_ultra_fields_no_longer_fail_validation() {
        let mut doc = Settings::default();
        doc.compression_defaults.ultra_compression_rate = 42.0;
        doc.compression_defaults.ultra_min_score = -1.0;
        assert!(validate(&doc).is_empty(), "{:?}", validate(&doc));
    }
}

#[cfg(test)]
mod live_group_tests {
    use super::*;

    #[test]
    fn legacy_document_has_no_live_groups() {
        // A document written before live_groups existed: edited, but
        // none of the formerly-inert groups may be in force.
        let doc: Settings = serde_json::from_str(
            r#"{"updated_at_ms": 123, "log_retention": {"max_age_days": 7, "max_entries": 10000}}"#,
        )
        .unwrap();
        assert_eq!(doc.updated_at_ms, 123);
        for group in LIVE_GROUPS {
            assert!(!doc.group_live(group), "{group} must start inert");
        }
    }

    #[test]
    fn patch_marks_only_touched_groups_live() {
        let mut doc = Settings::default();
        let patch: SettingsPatch =
            serde_json::from_str(r#"{"selection": {"affinity_ttl_seconds": 60}}"#).unwrap();
        mark_patched_groups(&mut doc, &patch);
        assert!(doc.live_groups.is_empty(), "selection needs no marker");

        let patch: SettingsPatch =
            serde_json::from_str(r#"{"provider_defaults": {"request_timeout_ms": 30000}}"#)
                .unwrap();
        mark_patched_groups(&mut doc, &patch);
        assert!(doc.group_live("provider_defaults"));
        assert!(!doc.group_live("log_retention"));
        assert!(!doc.group_live("proxy_defaults"));
    }
}
