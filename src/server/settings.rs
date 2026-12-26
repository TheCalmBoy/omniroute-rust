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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Document schema stamp; written on every save.
    #[serde(default = "default_settings_schema_version")]
    pub schema_version: u32,
    pub compression_defaults: CompressionDefaults,
    pub prompt_cache: PromptCache,
    pub proxy_defaults: ProxyDefaults,
    pub provider_defaults: ProviderDefaults,
    pub ui: UiPreferences,
    pub log_retention: LogRetention,
    pub runtime_limits: RuntimeLimits,
    pub security: SecuritySettings,
    /// Built-in OpenCode free-lane opt-in. `enabled: None` = never chosen:
    /// grandfathering (prior use) or the default-off prompt decides.
    #[serde(default)]
    pub free_lane: FreeLaneSettings,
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

fn default_settings_schema_version() -> u32 {
    1
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: default_settings_schema_version(),
            compression_defaults: CompressionDefaults::default(),
            prompt_cache: PromptCache::default(),
            proxy_defaults: ProxyDefaults::default(),
            provider_defaults: ProviderDefaults::default(),
            ui: UiPreferences::default(),
            log_retention: LogRetention::default(),
            runtime_limits: RuntimeLimits::default(),
            security: SecuritySettings::default(),
            free_lane: FreeLaneSettings::default(),
            selection: crate::router::selection::SelectionConfig::default(),
            updated_at_ms: 0,
            live_groups: Vec::new(),
        }
    }
}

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

    pub fn effective_egress_proxy_url(&self) -> Option<&str> {
        if !self.group_live("proxy_defaults") {
            return None;
        }
        self.proxy_defaults
            .egress_proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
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
            heartbeat_ms: crate::config::SSE_HEARTBEAT_INTERVAL_MS,         //  5_000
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
    /// `en` only (English-only; stored zh migrates to en at load,
    /// new non-en writes are rejected)
    pub locale: String,
    /// rows per page on the logs table
    pub log_page_size: u32,
    /// combo pre-selected in the playground
    pub default_combo: Option<String>,
    /// render the prompt/completion token breakdown
    pub show_token_breakdown: bool,
    /// Named compression recipes saved from the dashboard. Backend-owned
    /// so web and desktop share them; only appearance stays browser-local.
    #[serde(default)]
    pub compression_presets: Vec<CompressionPreset>,
    /// Sidebar item ids the operator hid.
    #[serde(default)]
    pub hidden_nav: Vec<String>,
    /// Sidebar item ids pinned to the top.
    #[serde(default)]
    pub shell_pins: Vec<String>,
}

/// One named compression recipe: the dashboard form state, stored
/// verbatim (the gateway never applies it directly — applying a preset
/// fills the form and Save persists the real compression config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompressionPreset {
    pub name: String,
    pub settings: serde_json::Value,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            locale: "en".into(),
            log_page_size: 50,
            default_combo: None,
            show_token_breakdown: true,
            compression_presets: Vec::new(),
            hidden_nav: Vec::new(),
            shell_pins: Vec::new(),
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

/// Security-sensitive settings. `cors_allowed_origins` lists browser
/// origins explicitly allowed to call this gateway cross-origin —
/// reads and state-changing requests, including on the session
/// cookie. Same-origin always works; loopback dev origins may read
/// and use an explicit API credential without listing, but need
/// listing to ride the session cookie.
/// Empty (the default) means no other origin. There is deliberately no
/// allow-any value: `*` is rejected by validation. Changing this list
/// requires password re-confirmation, and it is stripped on import
/// (backup restore / TypeScript import) so an imported document cannot
/// widen browser access to this gateway.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecuritySettings {
    pub cors_allowed_origins: Vec<String>,
    /// Show full provider API keys on account cards instead of masked
    /// values. Off by default; even when on, full keys are only sent to
    /// an operator session, never to an admin/master API key.
    pub show_full_api_keys: bool,
}

/// Built-in free-lane opt-in (backend-owned, shared by GUI and web: only
/// appearance may be browser-local). The lane egresses to opencode.ai, a
/// provider the operator never added, so it stays off until `enabled` is
/// explicitly true here (or pinned by env/TOML, or grandfathered from
/// prior use — see `opencode_free::resolve_opt_in`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FreeLaneSettings {
    /// `None` = no explicit choice yet; `Some(false)` = opted out (never
    /// grandfathered back on).
    pub enabled: Option<bool>,
}

/// Normalize one CORS origin (`scheme://host[:port]`), or `None` when it is
/// not a plain http(s) origin. Paths, queries, fragments, userinfo and the
/// allow-any `*` are all rejected: an origin is exactly scheme, host, port.
pub fn normalize_cors_origin(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('/');
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if rest.is_empty()
        || rest.contains(['/', '?', '#', '@', '*', ' ', '\\'])
    {
        return None;
    }
    // Split host and port, keeping bracketed IPv6 hosts intact.
    let (host, port) = if let Some(end) = rest.strip_prefix('[').and_then(|r| r.find(']')) {
        let host = &rest[..end + 2];
        match &rest[end + 2..] {
            "" => (host, None),
            p => (host, Some(p.strip_prefix(':')?)),
        }
    } else {
        match rest.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                (host, Some(port))
            }
            _ => (rest, None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(p) => {
            let n: u32 = p.parse().ok()?;
            if n == 0 || n > 65_535 {
                return None;
            }
            // A default port names the same origin as no port.
            if (scheme == "http" && n == 80) || (scheme == "https" && n == 443) {
                None
            } else {
                Some(n)
            }
        }
        None => None,
    };
    let host = host.to_ascii_lowercase();
    Some(match port {
        Some(n) => format!("{scheme}://{host}:{n}"),
        None => format!("{scheme}://{host}"),
    })
}

/// True for localhost / loopback origins (any port): local development
/// front-ends. These are allowed by default; everything else must be
/// listed explicitly.
pub fn is_local_dev_origin(normalized: &str) -> bool {
    let Some((_, rest)) = normalized.split_once("://") else {
        return false;
    };
    let host = if rest.starts_with('[') {
        rest.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        rest.split(':').next().unwrap_or("")
    };
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .map(crate::is_loopback_ip)
            .unwrap_or(false)
}

/// Trim sidebar id lists (`hidden_nav`/`shell_pins`) and drop blank
/// entries: a whitespace-only id passed validation (`is_empty` only
/// rejects `""`) and a padded id never matches a nav item, so blank
/// entries clear like blank CORS origins instead of persisting.
pub(crate) fn normalize_nav_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Trim compression preset names in place. Validation already judges
/// the trimmed name (blank rejected, duplicates compared trimmed +
/// lowercased), but the padded form was stored: the dashboard's
/// replace check compares the trimmed input against stored names, so
/// a padded preset could never be replaced — re-saving its name kept
/// both entries and failed as a duplicate. Blank names stay blank
/// here so validation still rejects them instead of silently
/// dropping the preset's settings.
pub(crate) fn normalize_preset_names(presets: &mut [CompressionPreset]) {
    for preset in presets {
        preset.name = preset.name.trim().to_string();
    }
}

/// Built-in compression preset names (dashboard_assets/app.js
/// PRESETS), compared trimmed + lowercased like duplicate names.
pub(crate) fn is_builtin_preset_name(name: &str) -> bool {
    matches!(
        name.trim().to_lowercase().as_str(),
        "off" | "safe" | "balanced" | "strong" | "max"
    )
}

/// Stored-value repair for custom presets named like a built-in,
/// created before `validate` rejected them (the dashboard always
/// blocked them; the API did not). Renaming to `"<name> (custom)"`
/// — numbered on collision — preserves the preset's settings and
/// unblocks unrelated saves, mirroring the stored locale/strategy
/// migrations; dropping it would lose user data, and leaving it
/// poisons every whole-document save until deleted. Load and
/// backup-restore migration only: write paths still validate, so
/// no new built-in-named preset can be created. Returns
/// `(old, new)` per rename for the caller's warning.
pub(crate) fn rename_stored_builtin_presets(
    names: &mut [&mut String],
) -> Vec<(String, String)> {
    let mut taken: std::collections::HashSet<String> =
        names.iter().map(|name| name.trim().to_lowercase()).collect();
    let mut renames = Vec::new();
    for name in names.iter_mut() {
        if !is_builtin_preset_name(name) {
            continue;
        }
        let base = name.trim().to_string();
        let mut candidate = format!("{base} (custom)");
        let mut suffix = 2;
        while taken.contains(&candidate.to_lowercase()) {
            candidate = format!("{base} (custom {suffix})");
            suffix += 1;
        }
        taken.insert(candidate.to_lowercase());
        renames.push((base, candidate.clone()));
        **name = candidate;
    }
    renames
}

/// Trim `selection.cache_groups` connection ids and group labels.
/// Lookup is exact (`SelectionConfig::group_of` by account key, label
/// equality for affinity), so a padded id never grouped anything and
/// a padded label formed its own one-account group instead of
/// joining the label it names. Blank ids/labels stay blank so
/// validation still rejects them; two ids that trim to the same
/// connection with different labels are an error rather than an
/// arbitrary HashMap-order winner.
pub(crate) fn normalize_cache_groups(
    groups: &std::collections::HashMap<String, String>,
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut out = std::collections::HashMap::new();
    let mut keys: Vec<&String> = groups.keys().collect();
    keys.sort();
    for key in keys {
        let id = key.trim().to_string();
        let label = groups[key].trim().to_string();
        match out.get(&id) {
            Some(existing) if *existing != label => {
                return Err(format!(
                    "selection.cache_groups: duplicate connection id \"{id}\" after trimming whitespace"
                ));
            }
            Some(_) => {}
            None => {
                out.insert(id, label);
            }
        }
    }
    Ok(out)
}

/// Stored-value variant for load: blank entries drop (a blank label
/// would group its accounts under `""`), and on a trim collision the
/// exact unpadded id wins — it is the entry exact lookup actually
/// applied, the padded twin was inert — with raw-key order breaking
/// remaining ties deterministically.
pub(crate) fn normalize_stored_cache_groups(
    groups: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    let mut entries: Vec<(&String, &String)> = groups.iter().collect();
    entries.sort_by(|a, b| {
        (a.0.trim() != a.0.as_str(), a.0).cmp(&(b.0.trim() != b.0.as_str(), b.0))
    });
    let mut out = std::collections::HashMap::new();
    for (key, label) in entries {
        let (id, label) = (key.trim(), label.trim());
        if !id.is_empty() && !label.is_empty() {
            out.entry(id.to_string())
                .or_insert_with(|| label.to_string());
        }
    }
    out
}

/// Normalize, de-duplicate and sort an origin list; `Err` names the first
/// invalid entry.
pub fn normalize_cors_origins(origins: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for raw in origins {
        if raw.trim().is_empty() {
            continue;
        }
        let Some(origin) = normalize_cors_origin(raw) else {
            return Err(format!(
                "security.cors_allowed_origins: invalid origin {raw:?} (expected scheme://host[:port]; allow-any is not supported)"
            ));
        };
        if !out.contains(&origin) {
            out.push(origin);
        }
    }
    out.sort();
    Ok(out)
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
    if let Some(error) = crate::router::combo::strategy_write_error(&p.default_strategy) {
        errors.push(format!("proxy_defaults.default_strategy: {error}"));
    }
    if p.sticky_session_window_seconds > 86_400 {
        errors.push("proxy_defaults.sticky_session_window_seconds: must be at most 86400".into());
    }
    if let Some(url) = &p.egress_proxy_url {
        // Full proxy-URL validation, not prefix-only: "http://" alone
        // or a hostless/masked value must not save.
        if let Err(e) = crate::server::providers_admin::validate_proxy_url_of(Some(url)) {
            errors.push(format!("proxy_defaults.egress_proxy_url: {e}"));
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
    if u.locale != "en" {
        errors.push(format!("ui.locale: unsupported locale \"{}\" (expected en; the dashboard is English-only)", u.locale));
    }
    check_range(&mut errors, "ui.log_page_size", u.log_page_size as u64, 10, 500);
    if u.compression_presets.len() > 50 {
        errors.push("ui.compression_presets: at most 50 presets".into());
    }
    let mut preset_names = std::collections::HashSet::new();
    for preset in &u.compression_presets {
        let name = preset.name.trim();
        if name.is_empty()
            || crate::validate_stored_name("ui.compression_presets name", name, 60).is_err()
        {
            errors.push("ui.compression_presets: name must be 1-60 characters without control characters".into());
        }
        // Mirror the dashboard's save-time block: a custom preset may
        // not reuse a built-in preset's name (Off/Safe/Balanced/
        // Strong/Max in dashboard_assets/app.js PRESETS). The custom
        // id is namespaced (`custom:<name>`), so it never overrides
        // the built-in — it only renders as a second, ambiguous card
        // with the same label, and the dashboard then refuses to
        // re-save/replace it. Rejecting here closes the API/import
        // path the dashboard check cannot see.
        if is_builtin_preset_name(name) {
            errors.push(format!(
                "ui.compression_presets: \"{name}\" is a built-in preset name — pick another"
            ));
        }
        if !preset_names.insert(name.to_lowercase()) {
            errors.push(format!("ui.compression_presets: duplicate name \"{name}\""));
        }
        if !preset.settings.is_object() {
            errors.push(format!("ui.compression_presets: \"{name}\" settings must be an object"));
        } else if serde_json::to_string(&preset.settings).map(|v| v.len()).unwrap_or(usize::MAX) > 16_384 {
            errors.push(format!("ui.compression_presets: \"{name}\" settings too large"));
        }
    }
    for (key, ids) in [("ui.hidden_nav", &u.hidden_nav), ("ui.shell_pins", &u.shell_pins)] {
        if ids.len() > 200 || ids.iter().any(|id| id.is_empty() || id.chars().count() > 128) {
            errors.push(format!("{key}: at most 200 ids of 1-128 characters"));
        }
    }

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

    if let Err(e) = normalize_cors_origins(&settings.security.cors_allowed_origins) {
        errors.push(e);
    }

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
#[serde(default, deny_unknown_fields)]
pub struct SettingsPatch {
    pub compression_defaults: Option<CompressionDefaultsPatch>,
    pub prompt_cache: Option<PromptCachePatch>,
    pub proxy_defaults: Option<ProxyDefaultsPatch>,
    pub provider_defaults: Option<ProviderDefaultsPatch>,
    pub ui: Option<UiPreferencesPatch>,
    pub log_retention: Option<LogRetentionPatch>,
    pub selection: Option<SelectionPatch>,
    pub runtime_limits: Option<RuntimeLimitsPatch>,
    pub security: Option<SecurityPatch>,
    pub free_lane: Option<FreeLanePatch>,
    /// Password re-confirmation for sensitive changes (currently: changing
    /// `security.cors_allowed_origins`). Never persisted.
    pub current_password: Option<String>,
    /// Groups to un-freeze: remove from live_groups so env/toml/runtime
    /// wins again for that group.
    pub unfreeze_groups: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FreeLanePatch {
    /// `true` opts in, `false` opts out, explicit `null` clears back to
    /// no-choice (grandfathering/default decides again).
    #[serde(default, deserialize_with = "double_option")]
    pub enabled: Option<Option<bool>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityPatch {
    pub cors_allowed_origins: Option<Vec<String>>,
    pub show_full_api_keys: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
pub struct SelectionPatch {
    pub mode: Option<String>,
    pub affinity_ttl_seconds: Option<u64>,
    pub break_headroom_threshold: Option<f64>,
    pub hysteresis: Option<f64>,
    pub cache_groups: Option<std::collections::HashMap<String, String>>,
    pub provider_modes: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompressionDefaultsPatch {
    pub enabled: Option<bool>,
    pub default_mode: Option<String>,
    pub auto_trigger_tokens: Option<i64>,
    pub min_message_length: Option<usize>,
    pub ultra_compression_rate: Option<f64>,
    pub ultra_min_score: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PromptCachePatch {
    pub strip_historical_reasoning: Option<bool>,
    pub preserve_system_prompt: Option<bool>,
    pub cache_tool_definitions: Option<bool>,
    pub cache_system_prompts: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyDefaultsPatch {
    pub default_strategy: Option<String>,
    pub sticky_session_window_seconds: Option<u64>,
    #[serde(default, deserialize_with = "double_option")]
    pub egress_proxy_url: Option<Option<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderDefaultsPatch {
    pub request_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub stream_idle_timeout_ms: Option<u64>,
    pub heartbeat_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferencesPatch {
    pub theme: Option<String>,
    pub locale: Option<String>,
    pub log_page_size: Option<u32>,
    #[serde(default, deserialize_with = "double_option")]
    pub default_combo: Option<Option<String>>,
    pub show_token_breakdown: Option<bool>,
    pub compression_presets: Option<Vec<CompressionPreset>>,
    pub hidden_nav: Option<Vec<String>>,
    pub shell_pins: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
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

/// True when full provider API keys may be sent to this caller: the
/// operator turned the setting on *and* this request carries an operator
/// session (or the unconfigured local-dev default). Admin/master API
/// keys always see masked keys.
pub fn show_full_api_keys(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    crate::server::auth::require_operator(state, headers, "full API keys").is_ok()
        && store(state).load().security.show_full_api_keys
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

/// The settings writer choke (Eli BLOCK9): take the restore
/// writer gate and recheck the management proof captured
/// before authorization inside it. Callers hold the returned
/// guard across the whole load-merge-gate-replace-refresh
/// section, so a credential revoked/evicted (or an open-dev
/// default closed) while the write queued on the settings
/// write lock, the gate-apply lock, or this gate refuses
/// instead of landing, and a restore cannot interleave
/// between the merge base load and the replace — the queued
/// write merges onto the restored document, never overwrites
/// it with a stale merge. `Err(resp)` is the stale-proof 401;
/// nothing was read or written under it.
fn acquire_settings_writer_gate(
    state: &Arc<AppState>,
    proof: Option<crate::server::auth::CredentialProof>,
    audit_action: &str,
) -> Result<crate::server::backup::RestoreWriterGuard, Response> {
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(state))
    else {
        state.audit(
            audit_action,
            "stale credential proof refused; settings unchanged",
            false,
        );
        return Err((
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({
                "error": "credential is no longer current; log in again and retry",
            })),
        )
            .into_response());
    };
    Ok(writer_gate)
}

/// Apply a settings replace, rechecking a reconfirm proof
/// atomically when one was required. `Err(resp)` is the stale
/// proof refusal; nothing was saved. `None` means no reconfirm
/// was required (the CORS allowlist did not change); a CORS
/// change under the open-dev default carries an explicit
/// OpenDev proof (Eli BLOCK8), rechecked inside the writer
/// gate like the session proof — previously it fell into the
/// ungated `None` arm and could widen CORS after the default
/// closed during a restore. Since Eli BLOCK9 the handlers
/// already hold the writer gate (see
/// [`acquire_settings_writer_gate`]) across load-merge-replace,
/// so the reconfirm recheck here re-enters it on the same
/// thread and the `None` arm is gated by the caller's guard.
fn replace_with_proof(
    state: &Arc<AppState>,
    proof: Option<crate::server::auth::CredentialProof>,
    next: Settings,
) -> Result<Result<Settings, String>, Response> {
    match proof {
        Some(proof) => {
            let Some(_writer_gate) = proof.acquire_writer_gate(state) else {
                state.audit(
                    "settings.cors_allowed_origins",
                    "stale session/password proof refused; allowlist unchanged",
                    false,
                );
                return Err((
                    StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({
                        "error": "session or password proof is no longer current; log in again and retry",
                    })),
                )
                    .into_response());
            };
            Ok(store(state).replace(next))
        }
        None => Ok(store(state).replace(next)),
    }
}

/// Gate for sensitive settings changes (currently: the CORS allowlist).
/// A management credential alone is not enough — an admin API key must not
/// widen browser access, and a hijacked session must not either — so the
/// change needs a live operator session plus the current password,
/// re-entered. Failed confirmations are throttled like failed logins.
fn require_password_reconfirm(
    state: &AppState,
    headers: &HeaderMap,
    current_password: Option<&str>,
) -> Result<Option<crate::server::auth::CredentialProof>, Response> {
    // Capture before any proof check; the caller rechecks at
    // apply time inside the writer gate, so a rotation or
    // revocation landing after this proof cannot be ridden.
    let generation = state.auth.record_generation();
    let open_dev = crate::server::auth::open_dev_default(state);
    if open_dev {
        return Ok(Some(crate::server::auth::CredentialProof::OpenDev));
    }
    let session = if crate::server::auth::ambiguous_credentials(headers)
        || crate::server::auth::explicit_api_key_bearer(headers)
    {
        None
    } else {
        crate::server::auth::session_token(headers)
            .filter(|t| state.auth.session_valid(t))
    };
    if session.is_none() {
        return Err((
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "error": "this change requires an operator session: log in and confirm your password"
            })),
        )
            .into_response());
    }
    let now = crate::server::security::now_ms();
    if let Some(wait) = state.auth.reconfirm_retry_after(now) {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(serde_json::json!({
                "error": format!(
                    "too many failed password confirmations; try again in {wait} seconds"
                ),
                "retry_after_seconds": wait,
            })),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_str(&wait.to_string())
                .unwrap_or(axum::http::HeaderValue::from_static("60")),
        );
        return Err(resp);
    }
    // Bound concurrent PBKDF2 work like login/change-password: a
    // hijacked session must not fan out unbounded verifications past
    // the shared cap. A missing password is the normal first step of
    // the confirm flow, not a guess — it takes no slot and feeds no
    // throttle. Saturation is not a verdict either: no failure is
    // recorded for a password that was never checked.
    let verified = match current_password {
        Some(pw) => {
            let Some(verify_guard) = state.auth.try_begin_verify_guard() else {
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(serde_json::json!({
                        "error": "too many concurrent verifications",
                    })),
                )
                    .into_response();
                resp.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from_static("1"),
                );
                return Err(resp);
            };
            let ok = state.auth.verify(pw);
            drop(verify_guard);
            ok
        }
        None => false,
    };
    if verified {
        state.auth.record_successful_reconfirm();
        Ok(session.map(|t| crate::server::auth::CredentialProof::Session {
            token: t,
            generation,
        }))
    } else {
        if current_password.is_some() {
            state.auth.record_failed_reconfirm(now);
        }
        Err((
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({
                "error": "password confirmation required for this change",
                "password_confirmation_required": true,
            })),
        )
            .into_response())
    }
}

/// Free-lane opt-in is operator consent, not admin automation:
/// enabling it (from no-choice or off), or clearing an explicit
/// choice back to no-choice where grandfathering/env can turn it
/// on, requires an operator session or the master key. Turning
/// it explicitly off stays admin-automatable. An internal
/// configured dial makes any toggle operator-tier.
fn free_lane_consent_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    stored: &Settings,
    next: &Settings,
) -> Option<Response> {
    let before = stored.free_lane.enabled;
    let after = next.free_lane.enabled;
    if before == after {
        return None;
    }
    let prior_use = state
        .provider_connections
        .all_unmasked()
        .iter()
        .any(|c| c.enabled && c.free_lane_account)
        || crate::opencode_free::prior_use_evidence(
            &state.config.data_dir,
            &state.config.opencode_free_session_memo_file,
        );
    let eff = |choice: Option<bool>| {
        crate::opencode_free::resolve_opt_in(
            state.config.opencode_free_enabled,
            choice,
            prior_use,
        )
        .enabled
    };
    let consent_conversion = (after == Some(true) && before != Some(true))
        || (before.is_some() && after.is_none())
        || (eff(after) && !eff(before));
    let internal_dial = crate::server::admin::free_lane_dial_is_internal(state, "opencode");
    if consent_conversion || internal_dial {
        return crate::server::auth::require_not_admin_key(
            state,
            headers,
            "changing the free-lane opt-in",
        )
        .err()
        .map(Into::into);
    }
    None
}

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

/// Translate the flat `GET /v1/settings` shape into grouped patch
/// fields, in place.
///
/// `GET /v1/settings` answers flat runtime fields (`rate_rpm`,
/// `thinking_mode`, `timeouts_ms`, …) while PATCH takes groups, so
/// the natural read-modify-write round-trip used to 400 with
/// "unknown settings group 'rate_rpm'". The grouped document shape
/// (`GET /v1/settings/document`) already round-trips; this makes
/// the flat shape round-trip too instead of silently dropping or
/// refusing fields the gateway itself just emitted. A flat field
/// that disagrees with the same field spelled in its group is a
/// 400 (ambiguous), an equal duplicate is dropped, and `api_auth`
/// — derived state, not a setting — must match the current value
/// or the patch is refused naming it.
fn translate_flat_settings_patch(
    raw: &mut serde_json::Value,
    current_api_auth: &str,
) -> Result<(), String> {
    let Some(object) = raw.as_object_mut() else {
        return Ok(());
    };
    if let Some(api_auth) = object.remove("api_auth") {
        if api_auth.as_str() != Some(current_api_auth) {
            return Err(format!(
                "api_auth is derived from the configured keys (currently \"{current_api_auth}\") and cannot be set directly"
            ));
        }
    }
    fn insert_mapped(
        object: &mut serde_json::Map<String, serde_json::Value>,
        group: &str,
        field: &str,
        value: serde_json::Value,
        source: &str,
    ) -> Result<(), String> {
        let entry = object
            .entry(group.to_string())
            .or_insert_with(|| serde_json::json!({}));
        let Some(group_object) = entry.as_object_mut() else {
            return Err(format!("settings group '{group}' must be an object"));
        };
        match group_object.get(field) {
            Some(existing) if *existing != value => Err(format!(
                "{source} and {group}.{field} disagree; send only one spelling"
            )),
            Some(_) => Ok(()),
            None => {
                group_object.insert(field.to_string(), value);
                Ok(())
            }
        }
    }
    const FLAT_RUNTIME: &[&str] = &[
        "rate_rpm",
        "rate_min_interval_ms",
        "rate_concurrent_requests",
        "rate_max_wait_ms",
        "thinking_mode",
        "thinking_budget",
    ];
    for field in FLAT_RUNTIME {
        if let Some(value) = object.remove(*field) {
            insert_mapped(object, "runtime_limits", field, value, field)?;
        }
    }
    if let Some(value) = object.remove("compression_default_mode") {
        insert_mapped(
            object,
            "compression_defaults",
            "default_mode",
            value,
            "compression_default_mode",
        )?;
    }
    if let Some(timeouts) = object.remove("timeouts_ms") {
        let Some(timeouts) = timeouts.as_object() else {
            return Err("timeouts_ms must be an object".to_string());
        };
        for (key, value) in timeouts {
            let (group, field) = match key.as_str() {
                "request" => ("provider_defaults", "request_timeout_ms"),
                "connect" => ("provider_defaults", "connect_timeout_ms"),
                "stream_idle" => ("provider_defaults", "stream_idle_timeout_ms"),
                "sse_heartbeat" => ("provider_defaults", "heartbeat_ms"),
                "stream_readiness" => ("runtime_limits", "stream_readiness_timeout_ms"),
                "stream_readiness_max" => {
                    ("runtime_limits", "stream_readiness_max_timeout_ms")
                }
                "disconnect_grace" => ("runtime_limits", "disconnect_grace_ms"),
                other => {
                    return Err(format!("unknown timeouts_ms field '{other}'"));
                }
            };
            insert_mapped(
                object,
                group,
                field,
                value.clone(),
                &format!("timeouts_ms.{key}"),
            )?;
        }
    }
    Ok(())
}


/// Routing-relevant settings are the same family as combo/alias/
/// selection writes: global selection/strategy changes reroute
/// internal connections, provider_modes/cache_groups name them
/// directly, and unfreezing those groups reverts them to env.
/// Gate only the internal-touching change; other settings stay
/// admin-automatable.
fn settings_routing_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    stored: &Settings,
    next: &Settings,
) -> Option<Response> {
    let any_internal = crate::server::admin::any_internal_connection(state);
    let mut touches = false;
    if any_internal {
        let (a, b) = (&stored.selection, &next.selection);
        if a.mode != b.mode
            || a.affinity_ttl_seconds != b.affinity_ttl_seconds
            || a.break_headroom_threshold != b.break_headroom_threshold
            || a.hysteresis != b.hysteresis
            || stored.proxy_defaults.default_strategy != next.proxy_defaults.default_strategy
            || stored.proxy_defaults.sticky_session_window_seconds
                != next.proxy_defaults.sticky_session_window_seconds
        {
            touches = true;
        }
        for group in ["selection", "proxy_defaults"] {
            if stored.live_groups.iter().any(|g| g == group)
                && !next.live_groups.iter().any(|g| g == group)
            {
                touches = true;
            }
        }
    }
    let mode_keys: std::collections::HashSet<&String> = stored
        .selection
        .provider_modes
        .keys()
        .chain(next.selection.provider_modes.keys())
        .collect();
    if mode_keys.iter().any(|provider| {
        stored.selection.provider_modes.get(*provider)
            != next.selection.provider_modes.get(*provider)
            && crate::server::admin::internal_provider_touched(state, provider)
    }) {
        touches = true;
    }
    let group_keys: std::collections::HashSet<&String> = stored
        .selection
        .cache_groups
        .keys()
        .chain(next.selection.cache_groups.keys())
        .collect();
    if group_keys.iter().any(|connection| {
        stored.selection.cache_groups.get(*connection)
            != next.selection.cache_groups.get(*connection)
            && crate::server::admin::internal_connection_touched(state, connection)
    }) {
        touches = true;
    }
    // Value side: joining/leaving the group label an internal
    // connection sits in moves cache affinity onto/off it even
    // when the edited key is a public connection.
    let internal_ids: std::collections::HashSet<String> =
        crate::server::admin::internal_connections(state)
            .into_iter()
            .map(|c| c.id)
            .collect();
    let internal_labels: std::collections::HashSet<&String> = stored
        .selection
        .cache_groups
        .iter()
        .chain(next.selection.cache_groups.iter())
        .filter(|(connection, _)| {
            crate::server::admin::internal_connection_touched(state, connection)
        })
        .map(|(_, label)| label)
        .collect();
    if group_keys.iter().any(|connection| {
        let before = stored.selection.cache_groups.get(*connection);
        let after = next.selection.cache_groups.get(*connection);
        before != after
            && [before, after].into_iter().flatten().any(|label| {
                internal_labels.contains(label) || internal_ids.contains(label)
            })
    }) {
        touches = true;
    }
    if touches {
        return crate::server::admin::internal_routing_gate(
            state,
            headers,
            true,
            "changing routing settings for an internal provider connection",
        )
        .err()
        .map(Into::into);
    }
    // Disarm family: effective (seeded) values, so PATCH, replace
    // and unfreeze-to-env all judge the same before/after.
    let mut eff_stored = stored.clone();
    seed_inert_groups(state, &mut eff_stored);
    let mut eff_next = next.clone();
    seed_inert_groups(state, &mut eff_next);
    let retention_shrinks = eff_next.log_retention.max_age_days
        < eff_stored.log_retention.max_age_days
        || eff_next.log_retention.max_entries < eff_stored.log_retention.max_entries;
    let (a, b) = (&eff_stored.runtime_limits, &eff_next.runtime_limits);
    let concurrent = |v: i64| if v <= 0 { i64::MAX } else { v };
    let budget = |v: Option<i64>| v.unwrap_or(i64::MAX);
    let limits_loosen = b.rate_rpm > a.rate_rpm
        || b.rate_min_interval_ms < a.rate_min_interval_ms
        || concurrent(b.rate_concurrent_requests) > concurrent(a.rate_concurrent_requests)
        || b.rate_max_wait_ms > a.rate_max_wait_ms
        || b.thinking_mode != a.thinking_mode
        || budget(b.thinking_budget) > budget(a.thinking_budget)
        || b.stream_readiness_timeout_ms > a.stream_readiness_timeout_ms
        || b.stream_readiness_max_timeout_ms > a.stream_readiness_max_timeout_ms
        || b.disconnect_grace_ms > a.disconnect_grace_ms;
    let compression_changes =
        eff_stored.compression_defaults != eff_next.compression_defaults
            || eff_stored.prompt_cache != eff_next.prompt_cache;
    // Provider timeouts are hot-applied to every dial, internal
    // included: any effective change, either direction, is
    // operator-tier (a tighten can strangle a local provider, a
    // loosen can pin workers on it).
    let provider_timeouts_change =
        eff_stored.provider_defaults != eff_next.provider_defaults;
    // Unfreezing a live group reverts it to boot config on
    // restart; seeded comparison cannot see that, so the
    // transition itself is operator-tier for every live group.
    let unfreezes_disarm = LIVE_GROUPS
        .iter()
        .any(|group| stored.group_live(group) && !next.group_live(group));
    // Freeze-by-no-op: a write whose effective values are
    // unchanged but that marks an inert group live converts
    // env/boot control into stored control. That conversion is
    // the operator's, even when the values round-trip. A value
    // change that freezes is judged by the change gates above
    // (tightening stays admin-automatable).
    let group_unchanged = |group: &str| match group {
        "compression_defaults" => {
            eff_stored.compression_defaults == eff_next.compression_defaults
        }
        "prompt_cache" => eff_stored.prompt_cache == eff_next.prompt_cache,
        "proxy_defaults" => eff_stored.proxy_defaults == eff_next.proxy_defaults,
        "provider_defaults" => {
            eff_stored.provider_defaults == eff_next.provider_defaults
        }
        "log_retention" => eff_stored.log_retention == eff_next.log_retention,
        "runtime_limits" => eff_stored.runtime_limits == eff_next.runtime_limits,
        _ => false,
    };
    let freezes_noop = LIVE_GROUPS.iter().any(|group| {
        !stored.group_live(group) && next.group_live(group) && group_unchanged(group)
    });
    let disarm = if retention_shrinks {
        Some("shrinking log retention (prunes stored history)")
    } else if limits_loosen {
        Some("loosening runtime rate/concurrency/thinking limits")
    } else if provider_timeouts_change {
        Some("changing provider timeouts")
    } else if freezes_noop {
        Some("freezing settings groups that were under boot-config control")
    } else if compression_changes || unfreezes_disarm {
        Some("changing gateway-wide compression/retention/limits settings")
    } else {
        None
    };
    if let Some(what) = disarm {
        return crate::server::auth::require_not_admin_key(state, headers, what)
            .err()
            .map(Into::into);
    }
    None
}

/// `PATCH /v1/settings` — merge the supplied fields into the persisted
/// document. Unknown keys are rejected, present-but-invalid
/// values are rejected with a 400 before anything is written. Both
/// the grouped document shape and the flat `GET /v1/settings` shape
/// are accepted (see [`translate_flat_settings_patch`]).
fn validate_settings_types(raw: &serde_json::Value) -> Result<(), String> {
    fn check(path: &str, template: &serde_json::Value, value: &serde_json::Value) -> Result<(), String> {
        if value.is_null() || template.is_null() {
            return Ok(());
        }
        let leaf = path.rsplit('.').next().unwrap_or(path);
        let signed = matches!(
            leaf,
            "auto_trigger_tokens" | "rate_concurrent_requests" | "thinking_budget"
        );
        match template {
            serde_json::Value::Bool(_) if !value.is_boolean() => {
                Err(format!("{path}: must be true or false"))
            }
            serde_json::Value::Number(n) if n.is_f64() => {
                if value.is_number() {
                    Ok(())
                } else {
                    Err(format!("{path}: must be a number"))
                }
            }
            serde_json::Value::Number(_) if signed && value.as_i64().is_none() => {
                Err(format!("{path}: must be a whole number"))
            }
            serde_json::Value::Number(_) if !signed && value.as_u64().is_none() => {
                Err(format!("{path}: must be a non-negative whole number"))
            }
            serde_json::Value::String(_) if !value.is_string() => {
                Err(format!("{path}: must be text"))
            }
            serde_json::Value::Array(items) => {
                let Some(values) = value.as_array() else {
                    return Err(format!("{path}: must be a list"));
                };
                if let Some(item_template) = items.first() {
                    for item in values {
                        check(path, item_template, item)?;
                    }
                }
                Ok(())
            }
            serde_json::Value::Object(fields) => {
                let Some(values) = value.as_object() else {
                    return Err(format!("{path}: must be an object"));
                };
                for (key, item) in values {
                    if let Some(field_template) = fields.get(key) {
                        check(&format!("{path}.{key}"), field_template, item)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    let template = serde_json::to_value(Settings::default()).unwrap_or_default();
    let (Some(fields), Some(values)) = (template.as_object(), raw.as_object()) else {
        return Ok(());
    };
    for (key, value) in values {
        if let Some(field_template) = fields.get(key) {
            check(key, field_template, value)?;
        }
    }
    Ok(())
}

pub async fn patch_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    // Proof captured before authorization (Eli BLOCK9): the
    // writer below can queue on the settings write lock, the
    // gate-apply lock, and the restore writer gate, so the
    // proof is rechecked inside that gate before the merge
    // base is even loaded.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    // Flat GET shape -> grouped patch shape, before any validation,
    // so GET /v1/settings -> PATCH /v1/settings round-trips.
    let bytes = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(mut raw) => {
            let current_api_auth = crate::server::auth::api_auth_label(&state);
            if let Err(e) = translate_flat_settings_patch(&mut raw, current_api_auth) {
                return bad_request(e);
            }
            axum::body::Bytes::from(serde_json::to_vec(&raw).unwrap_or_default())
        }
        Err(_) => bytes,
    };
    // An explicit null for a non-nullable field deserialises to
    // "absent" and would silently keep the stored value while the
    // save reports success (and marks the group live). Clearing a
    // field in the dashboard must be a clear 400 naming the field,
    // not a no-op. Only the genuinely optional fields may be null.
    if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        if let Err(e) = reject_null_patch_fields(&raw) {
            return bad_request(e);
        }
    }
    if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        const KNOWN_GROUPS: &[&str] = &[
            "compression_defaults", "prompt_cache", "proxy_defaults",
            "provider_defaults", "ui", "log_retention", "selection",
            "runtime_limits", "security", "free_lane", "current_password", "unfreeze_groups",
            "schema_version", "updated_at_ms", "live_groups", "timeouts_ms",
        ];
        if raw
            .get("schema_version")
            .and_then(|v| v.as_u64())
            .is_some_and(|v| v > 1)
        {
            return bad_request(
                "settings schema_version is newer than this build understands; refusing to patch"
                    .into(),
            );
        }
        match raw.as_object() {
            Some(object) if !object.is_empty() => {
                for key in object.keys() {
                    if !KNOWN_GROUPS.contains(&key.as_str()) {
                        return bad_request(format!("unknown settings group '{key}'"));
                    }
                }
            }
            _ => return bad_request("settings patch must be a non-empty JSON object".into()),
        }
    }
    // Empty group objects are a no-op, not an edit: they must not mark
    // the group live (freezing env) or erase stored secrets.
    let bytes = {
        let mut raw: serde_json::Value =
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        if let Some(object) = raw.as_object_mut() {
            for meta in ["schema_version", "updated_at_ms", "live_groups", "timeouts_ms"] {
                object.remove(meta);
            }
            object.retain(|_, v| !v.as_object().is_some_and(|o| o.is_empty()));
            if object.is_empty() {
                let mut doc = store(&state).load();
                seed_inert_groups(&state, &mut doc);
                return (StatusCode::OK, axum::Json(view(&doc))).into_response();
            }
        }
        serde_json::to_vec(&raw).unwrap_or_else(|_| bytes.to_vec())
    };
    if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        if let Err(e) = validate_settings_types(&raw) {
            return bad_request(e);
        }
    }
    let patch: SettingsPatch = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(e) => return bad_request(crate::plain_json_error(&e)),
    };
    // Serialise the whole read-modify-write: without the lock two concurrent
    // PATCHes merge onto the same base and the second write drops the first.
    // Lock order settings write lock -> gate-apply -> restore
    // writer gate (the order the CORS proof already took).
    let _guard = super::settings_store::write_lock().await;
    let _gate = crate::server::admin::gate_apply_lock();
    // Writer gate + proof recheck (Eli BLOCK9), held across
    // load-merge-gates-replace-refresh below: no await past
    // this point, so the guard never crosses threads.
    let _writer_gate = match acquire_settings_writer_gate(&state, proof, "settings.patch") {
        Ok(guard) => guard,
        Err(resp) => return resp,
    };

    // Validate the *result*, not just the patch: merge first onto a scratch
    // copy so a patch cannot produce an internally inconsistent document.
    let mut next = store(&state).load();
    if next.schema_version > 1 {
        return bad_request(
            "stored settings schema is newer than this build understands; refusing to patch"
                .into(),
        );
    }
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
    let stored_origins = next.security.cors_allowed_origins.clone();
    let stored_show_full = next.security.show_full_api_keys;
    // The stored document, pre-seed: untouched inert groups are
    // restored from it before persisting (see
    // `restore_untouched_inert_groups`), so an unrelated save cannot
    // erase stored legacy values seeding replaced for display.
    let stored = next.clone();
    seed_inert_groups(&state, &mut next);
    // A patch that explicitly carries `egress_proxy_url` (a masked
    // round-trip, a new URL, or an explicit null clear) resolves
    // against the stored secret, not the seeded `None`.
    if patch
        .proxy_defaults
        .as_ref()
        .is_some_and(|p| p.egress_proxy_url.is_some())
    {
        next.proxy_defaults.egress_proxy_url = stored.proxy_defaults.egress_proxy_url.clone();
    }
    if let Err(e) = apply_patch(&mut next, &patch) {
        return bad_request(e);
    }
    let mut cors_proof = None;
    if next.security.cors_allowed_origins != stored_origins {
        match require_password_reconfirm(&state, &headers, patch.current_password.as_deref()) {
            Ok(proof) => cors_proof = proof,
            Err(resp) => return resp,
        }
    }
    let cors_changed = next.security.cors_allowed_origins != stored_origins;
    if next.security.show_full_api_keys && !stored_show_full {
        if let Err(e) =
            crate::server::auth::require_operator(&state, &headers, "showing full API keys")
        {
            return e.into();
        }
        state.audit("settings.show_full_api_keys", "enabled", true);
    }
    mark_patched_groups(&mut next, &patch);
    if let Some(groups) = &patch.unfreeze_groups {
        for group in groups {
            if !LIVE_GROUPS.contains(&group.as_str()) {
                return bad_request(format!("unknown settings group '{group}' to unfreeze"));
            }
            next.live_groups.retain(|g| g != group);
        }
    }
    next.schema_version = 1;
    next.updated_at_ms = crate::server::security::now_ms();

    // Validate the seeded+patched document (what activation would put
    // in force), then put untouched inert groups back to their stored
    // values: a legacy value that predates validation must neither be
    // erased by, nor block, an unrelated save.
    let errors = validate(&next);
    if !errors.is_empty() {
        return bad_request(errors.join("; "));
    }
    restore_untouched_inert_groups(&stored, &mut next, &patch);
    // Setting the egress proxy to a new internal host arms an
    // internal dial: operator-tier, like a pool proxy. An unchanged
    // internal value (masked round-trip, unrelated edit) passes.
    let egress_changed = stored.proxy_defaults.egress_proxy_url
        != next.proxy_defaults.egress_proxy_url
        || stored.effective_egress_proxy_url() != next.effective_egress_proxy_url();
    if let Err(e) = crate::server::admin::internal_dial_gate(
        &state,
        &headers,
        egress_changed,
        next.effective_egress_proxy_url()
            .or(next.proxy_defaults.egress_proxy_url.as_deref()),
        "setting an internal egress proxy",
    ) {
        state.audit(
            "settings.patch",
            "internal egress proxy refused for admin key",
            false,
        );
        return e.into();
    }
    // Clearing/retargeting away from a stored internal egress is
    // the same boundary move as setting one, even with no
    // connection for the reroute gate to see.
    if egress_changed
        && stored
            .effective_egress_proxy_url()
            .or(stored.proxy_defaults.egress_proxy_url.as_deref())
            .is_some_and(crate::server::providers_admin::url_host_is_internal)
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "clearing or retargeting an internal egress proxy",
        ) {
            return e.into();
        }
    }
    if egress_changed {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }

    if let Some(response) = free_lane_consent_gate(&state, &headers, &stored, &next) {
        return response;
    }
    if let Some(response) = settings_routing_gate(&state, &headers, &stored, &next) {
        return response;
    }
    let replaced = match replace_with_proof(&state, cors_proof, next) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match replaced {
        Ok(saved) => {
            refresh_selection_config(&state, &saved);
            if cors_changed {
                state.audit("settings.cors_allowed_origins", "allowlist updated", true);
            }
            state.audit("settings.patch", "settings document patched", true);
            // Answer with the same seeded view a GET would give, not
            // the restored stored legacy values.
            let mut shown = saved.clone();
            seed_inert_groups(&state, &mut shown);
            (StatusCode::OK, axum::Json(view(&shown))).into_response()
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

/// `POST /v1/settings` — replace the whole document. The body must be a
/// complete `Settings` carrying every group; partial updates use PATCH.
pub async fn replace_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    // Proof captured before authorization (Eli BLOCK9); see
    // patch_settings.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return bad_request(crate::plain_json_error(&e)),
    };
    let current_password = body
        .get("current_password")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    match body.as_object() {
        Some(object) if !object.is_empty() => {
            const KNOWN: &[&str] = &[
                "schema_version", "compression_defaults", "prompt_cache",
                "proxy_defaults", "provider_defaults", "ui", "log_retention",
                "selection", "runtime_limits", "security", "free_lane", "updated_at_ms",
                "live_groups", "current_password", "timeouts_ms",
            ];
            for key in object.keys() {
                if !KNOWN.contains(&key.as_str()) {
                    return bad_request(format!("unknown settings field '{key}'"));
                }
            }
            // Every group, free_lane included: omitting it used to
            // silently reset the free-lane opt-in to no-choice.
            let missing: Vec<&str> = KNOWN[1..11]
                .iter()
                .copied()
                .filter(|group| !object.contains_key(*group))
                .collect();
            if !missing.is_empty() {
                return bad_request(format!(
                    "settings replace must carry every settings group (missing: {}); use PATCH for a partial update",
                    missing.join(", ")
                ));
            }
            if object
                .get("schema_version")
                .and_then(|v| v.as_u64())
                .is_some_and(|v| v > 1)
            {
                return bad_request(
                    "settings schema_version is newer than this build understands; refusing to replace"
                        .into(),
                );
            }
        }
        _ => return bad_request("settings replace must be a non-empty JSON object".into()),
    }
    if let Err(e) = validate_settings_types(&body) {
        return bad_request(e);
    }
    let mut incoming: Settings = match serde_json::from_value(body) {
        Ok(s) => s,
        Err(e) => return bad_request(crate::plain_json_error(&e)),
    };
    match normalize_cors_origins(&incoming.security.cors_allowed_origins) {
        Ok(origins) => incoming.security.cors_allowed_origins = origins,
        Err(e) => return bad_request(e),
    }
    // A full-document replace is an explicit statement of every group,
    // so all of them go live with the supplied values.
    incoming.schema_version = 1;
    incoming.mark_all_groups_live();
    // Blank default_combo normalizes to None, same as PATCH (egress
    // blank clears in resolve_masked_proxy_url below): a blank is a
    // clear, not a stored "".
    incoming.ui.default_combo = incoming
        .ui
        .default_combo
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    incoming.ui.hidden_nav = normalize_nav_ids(&incoming.ui.hidden_nav);
    incoming.ui.shell_pins = normalize_nav_ids(&incoming.ui.shell_pins);
    normalize_preset_names(&mut incoming.ui.compression_presets);
    // Before the routing gate below, so it judges the canonical ids/
    // labels that will actually group, not the padded forms.
    incoming.selection.cache_groups = match normalize_cache_groups(&incoming.selection.cache_groups)
    {
        Ok(groups) => groups,
        Err(e) => return bad_request(e),
    };

    let _guard = super::settings_store::write_lock().await;
    let _gate = crate::server::admin::gate_apply_lock();
    // Writer gate + proof recheck (Eli BLOCK9), held across
    // stored-load-gates-replace-refresh below: a queued
    // replace must not overwrite a restore that landed while
    // it waited, nor land under a revoked/evicted proof. The
    // stored document is loaded inside the gate so the
    // masked-egress resolution and every change gate judge
    // the restored document. No await past this point.
    let _writer_gate = match acquire_settings_writer_gate(&state, proof, "settings.replace") {
        Ok(guard) => guard,
        Err(resp) => return resp,
    };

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
    let mut cors_proof = None;
    if incoming.security.cors_allowed_origins != stored.security.cors_allowed_origins {
        match require_password_reconfirm(&state, &headers, current_password.as_deref()) {
            Ok(proof) => cors_proof = proof,
            Err(resp) => return resp,
        }
    }
    let cors_changed = incoming.security.cors_allowed_origins != stored.security.cors_allowed_origins;
    if incoming.security.show_full_api_keys && !stored.security.show_full_api_keys {
        if let Err(e) =
            crate::server::auth::require_operator(&state, &headers, "showing full API keys")
        {
            return e.into();
        }
        state.audit("settings.show_full_api_keys", "enabled", true);
    }
    let egress_changed = stored.proxy_defaults.egress_proxy_url
        != incoming.proxy_defaults.egress_proxy_url
        || stored.effective_egress_proxy_url() != incoming.effective_egress_proxy_url();
    if let Err(e) = crate::server::admin::internal_dial_gate(
        &state,
        &headers,
        egress_changed,
        incoming
            .effective_egress_proxy_url()
            .or(incoming.proxy_defaults.egress_proxy_url.as_deref()),
        "setting an internal egress proxy",
    ) {
        state.audit(
            "settings.replace",
            "internal egress proxy refused for admin key",
            false,
        );
        return e.into();
    }
    // Clearing/retargeting away from a stored internal egress is
    // the same boundary move as setting one, even with no
    // connection for the reroute gate to see.
    if egress_changed
        && stored
            .effective_egress_proxy_url()
            .or(stored.proxy_defaults.egress_proxy_url.as_deref())
            .is_some_and(crate::server::providers_admin::url_host_is_internal)
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "clearing or retargeting an internal egress proxy",
        ) {
            return e.into();
        }
    }
    if egress_changed {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }

    if let Some(response) = free_lane_consent_gate(&state, &headers, &stored, &incoming) {
        return response;
    }
    if let Some(response) = settings_routing_gate(&state, &headers, &stored, &incoming) {
        return response;
    }
    let replaced = match replace_with_proof(&state, cors_proof, incoming) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match replaced {
        Ok(saved) => {
            refresh_selection_config(&state, &saved);
            if cors_changed {
                state.audit("settings.cors_allowed_origins", "allowlist updated", true);
            }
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

/// Reject explicit `null` values for patch fields that are not
/// optional. Absent means "leave unchanged"; null on a typed field
/// (a cleared numeric input in the dashboard) must not masquerade
/// as a successful save of the old value. The same holds one level
/// up: a whole group sent as null deserialises to "absent", so a
/// clear/reset intent for that group would silently keep every
/// stored value while the save reports success.
fn reject_null_patch_fields(raw: &serde_json::Value) -> Result<(), String> {
    const NULLABLE: [&str; 4] = [
        "proxy_defaults.egress_proxy_url",
        "ui.default_combo",
        "runtime_limits.thinking_budget",
        "free_lane.enabled",
    ];
    const GROUPS: [&str; 10] = [
        "compression_defaults", "prompt_cache", "proxy_defaults",
        "provider_defaults", "ui", "log_retention", "selection",
        "runtime_limits", "security", "free_lane",
    ];
    let Some(groups) = raw.as_object() else {
        return Ok(());
    };
    for (group, fields) in groups {
        if fields.is_null() && GROUPS.contains(&group.as_str()) {
            return Err(format!(
                "{group}: must not be null (omit the group to leave it unchanged)"
            ));
        }
        // unfreeze_groups is an action, not a round-trip stamp: null
        // deserialises to absent, so beside a real edit the unfreeze
        // would be silently dropped while the save reports success
        // and the group stays frozen. (current_password null fails
        // closed in the re-confirm gate; meta stamps request nothing.)
        if group == "unfreeze_groups" && fields.is_null() {
            return Err(
                "unfreeze_groups: must not be null (omit it to unfreeze nothing)".into(),
            );
        }
        let Some(fields) = fields.as_object() else {
            continue;
        };
        for (field, value) in fields {
            let path = format!("{group}.{field}");
            if value.is_null() && !NULLABLE.contains(&path.as_str()) {
                return Err(format!(
                    "{path}: must not be null (omit the field to leave it unchanged)"
                ));
            }
        }
    }
    Ok(())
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
        // Blank clears like explicit null (api-type-clear family:
        // a blank form field must not persist as Some("") shadowing
        // the cleared state); values are trimmed to the combo name.
        if let Some(v) = p.default_combo.clone() {
            c.default_combo = v
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
        }
        if let Some(v) = p.show_token_breakdown { c.show_token_breakdown = v; }
        if let Some(ref v) = p.compression_presets {
            c.compression_presets = v.clone();
            normalize_preset_names(&mut c.compression_presets);
        }
        if let Some(ref v) = p.hidden_nav { c.hidden_nav = normalize_nav_ids(v); }
        if let Some(ref v) = p.shell_pins { c.shell_pins = normalize_nav_ids(v); }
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
    if let Some(p) = &patch.security {
        if let Some(origins) = &p.cors_allowed_origins {
            settings.security.cors_allowed_origins = normalize_cors_origins(origins)?;
        }
        if let Some(v) = p.show_full_api_keys {
            settings.security.show_full_api_keys = v;
        }
    }
    if let Some(p) = &patch.free_lane {
        if let Some(v) = p.enabled {
            settings.free_lane.enabled = v;
        }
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
        if let Some(ref v) = p.cache_groups { c.cache_groups = normalize_cache_groups(v)?; }
        if let Some(ref v) = p.provider_modes {
            let mut modes = std::collections::HashMap::new();
            for (provider, mode) in v {
                match crate::router::selection::SelectionMode::parse(mode) {
                    Some(m) => {
                        modes.insert(provider.clone(), m);
                    }
                    None => {
                        return Err(format!(
                            "selection.provider_modes[{provider}]: unknown mode \"{mode}\""
                        ))
                    }
                }
            }
            c.provider_modes = modes;
        }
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

/// Undo seeding for the inert groups a PATCH did not touch, before the
/// document is persisted. Seeding is a display/edit baseline ("what is
/// actually in force"), not a statement about the stored document:
/// persisting it on an unrelated save erased stored legacy values the
/// operator never edited — most destructively `proxy_defaults`, whose
/// seed is `egress_proxy_url: None`, so saving e.g. the UI theme
/// silently deleted a stored egress proxy. Untouched inert groups go
/// back to their stored values (still inert: `live_groups` is
/// untouched, so runtime keeps winning) until the operator edits that
/// group itself, at which point the seeded baseline is what activates.
fn restore_untouched_inert_groups(stored: &Settings, next: &mut Settings, patch: &SettingsPatch) {
    let mut touched: Vec<&str> = Vec::new();
    if patch.compression_defaults.is_some() {
        touched.push("compression_defaults");
    }
    if patch.prompt_cache.is_some() {
        touched.push("prompt_cache");
    }
    if patch.proxy_defaults.is_some() {
        touched.push("proxy_defaults");
    }
    if patch.provider_defaults.is_some() {
        touched.push("provider_defaults");
    }
    if patch.log_retention.is_some() {
        touched.push("log_retention");
    }
    if patch.runtime_limits.is_some() {
        touched.push("runtime_limits");
    }
    restore_seeded_inert_groups(stored, next, &touched);
}

/// [`restore_untouched_inert_groups`] for writers that are not a
/// settings PATCH: every inert group not named in `touched` goes back
/// to its stored value before persisting, so seeding for one group's
/// edit cannot erase another group's stored legacy values. The
/// compression mirror in `models.rs` is the other such writer.
pub(crate) fn restore_seeded_inert_groups(
    stored: &Settings,
    next: &mut Settings,
    touched: &[&str],
) {
    if !stored.group_live("compression_defaults") && !touched.contains(&"compression_defaults") {
        next.compression_defaults = stored.compression_defaults.clone();
    }
    if !stored.group_live("prompt_cache") && !touched.contains(&"prompt_cache") {
        next.prompt_cache = stored.prompt_cache.clone();
    }
    if !stored.group_live("proxy_defaults") && !touched.contains(&"proxy_defaults") {
        next.proxy_defaults = stored.proxy_defaults.clone();
    }
    if !stored.group_live("provider_defaults") && !touched.contains(&"provider_defaults") {
        next.provider_defaults = stored.provider_defaults.clone();
    }
    if !stored.group_live("log_retention") && !touched.contains(&"log_retention") {
        next.log_retention = stored.log_retention.clone();
    }
    if !stored.group_live("runtime_limits") && !touched.contains(&"runtime_limits") {
        next.runtime_limits = stored.runtime_limits.clone();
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
    fn free_lane_opt_in_patch_round_trips_and_null_clears() {
        let mut doc = Settings::default();
        assert_eq!(doc.free_lane.enabled, None, "no choice by default");
        apply_patch(&mut doc, &patch(serde_json::json!({"free_lane": {"enabled": true}})))
            .unwrap();
        assert_eq!(doc.free_lane.enabled, Some(true));
        apply_patch(&mut doc, &patch(serde_json::json!({"free_lane": {"enabled": false}})))
            .unwrap();
        assert_eq!(doc.free_lane.enabled, Some(false));
        apply_patch(&mut doc, &patch(serde_json::json!({"free_lane": {"enabled": null}})))
            .unwrap();
        assert_eq!(doc.free_lane.enabled, None, "null clears back to no-choice");
        // Old documents without the group load as no-choice.
        let old: Settings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(old.free_lane.enabled, None);
    }

    #[test]
    fn flat_get_shape_translates_to_grouped_patch() {
        // The exact shape GET /v1/settings emits must PATCH back.
        let mut raw = serde_json::json!({
            "rate_rpm": 120,
            "rate_min_interval_ms": 10,
            "rate_concurrent_requests": 4,
            "rate_max_wait_ms": 1000,
            "compression_default_mode": "standard",
            "thinking_mode": "auto",
            "thinking_budget": null,
            "api_auth": "key-required",
            "timeouts_ms": {
                "request": 30000, "connect": 5000, "stream_idle": 60000,
                "stream_readiness": 100, "stream_readiness_max": 200,
                "sse_heartbeat": 15000, "disconnect_grace": 300
            }
        });
        translate_flat_settings_patch(&mut raw, "key-required").unwrap();
        assert_eq!(raw["runtime_limits"]["rate_rpm"], 120);
        assert_eq!(raw["runtime_limits"]["thinking_budget"], serde_json::Value::Null);
        assert_eq!(raw["runtime_limits"]["stream_readiness_timeout_ms"], 100);
        assert_eq!(raw["runtime_limits"]["disconnect_grace_ms"], 300);
        assert_eq!(raw["compression_defaults"]["default_mode"], "standard");
        assert_eq!(raw["provider_defaults"]["request_timeout_ms"], 30000);
        assert_eq!(raw["provider_defaults"]["heartbeat_ms"], 15000);
        assert!(raw.get("api_auth").is_none(), "derived field dropped: {raw}");
        assert!(raw.get("timeouts_ms").is_none(), "{raw}");
        // And the translated shape deserialises as a patch + applies.
        let patch: SettingsPatch = serde_json::from_value(raw).unwrap();
        let mut doc = Settings::default();
        apply_patch(&mut doc, &patch).unwrap();
        assert_eq!(doc.runtime_limits.rate_rpm, 120);
        assert_eq!(doc.provider_defaults.request_timeout_ms, 30000);

        // api_auth that disagrees with reality is refused, not ignored.
        let mut raw = serde_json::json!({"api_auth": "open"});
        let err = translate_flat_settings_patch(&mut raw, "key-required").unwrap_err();
        assert!(err.contains("api_auth"), "{err}");
        // Flat vs grouped disagreement is ambiguous: refuse.
        let mut raw = serde_json::json!({
            "rate_rpm": 1, "runtime_limits": {"rate_rpm": 2}
        });
        assert!(translate_flat_settings_patch(&mut raw, "open").is_err());
        // Equal duplicate (document round-trip timeouts) is dropped.
        let mut raw = serde_json::json!({
            "provider_defaults": {"request_timeout_ms": 30000},
            "timeouts_ms": {"request": 30000}
        });
        translate_flat_settings_patch(&mut raw, "open").unwrap();
        assert_eq!(raw["provider_defaults"]["request_timeout_ms"], 30000);
        // Unknown timeouts key is loud.
        let mut raw = serde_json::json!({"timeouts_ms": {"bogus": 1}});
        assert!(translate_flat_settings_patch(&mut raw, "open").is_err());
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
        // Blank clears like null, and a padded value trims.
        doc.proxy_defaults.egress_proxy_url =
            Some("http://user:s3cr3t@proxy.internal:8080".into());
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"proxy_defaults": {"egress_proxy_url": "  "}})),
        )
        .unwrap();
        assert_eq!(doc.proxy_defaults.egress_proxy_url, None);
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({
                "proxy_defaults": {"egress_proxy_url": " http://proxy.internal:8080 "}
            })),
        )
        .unwrap();
        assert_eq!(
            doc.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://proxy.internal:8080")
        );
    }

    #[test]
    fn blank_default_combo_patch_clears_like_null() {
        let mut doc = Settings::default();
        doc.ui.default_combo = Some("fast".into());
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"ui": {"default_combo": "  "}})),
        )
        .unwrap();
        assert_eq!(doc.ui.default_combo, None);
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"ui": {"default_combo": " fast "}})),
        )
        .unwrap();
        assert_eq!(doc.ui.default_combo.as_deref(), Some("fast"));
    }

    #[test]
    fn blank_nav_ids_patch_drop_and_padded_trim() {
        let mut doc = Settings::default();
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"ui": {
                "hidden_nav": ["  ", " docs ", ""],
                "shell_pins": [" providers", " "]
            }})),
        )
        .unwrap();
        assert_eq!(doc.ui.hidden_nav, vec!["docs".to_string()]);
        assert_eq!(doc.ui.shell_pins, vec!["providers".to_string()]);
        assert!(validate(&doc).is_empty(), "{:?}", validate(&doc));
    }

    #[test]
    fn padded_preset_names_and_cache_groups_patch_trim() {
        let mut doc = Settings::default();
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({
                "ui": {"compression_presets": [{"name": " Mine ", "settings": {}}]},
                "selection": {"cache_groups": {" conn-0 ": " org-a ", "conn-1": "org-a"}}
            })),
        )
        .unwrap();
        assert_eq!(doc.ui.compression_presets[0].name, "Mine");
        assert_eq!(doc.selection.cache_groups.len(), 2);
        assert_eq!(doc.selection.cache_groups["conn-0"], "org-a");
        assert_eq!(doc.selection.cache_groups["conn-1"], "org-a");
        assert!(validate(&doc).is_empty(), "{:?}", validate(&doc));
        // Blank stays blank for validation to reject, not dropped.
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({
                "ui": {"compression_presets": [{"name": "  ", "settings": {}}]},
                "selection": {"cache_groups": {" ": "org-a"}}
            })),
        )
        .unwrap();
        assert!(!validate(&doc).is_empty(), "{:?}", validate(&doc));
        // Same connection, two labels after trimming: error, no
        // arbitrary winner. Same label dedupes.
        let err = apply_patch(
            &mut doc,
            &patch(serde_json::json!({"selection": {"cache_groups": {
                " conn-0": "org-a", "conn-0 ": "org-b"
            }}})),
        )
        .unwrap_err();
        assert!(err.contains("duplicate connection id"), "{err}");
        apply_patch(
            &mut doc,
            &patch(serde_json::json!({"selection": {"cache_groups": {
                " conn-0": " org-a", "conn-0 ": "org-a "
            }}})),
        )
        .unwrap();
        assert_eq!(doc.selection.cache_groups.len(), 1);
        assert_eq!(doc.selection.cache_groups["conn-0"], "org-a");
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
    fn settings_type_validation_accepts_default_document_round_trip() {
        let doc = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(validate_settings_types(&doc), Ok(()));
    }

    #[test]
    fn settings_type_errors_name_field_without_serde_internals() {
        let err = validate_settings_types(&serde_json::json!({
            "runtime_limits": {"rate_rpm": -5}
        }))
        .unwrap_err();
        assert_eq!(err, "runtime_limits.rate_rpm: must be a non-negative whole number");
        assert!(validate_settings_types(&serde_json::json!({
            "runtime_limits": {"rate_rpm": 120, "thinking_budget": -1}
        }))
        .is_ok());
        assert!(validate_settings_types(&serde_json::json!({
            "ui": {"locale": 7}
        }))
        .is_err());
        assert!(validate_settings_types(&serde_json::json!({
            "security": {"show_full_api_keys": "yes"}
        }))
        .is_err());
    }

    #[test]
    fn cors_origins_normalize_and_reject_allow_any() {
        assert_eq!(
            normalize_cors_origin("HTTPS://App.Example.com:443/").as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            normalize_cors_origin("http://localhost:5173").as_deref(),
            Some("http://localhost:5173")
        );
        for bad in ["*", "https://*.example.com", "app.example.com",
                    "https://app.example.com/path", "https://user@app.example.com",
                    "ftp://app.example.com", "https://app.example.com:99999"] {
            assert_eq!(normalize_cors_origin(bad), None, "{bad} must be rejected");
        }
        let mut doc = Settings::default();
        assert!(doc.security.cors_allowed_origins.is_empty(), "default: no extra origins");
        doc.security.cors_allowed_origins = vec!["*".into()];
        assert!(validate(&doc).iter().any(|e| e.contains("cors_allowed_origins")));
        // Patch normalizes + dedups.
        let mut doc = Settings::default();
        apply_patch(&mut doc, &patch(serde_json::json!({
            "security": {"cors_allowed_origins": ["https://b.example", "https://a.example/", "https://b.example"]}
        }))).unwrap();
        assert_eq!(doc.security.cors_allowed_origins,
                   vec!["https://a.example".to_string(), "https://b.example".to_string()]);
    }

    #[test]
    fn local_dev_origins_are_loopback_only() {
        for ok in ["http://localhost:5173", "http://app.localhost:3000",
                   "http://tauri.localhost", "http://127.0.0.1:8080",
                   "http://127.5.0.9", "http://[::1]:5173",
                   "http://[::ffff:127.0.0.1]:5173"] {
            assert!(is_local_dev_origin(ok), "{ok}");
        }
        for no in ["https://example.com", "http://localhost.evil.example",
                   "http://192.168.1.5:3000", "http://[::2]:5173"] {
            assert!(!is_local_dev_origin(no), "{no}");
        }
    }

    #[test]
    fn explicit_null_for_typed_field_is_rejected_not_a_silent_noop() {
        // Clearing a numeric input sends null; that must be a 400
        // naming the field, not a successful save of the old value.
        let err = reject_null_patch_fields(&serde_json::json!({
            "provider_defaults": {"request_timeout_ms": null}
        }))
        .unwrap_err();
        assert!(err.contains("provider_defaults.request_timeout_ms"), "{err}");
        // A whole group as null is the same silent no-op one level
        // up: it deserialises to "absent" and keeps every stored
        // value, even beside a real edit to another group.
        for group in [
            "compression_defaults", "prompt_cache", "proxy_defaults",
            "provider_defaults", "ui", "log_retention", "selection",
            "runtime_limits", "security", "free_lane",
        ] {
            let mut body = serde_json::json!({ group: null });
            if group == "ui" {
                body["log_retention"] = serde_json::json!({"max_age_days": 7});
            } else {
                body["ui"] = serde_json::json!({"theme": "dark"});
            }
            let err = reject_null_patch_fields(&body).unwrap_err();
            assert!(err.contains(group), "{group}: {err}");
        }
        // unfreeze_groups null beside a real edit is the same dropped
        // intent: the group would stay frozen on a successful save.
        let err = reject_null_patch_fields(&serde_json::json!({
            "unfreeze_groups": null, "ui": {"theme": "dark"}
        }))
        .unwrap_err();
        assert!(err.contains("unfreeze_groups"), "{err}");
        // Genuinely optional fields may still be cleared with null.
        for ok in [
            serde_json::json!({"proxy_defaults": {"egress_proxy_url": null}}),
            serde_json::json!({"ui": {"default_combo": null}}),
            serde_json::json!({"runtime_limits": {"thinking_budget": null}}),
            serde_json::json!({"provider_defaults": {"request_timeout_ms": 5000}}),
        ] {
            assert!(reject_null_patch_fields(&ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn ui_presets_and_nav_state_patch_and_validate() {
        let mut doc = Settings::default();
        apply_patch(&mut doc, &patch(serde_json::json!({"ui": {
            "compression_presets": [{"name": "Mine", "settings": {"mode": "lrc"}}],
            "hidden_nav": ["docs"], "shell_pins": ["providers"]
        }}))).unwrap();
        assert_eq!(doc.ui.compression_presets[0].name, "Mine");
        assert_eq!(doc.ui.hidden_nav, vec!["docs".to_string()]);
        assert!(validate(&doc).is_empty(), "{:?}", validate(&doc));
        doc.ui.compression_presets.push(CompressionPreset {
            name: "mine".into(), settings: serde_json::json!({}) });
        assert!(validate(&doc).iter().any(|e| e.contains("duplicate")), "{:?}", validate(&doc));
    }

    #[test]
    fn custom_preset_may_not_reuse_a_builtin_preset_name() {
        // The dashboard blocks these at save time; the API must too,
        // in any case/padding the dashboard would have trimmed.
        for name in ["Off", "Safe", "Balanced", "Strong", "Max",
                     "safe", " SAFE ", "balanced", "MAX"] {
            let mut doc = Settings::default();
            apply_patch(&mut doc, &patch(serde_json::json!({"ui": {
                "compression_presets": [{"name": name, "settings": {}}]
            }}))).unwrap();
            assert!(
                validate(&doc).iter().any(|e| e.contains("built-in preset name")),
                "{name:?}: {:?}", validate(&doc)
            );
        }
        // Near-misses are ordinary custom names.
        for name in ["Safe mode", "Maximum", "Off-peak", "Stronger"] {
            let mut doc = Settings::default();
            apply_patch(&mut doc, &patch(serde_json::json!({"ui": {
                "compression_presets": [{"name": name, "settings": {}}]
            }}))).unwrap();
            assert!(validate(&doc).is_empty(), "{name:?}: {:?}", validate(&doc));
        }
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

    #[test]
    fn unrelated_save_does_not_erase_stored_inert_values() {
        // A legacy document: no live groups, but stored values in the
        // inert groups (an egress proxy above all). Seeding replaces
        // them for display; an unrelated PATCH (UI theme) must persist
        // the stored values back, not the seed.
        let mut stored = Settings::default();
        stored.proxy_defaults.egress_proxy_url =
            Some("http://user:s3cr3t@proxy.internal:8080".into());
        stored.proxy_defaults.default_strategy = "round-robin".into();
        stored.provider_defaults.request_timeout_ms = 42_000;
        stored.log_retention.max_entries = 10_000;
        stored.prompt_cache.cache_tool_definitions = true;

        // Simulate patch_settings: seed, apply an unrelated patch, restore.
        let mut next = stored.clone();
        next.proxy_defaults.egress_proxy_url = None; // the seed
        next.proxy_defaults.default_strategy = "priority".into();
        next.provider_defaults.request_timeout_ms = 600_000;
        next.log_retention.max_entries = 500;
        next.prompt_cache.cache_tool_definitions = false;
        let patch: SettingsPatch =
            serde_json::from_str(r#"{"ui": {"theme": "dark"}}"#).unwrap();
        apply_patch(&mut next, &patch).unwrap();
        restore_untouched_inert_groups(&stored, &mut next, &patch);
        assert_eq!(
            next.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://user:s3cr3t@proxy.internal:8080"),
            "unrelated save erased the stored egress proxy"
        );
        assert_eq!(next.proxy_defaults.default_strategy, "round-robin");
        assert_eq!(next.provider_defaults.request_timeout_ms, 42_000);
        assert_eq!(next.log_retention.max_entries, 10_000);
        assert!(next.prompt_cache.cache_tool_definitions);
        assert!(next.live_groups.is_empty(), "restore must not activate");

        // Editing proxy_defaults itself activates the seeded baseline:
        // the stored legacy egress is not resurrected.
        let mut next = stored.clone();
        next.proxy_defaults.egress_proxy_url = None; // the seed
        let patch: SettingsPatch = serde_json::from_str(
            r#"{"proxy_defaults": {"default_strategy": "round-robin"}}"#,
        )
        .unwrap();
        apply_patch(&mut next, &patch).unwrap();
        restore_untouched_inert_groups(&stored, &mut next, &patch);
        assert_eq!(next.proxy_defaults.egress_proxy_url, None);

        // A live group is never restored over a patch.
        let mut stored_live = stored.clone();
        stored_live.mark_group_live("proxy_defaults");
        let mut next = stored_live.clone();
        next.proxy_defaults.egress_proxy_url = None;
        let patch: SettingsPatch =
            serde_json::from_str(r#"{"ui": {"theme": "dark"}}"#).unwrap();
        restore_untouched_inert_groups(&stored_live, &mut next, &patch);
        assert_eq!(next.proxy_defaults.egress_proxy_url, None);

        // The compression mirror's shape: compression + prompt-cache
        // touched and marked live, every other inert group restored
        // from the stored document instead of persisting its seed.
        let mut next = stored.clone();
        next.proxy_defaults.egress_proxy_url = None; // the seed
        next.provider_defaults.request_timeout_ms = 600_000; // the seed
        next.compression_defaults.enabled = true; // the mirror's edit
        next.mark_group_live("compression_defaults");
        next.mark_group_live("prompt_cache");
        restore_seeded_inert_groups(
            &stored,
            &mut next,
            &["compression_defaults", "prompt_cache"],
        );
        assert_eq!(
            next.proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://user:s3cr3t@proxy.internal:8080"),
            "compression mirror erased the stored egress proxy"
        );
        assert_eq!(next.provider_defaults.request_timeout_ms, 42_000);
        assert!(next.compression_defaults.enabled, "touched group keeps its edit");
        assert!(next.group_live("compression_defaults"));
        assert!(!next.group_live("proxy_defaults"), "restore must not activate");
    }

    #[tokio::test]
    async fn admin_key_cannot_set_internal_egress_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let patch = |headers: HeaderMap, url: &str| {
            let state = state.clone();
            let body = serde_json::json!({
                "proxy_defaults": {"egress_proxy_url": url},
            });
            async move {
                patch_settings(
                    State(state),
                    headers,
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
                .status()
            }
        };
        // Admin setting an internal egress: 403, nothing stored.
        assert_eq!(
            patch(admin_headers.clone(), "http://127.0.0.1:3128").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(store(&state).load().proxy_defaults.egress_proxy_url, None);
        // Operator sets it; admin re-sending the unchanged value
        // passes, admin retargeting to another internal host does not.
        assert_eq!(
            patch(op_headers.clone(), "http://127.0.0.1:3128").await,
            StatusCode::OK
        );
        assert_eq!(
            patch(admin_headers.clone(), "http://127.0.0.1:3128").await,
            StatusCode::OK,
            "unchanged internal egress edited by admin passes"
        );
        assert_eq!(
            patch(admin_headers.clone(), "http://169.254.169.254:3128").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            store(&state).load().proxy_defaults.egress_proxy_url.as_deref(),
            Some("http://127.0.0.1:3128"),
            "refused retarget must not persist"
        );
        assert_eq!(
            patch(op_headers.clone(), "http://169.254.169.254:3128").await,
            StatusCode::OK
        );
        // Clearing/retargeting away from the internal egress is
        // operator-tier too; a public egress is admin-settable once
        // the stored value is public.
        assert_eq!(
            patch(admin_headers.clone(), "http://proxy.example.com:3128").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            patch(op_headers.clone(), "http://proxy.example.com:3128").await,
            StatusCode::OK
        );
        assert_eq!(
            patch(admin_headers.clone(), "http://proxy2.example.com:3128").await,
            StatusCode::OK
        );
        // Unfreezing proxy_defaults disables the live egress: with an
        // internal connection present that is an internal reroute.
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "conn-local".into(),
                provider: "ollama".into(),
                name: "local".into(),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        let unfreeze = |headers: HeaderMap| {
            let state = state.clone();
            async move {
                patch_settings(
                    State(state),
                    headers,
                    axum::body::Bytes::from(
                        serde_json::json!({"unfreeze_groups": ["proxy_defaults"]}).to_string(),
                    ),
                )
                .await
                .status()
            }
        };
        assert_eq!(unfreeze(admin_headers.clone()).await, StatusCode::FORBIDDEN);
        assert!(store(&state).load().group_live("proxy_defaults"));
        assert_eq!(unfreeze(op_headers.clone()).await, StatusCode::OK);
        assert!(!store(&state).load().group_live("proxy_defaults"));
        // Re-activating the same stored egress by editing the group
        // is likewise gated for admin.
        assert_eq!(
            patch(admin_headers.clone(), "http://proxy.example.com:3128").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            patch(op_headers, "http://proxy.example.com:3128").await,
            StatusCode::OK
        );
    }

    #[test]
    fn block8_open_dev_cors_proof_rechecked_inside_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK8 sibling: a CORS widening authorized by
        // the open-dev default queued behind the writer gate
        // must refuse when the first key closes the default
        // inside the gate; a still-open default still applies.
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        raw.auth.login_enabled = false;
        let state = Arc::new(raw);
        let mut next = Settings::default();
        next.security.cors_allowed_origins = vec!["https://example.com".into()];

        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let queued_state = state.clone();
        let queued_next = next.clone();
        let queued = std::thread::spawn(move || {
            let result = replace_with_proof(
                &queued_state,
                Some(crate::server::auth::CredentialProof::OpenDev),
                queued_next,
            );
            let _ = tx.send(result.map(|_| ()).map_err(|resp| resp.status().as_u16()));
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "open-dev CORS writer must wait out the gated section"
        );
        state
            .api_keys
            .try_create("first", "default", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        drop(gate);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            Err(401),
            "stale open-dev proof refused"
        );
        queued.join().unwrap();
        assert!(
            store(&state).load().security.cors_allowed_origins.is_empty(),
            "allowlist unchanged"
        );

        // Still-open default applies.
        let dir2 = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir2.path().to_path_buf()));
        raw.auth.login_enabled = false;
        let state = Arc::new(raw);
        let saved = replace_with_proof(
            &state,
            Some(crate::server::auth::CredentialProof::OpenDev),
            next,
        )
        .expect("current open-dev proof applies")
        .unwrap();
        assert_eq!(
            saved.security.cors_allowed_origins,
            vec!["https://example.com".to_string()]
        );
    }

    #[test]
    fn password_reconfirm_shares_the_concurrent_verify_cap() {
        // Login and change-password bound concurrent PBKDF2 work via
        // the shared verify cap; reconfirm verified outside the
        // cap, so a hijacked session could fan out unbounded
        // verifications. Saturate the cap and reconfirm must refuse
        // with 429 like its siblings.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let held: Vec<_> = (0..4)
            .map(|_| state.auth.try_begin_verify_guard().unwrap())
            .collect();
        // Even the right password is refused while saturated, with a
        // retry hint, and the refusal records no failed guess.
        let resp = require_password_reconfirm(&state, &headers, Some("CHANGEME"))
            .err()
            .expect("saturated verify cap refuses reconfirm");
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        // A missing password is the confirm flow's first step: it
        // needs no verify slot and still answers 401, not 429.
        let resp = require_password_reconfirm(&state, &headers, None)
            .err()
            .expect("missing password needs confirmation");
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        drop(held);
        // Slots released: wrong guesses answer 401 without leaking a
        // slot each (four in a row stay under the failure throttle),
        // and the right password then confirms.
        for _ in 0..4 {
            let resp =
                require_password_reconfirm(&state, &headers, Some("wrong-password"))
                    .err()
                    .expect("wrong password refused");
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(require_password_reconfirm(&state, &headers, Some("CHANGEME")).is_ok());
    }

    fn block9_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        headers
    }

    /// Spawn `handler` behind the held writer gate, assert it
    /// waits, run `inside` in the gated section, release, and
    /// return the handler status (same shape as the BLOCK8
    /// api-key writer matrix in admin.rs).
    fn block9_queued_writer(
        gate: crate::server::backup::RestoreWriterGuard,
        handler: impl FnOnce() -> u16 + Send + 'static,
        inside: impl FnOnce(),
    ) -> u16 {
        let (tx, rx) = std::sync::mpsc::channel();
        let queued = std::thread::spawn(move || {
            let _ = tx.send(handler());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500))
                .is_err(),
            "settings writer must wait out the gated section"
        );
        inside();
        drop(gate);
        let status = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        queued.join().unwrap();
        status
    }

    fn block9_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn block9_settings_patch_refuses_admin_revoked_during_gate_wait() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK9: a non-CORS PATCH authorized by an admin
        // key queued behind the writer gate (its auth touch
        // waits there) must refuse when the key is revoked
        // inside the gate, not land on the restored state.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create(
                "automation",
                "admin",
                None,
                vec![],
                vec![],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let queued_state = state.clone();
        let (admin_id, admin_key) = (admin.id.clone(), admin.key.clone());
        let status = block9_queued_writer(
            gate,
            move || {
                block9_runtime().block_on(async move {
                    patch_settings(
                        State(queued_state),
                        block9_headers(&admin_key),
                        axum::body::Bytes::from(r#"{"ui":{"theme":"dark"}}"#),
                    )
                    .await
                    .status()
                    .as_u16()
                })
            },
            || {
                state.api_keys.revoke(&admin_id).unwrap();
            },
        );
        assert_eq!(status, 401, "revoked admin proof refused");
        assert_eq!(
            store(&state).load().ui.theme,
            Settings::default().ui.theme,
            "queued patch wrote nothing"
        );
    }

    #[test]
    fn block9_settings_replace_refuses_session_evicted_during_gate_wait() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK9: a full-document POST authorized by a
        // session queued behind the writer gate must refuse
        // when the session is evicted inside the gate.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut doc = Settings::default();
        doc.ui.theme = "dark".into();
        let body = serde_json::to_string(&doc).unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let queued_state = state.clone();
        let queued_token = token.clone();
        let status = block9_queued_writer(
            gate,
            move || {
                block9_runtime().block_on(async move {
                    replace_settings(
                        State(queued_state),
                        block9_headers(&queued_token),
                        axum::body::Bytes::from(body),
                    )
                    .await
                    .status()
                    .as_u16()
                })
            },
            || {
                state.auth.logout(&token).unwrap();
            },
        );
        assert_eq!(status, 401, "evicted session proof refused");
        assert_eq!(
            store(&state).load().ui.theme,
            Settings::default().ui.theme,
            "queued replace wrote nothing"
        );
    }

    #[test]
    fn block9_settings_patch_merges_onto_restored_document() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK9 stale-merge: a PATCH queued behind the
        // writer gate must merge onto the document the gated
        // section (a restore) leaves behind, not overwrite it
        // with a merge computed from the pre-restore document.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state.auth.login("CHANGEME").unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let queued_state = state.clone();
        let status = block9_queued_writer(
            gate,
            move || {
                block9_runtime().block_on(async move {
                    patch_settings(
                        State(queued_state),
                        block9_headers(&token),
                        axum::body::Bytes::from(r#"{"ui":{"theme":"dark"}}"#),
                    )
                    .await
                    .status()
                    .as_u16()
                })
            },
            || {
                // The restore's document write, inside the gate.
                let mut restored = Settings::default();
                restored.ui.theme = "light".into();
                restored.ui.log_page_size = 99;
                store(&state).replace(restored).unwrap();
            },
        );
        assert_eq!(status, 200, "still-current session patch lands");
        let saved = store(&state).load();
        assert_eq!(saved.ui.theme, "dark", "patch applied");
        assert_eq!(
            saved.ui.log_page_size, 99,
            "restored field survived the queued merge"
        );
    }
}
