//! Configuration layer (parity: `bin/cli/data-dir.mjs` +
//! `open-sse/config/credentialLoader.ts` + `bin/cli/commands/serve.mjs`).
//!
//! Layering, first-wins per key (note: unlike the original `loadEnvFile`,
//! the process environment wins over every `.env` file — see
//! `load_with_process_env`):
//!   1. process environment
//!   2. `$DATA_DIR/.env`
//!   3. `~/.omniroute-rust/.env`
//!   4. `cwd/.env`
//!
//! `OMNIROUTE_ADMIN_PASSWORD` and `OMNIROUTE_HISTORY_RETENTION_DAYS` are
//! process-env only and are ignored in `.env` files.
//!
//! Credentials: `$DATA_DIR/provider-credentials.json` (same schema as the
//! original) + `<PROVIDER>_API_KEY` env vars. Runtime tuning: `$DATA_DIR/omniroute.toml`.

use crate::registry::{AuthType, ProviderFormat, Registry};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const DEFAULT_PORT: u16 = 20129;

pub fn is_usable_api_key(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    !value.is_empty()
        && !value.contains("your-")
        && !value.contains("placeholder")
        && !value.contains("change-me")
        && !value.contains("changeme")
}

pub fn is_usable_master_key(value: &str) -> bool {
    let value = value.trim();
    if value.chars().count() < 16 || !is_usable_api_key(value) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("...") || lower.contains("xxx") || lower.contains("***") {
        return false;
    }
    let body = lower.strip_prefix("sk-").unwrap_or(&lower);
    let mut chars = body.chars();
    match chars.next() {
        Some(first) => chars.any(|c| c != first),
        None => false,
    }
}

pub fn usable_master_key(value: Option<String>) -> Option<String> {
    match value {
        Some(key) if is_usable_master_key(&key) => Some(key.trim().to_string()),
        Some(key) if !key.trim().is_empty() => {
            tracing::warn!(
                "OMNIROUTE_API_KEY is a placeholder or too short (<16 chars, repeated/xxx/... pattern); treating it as unset — inference is NOT closed by it, set a real random master key"
            );
            eprintln!(
                "[SECURITY] WARNING: OMNIROUTE_API_KEY is a placeholder or too short; treating it as unset — set a real random master key (16+ chars)"
            );
            None
        }
        _ => None,
    }
}

pub fn is_usable_base_url(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    !value.is_empty()
        && !value.contains("example.")
        && !value.contains("your-")
        && !value.contains("placeholder")
        && !value.contains("change-me")
        && !value.contains("changeme")
        && !value.contains('{')
        && !value.contains('}')
        && !value.contains("adb-0000000000000000")
}

// Rate limit defaults (upstream DEFAULT_API_LIMITS: 60 RPM / 350ms min
// interval / 6 concurrent, applied to api-key providers; local providers
// bypass the interval limiter). Pedro's call 2026-12-22: the min-interval
// default is 200ms here, not upstream's 350ms.
pub const DEFAULT_RATE_RPM: u64 = 60;
pub const DEFAULT_RATE_MIN_INTERVAL_MS: u64 = 200;
pub const DEFAULT_RATE_CONCURRENCY: i64 = 6;
pub const DEFAULT_RATE_MAX_WAIT_MS: u64 = 30_000; // RATE_LIMIT_MAX_WAIT_MS parity

/// Largest request body the router accepts (bytes). Axum's built-in default is
/// 2 MiB, which rejects a long agent context — a 1M-token window is several
/// MiB of JSON — with a bare 413 before any routing happens.
pub const DEFAULT_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub const CONNECT_TIMEOUT_MS: u64 = 30_000;
pub const REQUEST_TIMEOUT_MS: u64 = 600_000;
pub const STREAM_IDLE_TIMEOUT_MS: u64 = 600_000;
pub const STREAM_READINESS_TIMEOUT_MS: u64 = 80_000;
pub const STREAM_READINESS_MAX_TIMEOUT_MS: u64 = 180_000;
pub const SSE_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
pub const DISCONNECT_GRACE_MS: u64 = 10_000;

/// Provider `/models` background refresh cadence. Four hours keeps
/// dashboard-managed connections reasonably fresh without polling every
/// upstream on a tight loop; `OMNIROUTE_PROVIDER_SYNC_TTL_SECONDS` overrides it.
pub const DEFAULT_PROVIDER_SYNC_TTL_SECONDS: u64 = 4 * 3_600;

#[derive(Clone, Default, serde::Deserialize)]
pub struct ProviderTuning {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_type: Option<String>,
    /// Optional custom chat path; sanitized on registration (credential-file
    /// `providerSpecificData.chatPath` parity).
    #[serde(default)]
    pub chat_path: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// `requiresPlainStringContent` parity: this endpoint's OpenAI-compatible
    /// facade only accepts a plain-string message content, not the
    /// single-text-part array shape.
    #[serde(default, alias = "requiresPlainStringContent")]
    pub requires_plain_string_content: bool,
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct ComboConfig {
    pub name: String,
    /// strategy id (priority|round-robin|weighted|random|least-used|
    /// p2c|cost-optimized|context-optimized|lkgp|smart; legacy
    /// spellings migrate)
    pub strategy: Option<String>,
    /// entries are `provider` or `provider/model`
    pub providers: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
    /// Operator note shown on the combo row (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Extra same-candidate attempts after a retryable failure
    /// (429/408/5xx), 0..=5; see `ComboRuntimeConfig`.
    #[serde(default, alias = "maxRetries", alias = "retries")]
    pub max_retries: u32,
    /// Pause before each same-candidate retry, milliseconds, 0..=30000.
    #[serde(default, alias = "retryDelayMs")]
    pub retry_delay_ms: u64,
    /// `false` returns a surviving 429 instead of trying the next
    /// candidate. Absent = fail over (the historical behaviour).
    #[serde(default, alias = "failoverOn429", skip_serializing_if = "Option::is_none")]
    pub failover_on_429: Option<bool>,
}

impl ComboConfig {
    /// The runtime behaviour the dispatch loop honours for this combo.
    /// Out-of-range TOML values are clamped to the validated bounds
    /// rather than failing config load.
    pub fn runtime_config(&self) -> crate::server::combos_admin::ComboRuntimeConfig {
        crate::server::combos_admin::ComboRuntimeConfig {
            max_retries: self
                .max_retries
                .min(crate::server::combos_admin::MAX_COMBO_RETRIES),
            retry_delay_ms: self
                .retry_delay_ms
                .min(crate::server::combos_admin::MAX_COMBO_RETRY_DELAY_MS),
            failover_on_429: self.failover_on_429.unwrap_or(true),
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerTuning {
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub host: Option<String>,
    /// `[server] max_body_bytes` — request body cap, overridden by
    /// `OMNIROUTE_MAX_BODY_BYTES`.
    #[serde(default)]
    pub max_body_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct ThinkingTuning {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    budget: Option<i64>,
}

/// `[opencode_free]` table of `omniroute.toml`: credential mode and local
/// budget knobs of the OpenCode Zen free lane.
///
/// Everything here is also settable from the environment (which wins), so an
/// operator can roll a window limit onto a running host without editing TOML.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct OpenCodeFreeTuning {
    /// Explicit opt-in pin for the built-in lane. `None` = no pin: the
    /// persisted dashboard setting (then grandfathering) decides.
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, alias = "credentialMode")]
    pub credential_mode: Option<String>,
    #[serde(default, alias = "dailyLimitPerAccount")]
    pub daily_limit_per_account: Option<u64>,
    #[serde(default, alias = "dailyLimitPublic")]
    pub daily_limit_public: Option<u64>,
    #[serde(default, alias = "learnedLimit")]
    pub learned_limit: Option<bool>,
    #[serde(default, alias = "learnedLimitTtlDays")]
    pub learned_limit_ttl_days: Option<u64>,
    #[serde(default, alias = "maxInFlightPerAccount")]
    pub max_in_flight_per_account: Option<usize>,
    #[serde(default, alias = "sessionFallback")]
    pub session_fallback: Option<bool>,
    #[serde(default, alias = "sessionMemoFile")]
    pub session_memo_file: Option<String>,
    #[serde(default, alias = "learnedMinSamples")]
    pub learned_min_samples: Option<u64>,
    #[serde(default, alias = "shortQuotaCooldownSecs")]
    pub short_quota_cooldown_secs: Option<u64>,
    /// Anonymous free-lane egress pool: `http://user:pass@host:port` /
    /// `socks5://…` / `socks5h://…` entries. Empty keeps the direct dial.
    #[serde(default, alias = "proxyPool")]
    pub proxy_pool: Option<Vec<String>>,
    #[serde(default, alias = "maxProxyExits")]
    pub max_proxy_exits: Option<usize>,
    #[serde(default, alias = "proxyCooldownSecs")]
    pub proxy_cooldown_secs: Option<u64>,
}

/// The resolved free-lane tuning (`env` > `[opencode_free]` > defaults).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeFreeSettings {
    /// Env/TOML opt-in pin (`OMNIROUTE_OPENCODE_FREE_ENABLED` /
    /// `[opencode_free] enabled`); `None` leaves the choice to the
    /// persisted dashboard setting.
    pub enabled: Option<bool>,
    pub credential_mode: crate::opencode_free_budget::CredentialMode,
    pub daily_limit_per_account: u64,
    pub daily_limit_public: u64,
    pub learned_limit: bool,
    pub learned_limit_ttl_days: u64,
    pub max_in_flight_per_account: usize,
    pub session_fallback: bool,
    pub session_memo_file: String,
    pub learned_min_samples: u64,
    pub short_quota_cooldown_secs: u64,
    /// Validated free-lane proxy pool (empty = direct dial).
    pub proxy_pool: Vec<String>,
    pub max_proxy_exits: usize,
    pub proxy_cooldown_secs: u64,
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "on" | "yes"
    )
}

/// Timeout env knob: `OMNIROUTE_<name>` wins over the bare `<name>`.
pub fn env_timeout_ms(
    env_get: &dyn Fn(&str) -> Option<String>,
    name: &str,
    default: u64,
) -> u64 {
    env_num(env_get, &format!("OMNIROUTE_{name}"))
        .or_else(|| env_num(env_get, name))
        .unwrap_or(default)
}

/// Log filter precedence: `RUST_LOG` (process env) > `OMNIROUTE_LOG`
/// (process env) > `OMNIROUTE_LOG` from the `.env` layers `Config::load`
/// reads. Split out so the precedence is testable without mutating the
/// process environment. Empty values count as unset, matching `load`.
pub fn resolve_log_filter(
    rust_log: Option<String>,
    omniroute_log: Option<String>,
    file_log: Option<String>,
) -> String {
    [rust_log, omniroute_log, file_log]
        .into_iter()
        .flatten()
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| "info".to_string())
}

/// The log filter for process start, before `Config::load` runs: the
/// tracing subscriber is installed first, so it must read the same
/// `.env` layers itself or a file-only `OMNIROUTE_LOG` stays inert
/// while `Config::log_level` reports it as configured.
pub fn configured_log_filter() -> String {
    let file = load_env_layers(&resolve_data_dir());
    resolve_log_filter(
        std::env::var("RUST_LOG").ok(),
        std::env::var("OMNIROUTE_LOG").ok(),
        file.get("OMNIROUTE_LOG").cloned(),
    )
}

fn falsy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "off" | "no"
    )
}

/// Parse an env boolean case-insensitively (`False`, `OFF`, `No` all mean
/// false; the old exact-match checks read them as true). An unrecognised
/// non-empty value is `None` (unset, so the caller's default decides) and
/// is logged: a typo like `OMNIROUTE_...=flase` must not silently enable
/// the feature it meant to disable.
pub(crate) fn env_bool_value(name: &str, value: &str) -> Option<bool> {
    if truthy(value) {
        Some(true)
    } else if falsy(value) {
        Some(false)
    } else {
        tracing::warn!(
            name,
            value = %crate::sanitize_log_field(value),
            "unrecognised boolean env value; ignoring it (expected true/false/1/0/on/off/yes/no)"
        );
        None
    }
}

/// `Some(bool)` when `name` is set to a non-empty value, else `None` so the
/// caller's next layer (toml, default) decides. An empty `.env` entry
/// (`KEY=`) is unset, not false and not true.
fn env_bool(get: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<bool> {
    get(name)
        .filter(|v| !v.trim().is_empty())
        .and_then(|v| env_bool_value(name, &v))
}

/// Parse a numeric env value, warning (instead of silently falling back to
/// the default) when it is present but unparseable — `PORT=abc` or
/// `REQUEST_TIMEOUT_MS=30s` otherwise looks exactly like the knob being
/// ignored. Empty is unset and does not warn.
fn env_num<T>(get: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let value = get(name).filter(|v| !v.trim().is_empty())?;
    match value.trim().parse::<T>() {
        Ok(parsed) => Some(parsed),
        Err(e) => {
            tracing::warn!(
                name,
                value = %crate::sanitize_log_field(value.trim()),
                error = %e,
                "ignoring unparseable numeric env value; falling back to the next config layer"
            );
            None
        }
    }
}

/// Resolve the free-lane tuning from an environment reader and the TOML table.
///
/// Split out of [`Config::load`] so the precedence and the defaults are testable
/// without mutating process environment (tests run in parallel).
pub fn resolve_opencode_free_settings(
    env_get: &dyn Fn(&str) -> Option<String>,
    toml: &OpenCodeFreeTuning,
) -> OpenCodeFreeSettings {
    use crate::opencode_free_budget::{
        CredentialMode, DEFAULT_DAILY_LIMIT_PER_ACCOUNT, DEFAULT_DAILY_LIMIT_PUBLIC,
        DEFAULT_MAX_IN_FLIGHT_PER_ACCOUNT,
    };
    // Both the documented bare name and the module-prefixed name are accepted;
    // the prefixed one wins, matching the rest of the OpenCode knobs.
    let env = |name: &str| -> Option<String> {
        env_get(&format!("OMNIROUTE_{name}")).or_else(|| env_get(name))
    };
    // `OMNIROUTE_OPENCODE_FREE_USE_KEY` predates the mode knob: map it so an
    // existing deployment keeps the behaviour it asked for.
    let legacy_mode = env("OPENCODE_FREE_USE_KEY").map(|value| {
        if truthy(&value) {
            CredentialMode::Key
        } else {
            CredentialMode::Public
        }
    });
    let credential_mode = env("OPENCODE_FREE_CREDENTIAL_MODE")
        .and_then(|value| CredentialMode::parse(&value))
        .or(legacy_mode)
        .or_else(|| {
            toml.credential_mode
                .as_deref()
                .and_then(CredentialMode::parse)
        })
        .unwrap_or_default();
    let daily_limit_per_account = env_num(&env, "OPENCODE_FREE_DAILY_LIMIT_PER_ACCOUNT")
        .or(toml.daily_limit_per_account)
        .unwrap_or(DEFAULT_DAILY_LIMIT_PER_ACCOUNT)
        .max(1);
    let daily_limit_public = env_num(&env, "OPENCODE_FREE_DAILY_LIMIT_PUBLIC")
        .or(toml.daily_limit_public)
        .unwrap_or(DEFAULT_DAILY_LIMIT_PUBLIC)
        .max(1);
    let learned_limit = env_bool(&env, "OPENCODE_FREE_LEARNED_LIMIT")
        .or(toml.learned_limit)
        .unwrap_or(true);
    // A learned ceiling only moves down while 429s keep proving it; after this
    // many days without a fresh 429 it is raised by 20 % per elapsed period so
    // an upstream that relaxed its quota is picked up without a restart.
    // 0 disables the re-evaluation (the learned value then never expires).
    let learned_limit_ttl_days = env_num(&env, "OPENCODE_FREE_LEARNED_LIMIT_TTL_DAYS")
        .or(toml.learned_limit_ttl_days)
        .unwrap_or(crate::opencode_free_budget::DEFAULT_LEARNED_LIMIT_TTL_DAYS);
    let max_in_flight_per_account = env_num(&env, "OPENCODE_FREE_MAX_IN_FLIGHT_PER_ACCOUNT")
        .or(toml.max_in_flight_per_account)
        .unwrap_or(DEFAULT_MAX_IN_FLIGHT_PER_ACCOUNT);
    // A fresh session refused with a long Retry-After while an already-accepted
    // one still answers is the upstream's session-admission quota, not a budget
    // exhaustion: retry the same body once on a warm session instead of
    // cooling the credential.
    //
    // Default OFF until the upstream confirms that a warm id is accepted for a
    // *different* body (the observed admission behaviour is new and still being
    // validated); the persistent memo and the shared probe session are the
    // parts that are unconditionally safe.
    let session_fallback = env_bool(&env, "OPENCODE_FREE_SESSION_FALLBACK")
        .or(toml.session_fallback)
        .unwrap_or(false);
    // A daily-class 429 after only a handful of accepted requests is much more
    // likely the upstream's session-admission gate than a tiny daily quota;
    // below this many samples the gateway only backs off briefly instead of
    // parking the bucket and learning `learned_limit = 1` (which used to lock
    // a near-unused account to one attempt per window for a week).
    let learned_min_samples = env_num(&env, "OPENCODE_FREE_LEARNED_MIN_SAMPLES")
        .or(toml.learned_min_samples)
        .unwrap_or(crate::opencode_free_budget::DEFAULT_LEARNED_MIN_SAMPLES);
    let short_quota_cooldown_secs = env_num(&env, "OPENCODE_FREE_SHORT_QUOTA_COOLDOWN_SECS")
        .or(toml.short_quota_cooldown_secs)
        .unwrap_or(crate::opencode_free_budget::DEFAULT_SHORT_QUOTA_COOLDOWN_SECS);
    let session_memo_file = env("OPENCODE_FREE_SESSION_MEMO_FILE")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| toml.session_memo_file.clone())
        .unwrap_or_else(|| crate::opencode_free::SESSION_FILE.to_string());
    // Anonymous egress pool: each entry is an independent upstream IP budget
    // bucket. A comma-separated env value wins over the TOML array; empty
    // entries are dropped and invalid URLs are rejected here (with a reason)
    // rather than failing every request later.
    let proxy_pool: Vec<String> = env("OPENCODE_FREE_PROXY_POOL")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect()
        })
        .or_else(|| toml.proxy_pool.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            let entry = entry.trim();
            if entry.is_empty() {
                return false;
            }
            match crate::upstream::egress::validate_proxy_url(entry) {
                Ok(()) => true,
                Err(reason) => {
                    tracing::warn!(
                        reason = %reason,
                        "opencode free lane: ignoring an invalid proxy pool entry"
                    );
                    false
                }
            }
        })
        .collect();
    let max_proxy_exits = env_num(&env, "OPENCODE_FREE_MAX_PROXY_EXITS")
        .or(toml.max_proxy_exits)
        .unwrap_or(crate::opencode_free_egress::DEFAULT_MAX_PROXY_EXITS)
        .max(1);
    let proxy_cooldown_secs = env_num(&env, "OPENCODE_FREE_PROXY_COOLDOWN_SECS")
        .or(toml.proxy_cooldown_secs)
        .unwrap_or(crate::opencode_free_egress::DEFAULT_PROXY_COOLDOWN_SECS);
    let enabled = env_bool(&env, "OPENCODE_FREE_ENABLED").or(toml.enabled);
    OpenCodeFreeSettings {
        enabled,
        credential_mode,
        daily_limit_per_account,
        daily_limit_public,
        learned_limit,
        learned_limit_ttl_days,
        max_in_flight_per_account,
        session_fallback,
        session_memo_file,
        learned_min_samples,
        short_quota_cooldown_secs,
        proxy_pool,
        max_proxy_exits,
        proxy_cooldown_secs,
    }
}

/// `[artificial_analysis]` table of `omniroute.toml`: opt-in Artificial
/// Analysis quality data for the `decision` combo strategy. The key is the
/// operator's own; it is never logged or returned by any endpoint. Env
/// (`OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY`) wins over this table.
#[derive(Clone, Default, serde::Deserialize)]
pub struct ArtificialAnalysisTuning {
    #[serde(default, alias = "apiKey")]
    pub api_key: Option<String>,
    #[serde(default, alias = "autoUpdate")]
    pub auto_update: Option<bool>,
}

impl std::fmt::Debug for ArtificialAnalysisTuning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtificialAnalysisTuning")
            .field("has_api_key", &self.api_key.is_some())
            .field("auto_update", &self.auto_update)
            .finish()
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlFile {
    #[serde(default)]
    server: ServerTuning,
    #[serde(default)]
    providers: HashMap<String, ProviderTuning>,
    #[serde(default)]
    combos: Vec<ComboConfig>,
    /// `[compression]` table parsed as a raw value (schema owned by
    /// `compression::CompressionConfig`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compression: Option<serde_json::Value>,
    #[serde(default)]
    thinking: ThinkingTuning,
    /// `[opencode_free]` free-lane credential mode and local budget.
    #[serde(default)]
    opencode_free: OpenCodeFreeTuning,
    /// `[artificial_analysis]` opt-in quality data for decision routing.
    #[serde(default)]
    artificial_analysis: ArtificialAnalysisTuning,
}

#[derive(Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ProviderCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "apiKey")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "baseUrl")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "apiType")]
    pub api_type: Option<String>,
    /// `_omnirouteForceResponsesUpstream` parity: serve this provider over the
    /// native `/responses` surface instead of `/chat/completions`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "_omnirouteForceResponsesUpstream"
    )]
    pub force_responses_upstream: Option<bool>,
    /// Optional custom chat path (`providerSpecificData.chatPath` parity) for
    /// compatible families; sanitized at registration, invalid values fall
    /// back to the apiType-derived default instead of erroring.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "chatPath")]
    pub chat_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "models")]
    pub model_list: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// `requiresPlainStringContent` parity (see `ProviderTuning`). Kept
    /// skipped-unless-true so credentials.json stays byte-identical for every
    /// connection that does not opt in.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "requiresPlainStringContent"
    )]
    pub requires_plain_string_content: bool,
    /// Explicit opt-in to dial an internal/loopback `base_url` on the
    /// config/env credential lane, mirroring the managed connection's
    /// `allowInternal`. Absent/false keeps the literal-internal dial
    /// gate closed; without this field a config-lane loopback base
    /// could never be probed deliberately.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "allowInternal"
    )]
    pub allow_internal: Option<bool>,
}

impl std::fmt::Debug for ProviderTuning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderTuning")
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("api_type", &self.api_type)
            .field("models", &self.models)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ProviderCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderCredentials")
            .field("has_api_key", &self.api_key.is_some())
            .field("base_url", &self.base_url)
            .field("api_type", &self.api_type)
            .field("model_list", &self.model_list)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// Request body cap for the whole router (`OMNIROUTE_MAX_BODY_BYTES`).
    pub max_body_bytes: usize,
    pub data_dir: PathBuf,
    pub api_key: Option<String>,
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub stream_idle_timeout_ms: u64,
    pub heartbeat_ms: u64,
    pub readiness_timeout_ms: u64,
    pub readiness_max_timeout_ms: u64,
    pub disconnect_grace_ms: u64,
    /// provider id → credentials
    /// rate limit knobs (env-overridable, parity with the original's request queue)
    pub rate_rpm: u64,
    pub rate_min_interval_ms: u64,
    pub rate_concurrent_requests: i64,
    pub rate_max_wait_ms: u64,
    pub rate_auto_enable_api_key_providers: bool,
    pub credentials: HashMap<String, ProviderCredentials>,
    /// provider id → tuning from omniroute.toml
    pub tuning: HashMap<String, ProviderTuning>,
    pub combos: Vec<ComboConfig>,
    pub compression: crate::compression::CompressionConfig,
    /// Client reasoning policy: passthrough|auto|custom|adaptive.
    pub thinking_mode: String,
    pub thinking_budget: Option<i64>,
    /// Drop historical `reasoning_content` before dispatching.
    ///
    /// A previous turn's chain-of-thought is not an input any upstream needs —
    /// neither OpenAI nor DeepSeek reads it back — but feeding it to a model
    /// makes it *imitate its own earlier wording*. Measured on
    /// `opencode-go/beam-free`: seeding six turns whose reasoning all followed
    /// "用户问X。…我需要简洁回答。" made every later reply's reasoning that same
    /// template, which is exactly the "reasoning is all the same" symptom.
    /// Signed reasoning (Claude `thinking` blocks with a signature,
    /// `reasoning_details`) is kept: Anthropic requires it verbatim, and this
    /// pass runs before format translation. An OpenAI Chat target still strips
    /// the Responses-only `reasoning_details` / `provider_metadata` fields at
    /// dispatch (`chat_core::strip_stateful_history`).
    pub strip_historical_reasoning: bool,
    /// Runtime model-capability catalog (context windows / modalities).
    pub model_catalog_auto_update: bool,
    pub model_catalog_ttl_hours: u64,
    pub model_catalog_url: String,
    /// mnfst data.json URL for opt-in free-catalog sync (phase 3). The
    /// URL alone never enables sync; the persisted opt-in does.
    pub free_catalog_sync_url: String,
    /// Env/TOML opt-in pin for the built-in free lane; `None` = the
    /// persisted dashboard setting / grandfathering decides (default off
    /// for a fresh install — no boot egress until the operator opts in).
    pub opencode_free_enabled: Option<bool>,
    /// Discover the anonymous OpenCode Zen free roster from the live directory.
    pub opencode_free_auto_update: bool,
    pub opencode_free_ttl_seconds: u64,
    pub opencode_free_url: String,
    /// How free-lane models authenticate: `auto` rotates the provider's
    /// managed account keys and falls back to the anonymous credential,
    /// `key` also uses the env/config key, `public` is always anonymous.
    pub opencode_free_credential_mode: crate::opencode_free_budget::CredentialMode,
    /// Local UTC-day request ceiling per managed account (default 200). The
    /// upstream ceiling is undocumented, so this is a budget to spend against,
    /// tightened per window by `opencode_free_learned_limit`.
    pub opencode_free_daily_limit_per_account: u64,
    /// Local UTC-day request ceiling of the anonymous `public` credential.
    pub opencode_free_daily_limit_public: u64,
    /// Learn the real ceiling from observed `429 FreeUsageLimitError` answers
    /// (`learned_limit = min(learned, used_at_429)`, persisted across windows)
    /// and skip locally afterwards.
    pub opencode_free_learned_limit: bool,
    /// Days after which a stale learned ceiling is raised by 20 % per elapsed
    /// period (0 = never re-evaluate).
    pub opencode_free_learned_limit_ttl_days: u64,
    /// Requests a single account may have in flight before the request rotates
    /// to a sibling (0 = unlimited).
    pub opencode_free_max_in_flight_per_account: usize,
    /// Retry once on a warm (already accepted) session when a fresh session is
    /// refused with a long `Retry-After`, before treating it as quota
    /// exhaustion.
    pub opencode_free_session_fallback: bool,
    /// Daily-class 429s observed after fewer accepted requests than this are
    /// treated as suspected session admission (short cooldown only, no learned
    /// ceiling, no whole-window park). 0 keeps the old behaviour.
    pub opencode_free_learned_min_samples: u64,
    /// Cooldown of one suspected low-usage refusal.
    pub opencode_free_short_quota_cooldown_secs: u64,
    /// Anonymous free-lane egress pool: each entry is an independent upstream
    /// quota bucket (HTTP CONNECT / SOCKS5 / SOCKS5H proxy). Empty keeps the
    /// historical direct dial.
    pub opencode_free_proxy_pool: Vec<String>,
    /// Cap on proxy exits one request may try (also bounded by the pool size).
    pub opencode_free_max_proxy_exits: usize,
    /// Short cooldown of a proxy exit whose tunnel failed.
    pub opencode_free_proxy_cooldown_secs: u64,
    /// Filename of the persisted conversation-session memo inside the data dir.
    pub opencode_free_session_memo_file: String,
    /// Discover OpenCode Go rolling/weekly/monthly subscription usage.
    pub opencode_quota_auto_update: bool,
    pub opencode_quota_ttl_seconds: u64,
    /// Sync provider `synced_models` from upstream `/models` endpoints.
    pub provider_sync_auto_update: bool,
    /// Cadence in seconds. Sub-hour values are the point of the seconds knob:
    /// they make the background loop observable in a test or a smoke run.
    pub provider_sync_ttl_seconds: u64,
    /// Operator's Artificial Analysis API key (opt-in quality term for the
    /// `decision` strategy; see `aa_quality`). `None` = feature off: no
    /// fetch, no scoring change. Never logged or returned by an endpoint.
    pub aa_api_key: Option<String>,
    /// Daily background revalidation of the Artificial Analysis snapshot.
    /// Only meaningful with `aa_api_key` set; the persisted daily request
    /// cap applies regardless.
    pub aa_auto_update: bool,
    pub log_level: String,
    /// Browser origins explicitly allowed cross-origin (env
    /// `OMNIROUTE_CORS_ALLOWED_ORIGINS`, alias `ALLOWED_ORIGINS`),
    /// unioned with the dashboard-managed settings list. Explicit
    /// origins may read and mutate, including on the session
    /// cookie; loopback dev origins may read and mutate only with
    /// an explicit API credential; there is no allow-any value.
    pub cors_allowed_origins: Vec<String>,
    /// Extra `Host` header values accepted by the DNS-rebinding guard
    /// (env `OMNIROUTE_ALLOWED_HOSTS`, comma-separated; `*.example.com`
    /// matches subdomains; an entry with a port matches only that
    /// port). Loopback hosts, the bind host, and explicitly
    /// CORS-allowlisted origin hosts are always allowed;
    /// private/link-local IP literals only on a non-loopback bind.
    /// No request skips the guard, Bearer or not.
    pub allowed_hosts: Vec<String>,
    /// Reverse-proxy peers whose forwarded headers may be trusted
    /// (`OMNIROUTE_TRUSTED_PROXIES`, comma-separated IPs or CIDRs).
    /// Loopback peers are always trusted (same-host proxy); any other
    /// peer's `X-Forwarded-*` is ignored unless listed here.
    pub trusted_proxies: Vec<String>,
    /// Bootstrap dashboard password (`OMNIROUTE_ADMIN_PASSWORD`, process
    /// env only). Carried on the config so `AppState` never reads the
    /// process environment itself: tests construct a `Config` directly
    /// and get the deterministic CHANGEME bootstrap regardless of the
    /// ambient environment or sibling tests mutating it.
    pub admin_password: Option<String>,
    /// Durable-history retention override
    /// (`OMNIROUTE_HISTORY_RETENTION_DAYS`, process env only); `None`
    /// keeps the settings document / built-in default precedence.
    pub history_retention_days: Option<u64>,
}

/// True when `path` is (or looks like) the TypeScript OmniRoute data dir:
/// its default `~/.omniroute`, or any directory holding its
/// `storage.sqlite`. The two gateways must never share a data dir — the TS
/// build's `provider-credentials.json` has the same name and schema as
/// ours, so sharing silently imports the other gateway's providers (the
/// "mystery provider I never added" report) and writes Rust state into
/// the TS install.
pub fn is_ts_omniroute_data_dir(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == ".omniroute")
        || path.join("storage.sqlite").exists()
}

fn resolve_data_dir_from(
    explicit: Option<PathBuf>,
    generic: Option<PathBuf>,
    home: PathBuf,
) -> PathBuf {
    if let Some(d) = explicit.filter(|d| !d.as_os_str().is_empty()) {
        return d;
    }
    // `DATA_DIR` is the TS gateway's variable, kept as a fallback for
    // operators who set it for this gateway — but never when it points at
    // the TS install itself. A desktop session or shell profile that
    // exports it for TS must not redirect a fresh Rust install into the
    // TS data dir; `OMNIROUTE_DATA_DIR` remains the explicit override
    // and always wins, even pointed at a TS-shaped path.
    if let Some(d) = generic.filter(|d| !d.as_os_str().is_empty()) {
        if is_ts_omniroute_data_dir(&d) {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                eprintln!(
                    "warning: ignoring DATA_DIR={} — that is the TypeScript \
                     OmniRoute data dir; using ~/.omniroute-rust instead. \
                     Set OMNIROUTE_DATA_DIR to choose this gateway's data dir.",
                    d.display()
                );
            });
        } else {
            return d;
        }
    }
    home.join(".omniroute-rust")
}

/// Find the data dir: `$OMNIROUTE_DATA_DIR` → `$DATA_DIR` (unless it is
/// the TS gateway's dir, see [`is_ts_omniroute_data_dir`]) →
/// `~/.omniroute-rust`.
pub fn resolve_data_dir() -> PathBuf {
    let home = home_dir();
    let dir = resolve_data_dir_from(
        std::env::var_os("OMNIROUTE_DATA_DIR").map(PathBuf::from),
        std::env::var_os("DATA_DIR").map(PathBuf::from),
        home,
    );
    if dir.is_relative() {
        // A relative data dir silently follows the cwd: secrets land
        // wherever the supervisor happened to start us. Pin it to an
        // absolute path and say so once.
        static WARNED: std::sync::Once = std::sync::Once::new();
        let absolute = std::path::absolute(&dir).unwrap_or_else(|_| dir.clone());
        WARNED.call_once(|| {
            eprintln!(
                "warning: data dir {} is relative; using {} (set OMNIROUTE_DATA_DIR to an absolute path)",
                dir.display(),
                absolute.display()
            );
        });
        return absolute;
    }
    dir
}

/// The operator's home: `$HOME`, then `$USERPROFILE`, then the passwd
/// entry for our uid. Never the cwd: with HOME unset under a
/// supervisor, `./.omniroute-rust` put secrets wherever cwd was.
fn passwd_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let uid = unsafe { libc_getuid() };
        let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
        for line in passwd.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() < 6 {
                continue;
            }
            if fields[2].parse::<u32>().ok() == Some(uid) && !fields[5].is_empty() {
                return Some(PathBuf::from(fields[5]));
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// Persist compression settings into `<data_dir>/omniroute.toml` under the
/// `[compression]` table, so dashboard changes survive a restart.
///
/// The rest of the file (server / providers / combos / thinking) is preserved:
/// the document is parsed, only the `compression` key is replaced, and the
/// result is written back atomically (temp file + rename).
///
/// Returns the path of the written file.
pub fn persist_compression_config(
    data_dir: &std::path::Path,
    c: &crate::compression::CompressionConfig,
) -> Result<std::path::PathBuf, String> {
    let path = data_dir.join("omniroute.toml");

    // A corrupt omniroute.toml must never be "repaired" by overwriting it:
    // the file also carries [server], provider tuning (possibly API keys)
    // and combos, and replacing it with a lone [compression] table would
    // destroy all of that because one dashboard edit landed while the file
    // had a typo. Refuse and leave the bytes untouched for the operator.
    let mut root: toml::Value = match crate::read_regular_file_to_string(&path) {
        Ok(text) if text.trim().is_empty() => toml::Value::Table(Default::default()),
        Ok(text) => toml::from_str(&text).map_err(|e| {
            format!(
                "refusing to overwrite {}: it does not parse ({e});                  fix the file, then save compression settings again",
                path.display()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            toml::Value::Table(Default::default())
        }
        Err(e) => {
            return Err(format!(
                "refusing to overwrite {}: it could not be read ({e})",
                path.display()
            ))
        }
    };
    if !root.is_table() {
        return Err(format!(
            "refusing to overwrite {}: top level is not a TOML table",
            path.display()
        ));
    }

    let table =
        toml::Value::try_from(c).map_err(|e| format!("serialize compression config: {e}"))?;
    root.as_table_mut()
        .ok_or_else(|| "omniroute.toml is not a table".to_string())?
        .insert("compression".to_string(), table);

    let text = toml::to_string_pretty(&root).map_err(|e| format!("render omniroute.toml: {e}"))?;

    std::fs::create_dir_all(data_dir).map_err(|e| format!("create data dir: {e}"))?;
    // omniroute.toml can carry provider API keys, so it gets the same
    // treatment as every other secret document: unique temp file, fsync,
    // rename, mode 0600 — not a fixed-name world-readable temp file.
    crate::write_secret_file(&path, &text)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// Parse an `.env` file (KEY=VALUE lines, `#` comments, quotes stripped).
pub fn parse_env_file(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    // A UTF-8 BOM must not corrupt the first key.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim().trim_start_matches('\u{feff}');
        let mut v = v.trim().to_string();
        if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            v = v[1..v.len() - 1].to_string();
        } else if let Some(idx) = v.find(" #") {
            // Unquoted inline comment: `KEY=value # note`.
            v = v[..idx].trim_end().to_string();
        }
        if !k.is_empty() {
            // First wins, matching layer precedence; a duplicate later
            // in the file must not silently override — or silently
            // vanish: name it so the operator sees which value won.
            if map.contains_key(k) {
                eprintln!(
                    "warning: duplicate .env key {k}; the first value wins and the later one is ignored"
                );
            }
            map.entry(k.to_string()).or_insert(v);
        }
    }
    map
}

/// loadEnvFile parity: first file wins per variable.
pub fn load_env_layers(data_dir: &Path) -> HashMap<String, String> {
    let mut merged = HashMap::new();
    let candidates = [
        data_dir.join(".env"),
        home_dir().join(".omniroute-rust").join(".env"),
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".env"),
    ];
    for path in candidates {
        if let Ok(text) = crate::read_regular_file_to_string(&path) {
            for (k, v) in parse_env_file(&text) {
                // `KEY=` is unset, not an empty override: it must not shadow
                // a real value in a later layer (or read as host="" /
                // api_key=Some("")).
                if !v.trim().is_empty() {
                    merged.entry(k).or_insert(v);
                }
            }
        }
    }
    merged
}

fn home_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
    {
        return PathBuf::from(home);
    }
    if let Some(home) = passwd_home() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!(
                "warning: HOME is unset; using passwd home {} for the data dir (set HOME or OMNIROUTE_DATA_DIR to choose)",
                home.display()
            );
        });
        return home;
    }
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "warning: HOME is unset and no passwd home found; data dir falls back to the current directory — set OMNIROUTE_DATA_DIR"
        );
    });
    PathBuf::from(".")
}

/// Read provider-credentials.json from the data dir (same filename/schema as
/// the TS gateway). Accepts both:
///   {"providers": {"<id>": {...}}} and flat {"<id>": {...}}
pub fn load_credentials_file(
    data_dir: &Path,
) -> anyhow::Result<HashMap<String, ProviderCredentials>> {
    let path = data_dir.join("provider-credentials.json");
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = crate::read_regular_file_to_string(&path)?;
    let root: serde_json::Value = serde_json::from_str(&text)?;
    let obj = root
        .get("providers")
        .and_then(|p| p.as_object())
        .cloned()
        .or_else(|| root.as_object().cloned())
        .unwrap_or_default();
    let mut out = HashMap::new();
    for (id, v) in obj {
        let creds: ProviderCredentials = serde_json::from_value(v)?;
        out.insert(id, creds);
    }
    Ok(out)
}

impl Default for Config {
    /// The documented baseline: no env vars, no `omniroute.toml`, no
    /// credentials file. `load` layers every one of those on top of these
    /// values, so a field left unset here is a field nobody configured.
    ///
    /// Zeroes are not a safe stand-in: a `max_body_bytes` of 0 rejects every
    /// request and a `request_timeout_ms` of 0 disables the timeout entirely,
    /// so this mirrors the constants `load` falls back to.
    fn default() -> Self {
        let opencode_free = crate::config::resolve_opencode_free_settings(
            &|_: &str| None,
            &OpenCodeFreeTuning::default(),
        );
        Self {
            host: "127.0.0.1".to_string(),
            port: DEFAULT_PORT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            data_dir: std::path::PathBuf::new(),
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
            credentials: std::collections::HashMap::new(),
            tuning: Default::default(),
            combos: Vec::new(),
            compression: crate::compression::CompressionConfig::default(),
            thinking_mode: "passthrough".into(),
            thinking_budget: None,
            strip_historical_reasoning: true,
            model_catalog_auto_update: false,
            model_catalog_ttl_hours: 24,
            model_catalog_url: crate::model_catalog::CATALOG_URL.to_string(),
            free_catalog_sync_url: crate::free_catalog_sync::MNFST_DATA_URL.to_string(),
            opencode_free_enabled: opencode_free.enabled,
            opencode_free_auto_update: true,
            opencode_free_ttl_seconds: crate::opencode_free::DEFAULT_REFRESH_SECONDS,
            opencode_free_url: crate::opencode_free::ZEN_BASE_URL.to_string(),
            opencode_free_credential_mode: opencode_free.credential_mode,
            opencode_free_daily_limit_per_account: opencode_free.daily_limit_per_account,
            opencode_free_daily_limit_public: opencode_free.daily_limit_public,
            opencode_free_learned_limit: opencode_free.learned_limit,
            opencode_free_learned_limit_ttl_days: opencode_free.learned_limit_ttl_days,
            opencode_free_max_in_flight_per_account: opencode_free.max_in_flight_per_account,
            opencode_free_session_fallback: opencode_free.session_fallback,
            opencode_free_learned_min_samples: opencode_free.learned_min_samples,
            opencode_free_short_quota_cooldown_secs: opencode_free.short_quota_cooldown_secs,
            opencode_free_proxy_pool: opencode_free.proxy_pool,
            opencode_free_max_proxy_exits: opencode_free.max_proxy_exits,
            opencode_free_proxy_cooldown_secs: opencode_free.proxy_cooldown_secs,
            opencode_free_session_memo_file: opencode_free.session_memo_file,
            opencode_quota_auto_update: true,
            opencode_quota_ttl_seconds: 300,
            provider_sync_auto_update: true,
            provider_sync_ttl_seconds: DEFAULT_PROVIDER_SYNC_TTL_SECONDS.max(1),
            aa_api_key: None,
            aa_auto_update: true,
            log_level: "info".into(),
            cors_allowed_origins: Vec::new(),
            allowed_hosts: Vec::new(),
            trusted_proxies: Vec::new(),
            admin_password: None,
            history_retention_days: None,
        }
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("data_dir", &self.data_dir)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_aa_api_key", &self.aa_api_key.is_some())
            .field("credential_providers", &self.credentials.len())
            .field("tuning_providers", &self.tuning.len())
            .field("combos", &self.combos.len())
            .finish_non_exhaustive()
    }
}

/// Parse `OMNIROUTE_HISTORY_RETENTION_DAYS`. Invalid values warn
/// naming the value instead of silently keeping the default window:
/// a typo'd retention is a data-loss/retention policy the operator
/// believes is in force when it is not (batch-2 G4 F7). Empty =
/// unset; over-ceiling clamps with a warning.
fn parse_history_retention_days(raw: Option<&str>) -> Option<u64> {
    let v = raw.map(str::trim).filter(|v| !v.is_empty())?;
    match v.parse::<u64>() {
        Ok(0) => {
            tracing::warn!(
                value = v,
                "OMNIROUTE_HISTORY_RETENTION_DAYS must be at least 1; ignoring"
            );
            None
        }
        Ok(days) => {
            let clamped = crate::history::clamp_retention_days(days);
            if clamped != days {
                tracing::warn!(
                    value = v,
                    clamped,
                    "OMNIROUTE_HISTORY_RETENTION_DAYS over ceiling; clamped"
                );
            }
            Some(clamped)
        }
        Err(_) => {
            tracing::warn!(
                value = v,
                "invalid OMNIROUTE_HISTORY_RETENTION_DAYS; ignoring"
            );
            None
        }
    }
}

impl Config {
    /// Load full configuration. `port_override` comes from the CLI `--port`.
    pub fn load(port_override: Option<u16>) -> anyhow::Result<Self> {
        Self::load_from(resolve_data_dir(), port_override)
    }

    /// Load configuration for an explicit data dir, layering the process
    /// environment over that dir's `.env` files. Callers that already know
    /// the data dir (tests above all) must use this instead of mutating
    /// `OMNIROUTE_DATA_DIR`: the process environment is shared by every
    /// parallel test in the binary, so one test's set/remove pair can
    /// redirect a sibling's load into the wrong directory.
    pub fn load_from(data_dir: PathBuf, port_override: Option<u16>) -> anyhow::Result<Self> {
        Self::load_with_process_env(data_dir, port_override, &|k| std::env::var(k).ok())
    }

    /// [`Self::load_from`] with the process-environment reader injected,
    /// so config tests can pin the ambient layer instead of removing
    /// variables a sibling test may be relying on.
    pub(crate) fn load_with_process_env(
        data_dir: PathBuf,
        port_override: Option<u16>,
        process_env: &dyn Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let env = load_env_layers(&data_dir);
        let env_get = |k: &str| -> Option<String> {
            process_env(k)
                .filter(|v| !v.trim().is_empty())
                .or_else(|| env.get(k).cloned().filter(|v| !v.trim().is_empty()))
        };

        // port: CLI --port > PORT env > toml > 20129
        let toml_path = data_dir.join("omniroute.toml");
        if data_dir.exists() && !data_dir.is_dir() {
            anyhow::bail!("data dir {} is not a directory", data_dir.display());
        }
        let toml_file: TomlFile = if toml_path.exists() {
            let text = crate::read_regular_file_to_string(&toml_path)?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            toml::from_str(text)
                .map_err(|e| anyhow::anyhow!("parse {}: {e}", toml_path.display()))?
        } else {
            TomlFile::default()
        };

        // An explicitly set but invalid PORT must fail loudly: silently
        // falling back to 20129 leaves every client dialing the port
        // the operator asked for while the gateway listens elsewhere.
        let env_port = match (port_override, env_get("PORT")) {
            (None, Some(raw)) => Some(
                raw.trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| {
                        anyhow::anyhow!("invalid PORT {raw:?}: expected 1..=65535")
                    })?,
            ),
            _ => None,
        };
        let port = port_override
            .or(env_port)
            .or(toml_file.server.port)
            .unwrap_or(DEFAULT_PORT);

        if port == 0 {
            anyhow::bail!("port 0 is not a usable listen port; set PORT/--port to 1..=65535");
        }
        let host = env_get("HOST")
            .or_else(|| toml_file.server.host.clone())
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let host = host.trim().trim_matches(|c| c == '[' || c == ']').to_string();
        if host.is_empty()
            || host.chars().any(|c| c.is_whitespace() || c.is_control())
            || host.contains('/')
        {
            anyhow::bail!("invalid HOST {host:?}: expected an IP address or hostname");
        }

        // request body cap: OMNIROUTE_MAX_BODY_BYTES env > [server] toml > 32 MiB
        let max_body_bytes = env_num(&env_get, "OMNIROUTE_MAX_BODY_BYTES")
            .or(toml_file.server.max_body_bytes)
            .unwrap_or(DEFAULT_MAX_BODY_BYTES);

        // A corrupt credentials file must not silently look like "no
        // providers configured": log it loudly, then continue with env keys
        // so the gateway still boots and the operator can fix the file.
        let mut credentials = match load_credentials_file(&data_dir) {
            Ok(credentials) => credentials,
            Err(e) => {
                tracing::error!(
                    path = %data_dir.join("provider-credentials.json").display(),
                    error = %e,
                    "provider credentials file could not be loaded;                      continuing with environment keys only"
                );
                HashMap::new()
            }
        };

        // Env-var keys: <PROVIDER>_API_KEY with provider ids uppercased and
        // dashes kept (e.g. OPENAI_API_KEY, GEMINI_API_KEY, ZAI_API_KEY,
        // OPENROUTER_API_KEY, ANTHROPIC_API_KEY...).
        //
        // Local lanes are the exception: an `OLLAMA_API_KEY` sitting in the
        // environment (commonly exported for other tools) must not by
        // itself opt the operator's loopback runtime into routing. The env
        // key only fills in a credential the operator already stored and
        // left enabled; it never creates one, and never resurrects a
        // disabled one.
        for &id in known_provider_ids() {
            let var = format!("{}_API_KEY", id.to_uppercase());
            if let Some(key) = env_get(&var) {
                if is_local_provider_id(id) {
                    match credentials.get_mut(id) {
                        Some(existing) if existing.enabled != Some(false) => {
                            existing.api_key = Some(key);
                        }
                        _ => continue,
                    }
                } else {
                    credentials.entry(id.to_string()).or_default().api_key = Some(key);
                }
            }
        }

        let tuning = toml_file.providers;
        let combos = toml_file.combos;
        // Same stored-config rule as combos.json: an unknown strategy in
        // omniroute.toml warns and orders as `priority`; it never blocks boot.
        for combo in &combos {
            if let Some(strategy) = combo.strategy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !crate::router::combo::is_known_strategy(strategy) {
                    tracing::warn!(
                        combo = %combo.name,
                        strategy,
                        "config combo has an unknown strategy; ordering falls back to priority until it is fixed"
                    );
                }
            }
        }
        let compression = crate::compression::CompressionConfig::from_toml_and_env(
            toml_file.compression.as_ref(),
            &|k| env_get(k),
        );
        let thinking_mode = env_get("OMNIROUTE_THINKING_MODE")
            .or(toml_file.thinking.mode)
            .unwrap_or_else(|| "passthrough".into());
        let thinking_budget = env_num(&env_get, "OMNIROUTE_THINKING_BUDGET")
            .or(toml_file.thinking.budget);
        // Default on: the flag only ever removes redundant input, and its
        // absence measurably degraded reasoning variety.
        let strip_historical_reasoning = env_bool(&env_get, "OMNIROUTE_STRIP_HISTORICAL_REASONING")
            .unwrap_or(true);
        // Opt-in: this fetches unsigned third-party metadata
        // (models.dev) that steers routing limits. The built-in
        // snapshot + any cached copy serve until the operator
        // enables refresh, matching the free-catalog sync rule.
        let model_catalog_auto_update = env_bool(&env_get, "OMNIROUTE_MODEL_CATALOG_AUTOUPDATE")
            .unwrap_or(false);
        let model_catalog_ttl_hours = env_num(&env_get, "OMNIROUTE_MODEL_CATALOG_TTL_HOURS")
            .unwrap_or(24);
        let model_catalog_url = env_get("OMNIROUTE_MODEL_CATALOG_URL")
            .unwrap_or_else(|| crate::model_catalog::CATALOG_URL.to_string());
        let free_catalog_sync_url = env_get("OMNIROUTE_FREE_CATALOG_SYNC_URL")
            .unwrap_or_else(|| crate::free_catalog_sync::MNFST_DATA_URL.to_string());
        // OpenCode lanes: the anonymous Zen free roster is discovered from the
        // live directory (~7 KB), so its cadence can be much shorter than the
        // models.dev capability catalog.
        let opencode_free_auto_update = env_bool(&env_get, "OMNIROUTE_OPENCODE_FREE_AUTOUPDATE")
            .unwrap_or(true);
        // The Zen directory is a slow-moving roster (~7 KB); 12h is plenty.
        // Availability is learned per request (`record_verdict`), and the
        // composite ranking is recomputed continuously at read time, so a
        // shorter directory cadence buys nothing.
        let opencode_free_ttl_seconds = env_num(&env_get, "OMNIROUTE_OPENCODE_FREE_TTL_SECONDS")
            .unwrap_or(crate::opencode_free::DEFAULT_REFRESH_SECONDS);
        let opencode_free_url = env_get("OMNIROUTE_OPENCODE_FREE_URL")
            .unwrap_or_else(|| crate::opencode_free::ZEN_BASE_URL.to_string());
        // Free-lane credential mode and local budget: env > [opencode_free] >
        // defaults. `OMNIROUTE_OPENCODE_FREE_USE_KEY` keeps working as a legacy
        // alias of the `key`/`public` modes.
        let opencode_free_settings = resolve_opencode_free_settings(&env_get, &toml_file.opencode_free);
        // OpenCode Go publishes rolling/weekly/monthly subscription usage.
        let opencode_quota_auto_update = env_bool(&env_get, "OMNIROUTE_OPENCODE_QUOTA_AUTOUPDATE")
            .unwrap_or(true);
        let opencode_quota_ttl_seconds = env_num(&env_get, "OMNIROUTE_OPENCODE_QUOTA_TTL_SECONDS")
            .unwrap_or(300);
        // Sync provider synced_models from upstream /models.
        let provider_sync_auto_update = env_bool(&env_get, "OMNIROUTE_PROVIDER_SYNC_AUTOUPDATE")
            .unwrap_or(true);
        // Seconds win so the cadence can be dialled below one hour for tests
        // and smoke runs; the hours variable stays as the coarse-grained knob.
        let provider_sync_ttl_seconds = env_num::<u64>(&env_get, "OMNIROUTE_PROVIDER_SYNC_TTL_SECONDS")
            .or_else(|| {
                env_num::<u64>(&env_get, "OMNIROUTE_PROVIDER_SYNC_TTL_HOURS")
                    .map(|h| h.max(1).saturating_mul(3_600))
            })
            .unwrap_or(DEFAULT_PROVIDER_SYNC_TTL_SECONDS)
            .max(1);
        // Artificial Analysis quality data: opt-in via the operator's own
        // key (env wins over [artificial_analysis]); placeholder values
        // count as unset so a copied example config cannot enable fetches.
        let aa_api_key = env_get("OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY")
            .or_else(|| env_get("ARTIFICIAL_ANALYSIS_API_KEY"))
            .or_else(|| env_get("OMNIROUTE_AA_API_KEY"))
            .or_else(|| toml_file.artificial_analysis.api_key.clone())
            .filter(|key| is_usable_api_key(key));
        let aa_auto_update = env_bool(&env_get, "OMNIROUTE_ARTIFICIAL_ANALYSIS_AUTOUPDATE")
            .or_else(|| env_bool(&env_get, "OMNIROUTE_AA_QUALITY_AUTOUPDATE"))
            .or(toml_file.artificial_analysis.auto_update)
            .unwrap_or(true);
        // Report the filter the subscriber actually uses (RUST_LOG
        // wins), not just OMNIROUTE_LOG.
        let log_level = resolve_log_filter(
            process_env("RUST_LOG"),
            env_get("OMNIROUTE_LOG"),
            None,
        );
        // Invalid entries (including `*`) are dropped with a warning, never
        // widened into an allow-any.
        let cors_allowed_origins = env_get("OMNIROUTE_CORS_ALLOWED_ORIGINS")
            .or_else(|| env_get("ALLOWED_ORIGINS"))
            .map(|raw| {
                raw.split(',')
                    .filter_map(|entry| {
                        let entry = entry.trim();
                        if entry.is_empty() {
                            return None;
                        }
                        match crate::server::settings::normalize_cors_origin(entry) {
                            Some(origin) => Some(origin),
                            None => {
                                tracing::warn!(
                                    origin = entry,
                                    "ignoring invalid CORS allowed origin (expected scheme://host[:port])"
                                );
                                None
                            }
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let allowed_hosts = env_get("OMNIROUTE_ALLOWED_HOSTS")
            .map(|raw| {
                raw.split(',')
                    .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
                    .filter(|h| !h.is_empty() && h != "*")
                    .collect()
            })
            .unwrap_or_default();

        // A .env OMNIROUTE_ADMIN_PASSWORD is deliberately NOT honoured
        // (process env only) — but never silently: the operator who
        // put it there believes the password is set.
        if process_env("OMNIROUTE_ADMIN_PASSWORD")
            .filter(|v| !v.is_empty())
            .is_none()
            && env
                .get("OMNIROUTE_ADMIN_PASSWORD")
                .is_some_and(|v| !v.trim().is_empty())
        {
            tracing::warn!(
                "OMNIROUTE_ADMIN_PASSWORD in .env is ignored (process environment only); the dashboard password is NOT pinned by that file"
            );
        }
        let trusted_proxies = env_get("OMNIROUTE_TRUSTED_PROXIES")
            .map(|raw| {
                raw.split(',')
                    .map(|h| h.trim().to_string())
                    .filter(|h| !h.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        Ok(Self {
            host,
            port,
            max_body_bytes,
            data_dir,
            api_key: usable_master_key(env_get("OMNIROUTE_API_KEY")),
            // Both spellings work for the timeout group: the bare upstream
            // names and the OMNIROUTE_-prefixed forms every other knob
            // uses. The prefixed form wins when both are set.
            request_timeout_ms: env_timeout_ms(&env_get, "REQUEST_TIMEOUT_MS", REQUEST_TIMEOUT_MS),
            connect_timeout_ms: env_timeout_ms(
                &env_get,
                "FETCH_CONNECT_TIMEOUT_MS",
                CONNECT_TIMEOUT_MS,
            ),
            stream_idle_timeout_ms: env_timeout_ms(
                &env_get,
                "STREAM_IDLE_TIMEOUT_MS",
                STREAM_IDLE_TIMEOUT_MS,
            ),
            heartbeat_ms: env_timeout_ms(
                &env_get,
                "SSE_HEARTBEAT_INTERVAL_MS",
                SSE_HEARTBEAT_INTERVAL_MS,
            ),
            readiness_timeout_ms: env_timeout_ms(
                &env_get,
                "STREAM_READINESS_TIMEOUT_MS",
                STREAM_READINESS_TIMEOUT_MS,
            ),
            readiness_max_timeout_ms: env_timeout_ms(
                &env_get,
                "STREAM_READINESS_MAX_TIMEOUT_MS",
                STREAM_READINESS_MAX_TIMEOUT_MS,
            ),
            disconnect_grace_ms: env_timeout_ms(
                &env_get,
                "STREAM_DISCONNECT_GRACE_PERIOD_MS",
                DISCONNECT_GRACE_MS,
            ),
            rate_rpm: env_num(&env_get, "OMNIROUTE_REQUESTS_PER_MINUTE")

                .unwrap_or(DEFAULT_RATE_RPM),
            rate_min_interval_ms: env_num(&env_get, "OMNIROUTE_MIN_TIME_BETWEEN_REQUESTS_MS")
                .unwrap_or(DEFAULT_RATE_MIN_INTERVAL_MS),
            rate_concurrent_requests: env_num(&env_get, "OMNIROUTE_CONCURRENT_REQUESTS")
                .unwrap_or(DEFAULT_RATE_CONCURRENCY),
            rate_max_wait_ms: env_num(&env_get, "RATE_LIMIT_MAX_WAIT_MS")
                .unwrap_or(DEFAULT_RATE_MAX_WAIT_MS),
            rate_auto_enable_api_key_providers: env_bool(&env_get, "RATE_LIMIT_AUTO_ENABLE_API_KEY")
                .unwrap_or(true),
            credentials,
            tuning,
            combos,
            compression,
            thinking_mode,
            thinking_budget,
            strip_historical_reasoning,
            model_catalog_auto_update,
            model_catalog_ttl_hours,
            model_catalog_url,
            free_catalog_sync_url,
            opencode_free_enabled: opencode_free_settings.enabled,
            opencode_free_auto_update,
            opencode_free_ttl_seconds,
            opencode_free_url,
            opencode_free_credential_mode: opencode_free_settings.credential_mode,
            opencode_free_daily_limit_per_account: opencode_free_settings
                .daily_limit_per_account,
            opencode_free_daily_limit_public: opencode_free_settings.daily_limit_public,
            opencode_free_learned_limit: opencode_free_settings.learned_limit,
            opencode_free_learned_limit_ttl_days: opencode_free_settings
                .learned_limit_ttl_days,
            opencode_free_max_in_flight_per_account: opencode_free_settings
                .max_in_flight_per_account,
            opencode_free_session_fallback: opencode_free_settings.session_fallback,
            opencode_free_session_memo_file: opencode_free_settings.session_memo_file,
            opencode_free_learned_min_samples: opencode_free_settings.learned_min_samples,
            opencode_free_short_quota_cooldown_secs: opencode_free_settings
                .short_quota_cooldown_secs,
            opencode_free_proxy_pool: opencode_free_settings.proxy_pool,
            opencode_free_max_proxy_exits: opencode_free_settings.max_proxy_exits,
            opencode_free_proxy_cooldown_secs: opencode_free_settings.proxy_cooldown_secs,
            opencode_quota_auto_update,
            opencode_quota_ttl_seconds,
            provider_sync_auto_update,
            provider_sync_ttl_seconds,
            aa_api_key,
            aa_auto_update,
            log_level,
            cors_allowed_origins,
            allowed_hosts,
            trusted_proxies,
            // Process env only, matching the historical AppState read:
            // a `.env` layer must not silently pin the dashboard password.
            admin_password: process_env("OMNIROUTE_ADMIN_PASSWORD")
                .filter(|v| !v.is_empty()),
            history_retention_days: parse_history_retention_days(
                process_env("OMNIROUTE_HISTORY_RETENTION_DAYS").as_deref(),
            ),
        })
    }

    /// Build the effective registry: static entries + dynamic families from
    /// credentials/tuning, skipping disabled providers and those without keys
    /// (except local providers which need no auth).
    pub fn effective_registry(&self) -> Arc<Registry> {
        let reg = Registry::new(crate::registry::static_registry());

        // dynamic families from credentials
        let mut dyn_ids: Vec<String> = self.credentials.keys().cloned().collect();
        dyn_ids.sort();
        for id in dyn_ids {
            if id.starts_with("openai-compatible") || id.starts_with("anthropic-compatible") {
                let c = self.credentials.get(&id).cloned().unwrap_or_default();
                if c.enabled == Some(false) {
                    continue;
                }
                // A configured-but-placeholder base must not silently become
                // the family's public API default (`requireCompatibleBaseUrl`
                // parity): skip the family entirely and let the request-time
                // guard surface the configuration error. A missing base is
                // still allowed — the guard reports it at request time.
                if let Some(base) = c.base_url.as_deref() {
                    if !is_usable_base_url(base) {
                        tracing::warn!(provider = %id, base_url = %crate::redact_url_for_log(base), "skipping compatible credential: placeholder baseUrl");
                        continue;
                    }
                }
                reg.register_dynamic_with(
                    &id,
                    c.base_url.clone(),
                    c.api_type.clone(),
                    c.chat_path.clone(),
                    c.model_list.clone(),
                    crate::registry::DynamicFlags {
                        requires_plain_string_content: c.requires_plain_string_content,
                        ..Default::default()
                    },
                );
            }
        }
        // dynamic families from toml tuning
        let mut tune_ids: Vec<String> = self.tuning.keys().cloned().collect();
        tune_ids.sort();
        for id in tune_ids {
            if id.starts_with("openai-compatible") || id.starts_with("anthropic-compatible") {
                let t = self.tuning.get(&id).cloned().unwrap_or_default();
                if t.enabled == Some(false) {
                    continue;
                }
                if let Some(base) = t.base_url.as_deref() {
                    if !is_usable_base_url(base) {
                        tracing::warn!(provider = %id, base_url = %crate::redact_url_for_log(base), "skipping compatible tuning: placeholder baseUrl");
                        continue;
                    }
                }
                reg.register_dynamic_with(
                    &id,
                    t.base_url.clone(),
                    t.api_type.clone(),
                    t.chat_path.clone(),
                    t.models.clone(),
                    crate::registry::DynamicFlags {
                        requires_plain_string_content: t.requires_plain_string_content,
                        ..Default::default()
                    },
                );
            }
        }
        Arc::new(reg)
    }

    /// Providers with a usable credential (api key or local no-auth).
    pub fn providers_with_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let reg = self.effective_registry();
        for id in reg.ids() {
            let local = reg.get(&id).map(|e| e.is_local).unwrap_or(false);
            let has_key = self.api_key_for(&id).is_some();
            let placeholder_base = self
                .credentials
                .get(&id)
                .and_then(|c| c.base_url.as_deref())
                .or_else(|| self.tuning.get(&id).and_then(|t| t.base_url.as_deref()))
                .is_some_and(|base| !is_usable_base_url(base));
            // Local lanes (Ollama/LM Studio) are normal listed
            // providers, but mere registration must not make them
            // routable candidates — only an explicit, enabled credential,
            // tuning entry, or dashboard connection opts them in. A
            // disabled credential/tuning entry is the operator switching
            // the lane off, not an opt-in, and a stray key on a disabled
            // entry must not resurrect it through `has_key` either.
            // Otherwise every request expands onto a possibly-absent
            // 127.0.0.1 runtime and quota-gated answers turn into 502s.
            let local_configured = self
                .credentials
                .get(&id)
                .is_some_and(|c| c.enabled != Some(false))
                || self
                    .tuning
                    .get(&id)
                    .is_some_and(|t| t.enabled != Some(false));
            let usable = if local { local_configured } else { has_key };
            if usable && !placeholder_base {
                out.push(id);
            }
        }
        out
    }

    /// Resolve API key for a provider. One precedence for key, base URL
    /// and enabled (see `base_url_for`): the credentials layer wins as a
    /// unit over tuning, and a disabled credentials entry disables the
    /// provider instead of letting tuning resurrect it with another pair.
    pub fn api_key_for(&self, provider: &str) -> Option<String> {
        if let Some(c) = self.credentials.get(provider) {
            if c.enabled == Some(false) {
                return None;
            }
            if let Some(k) = c.api_key.clone().filter(|k| is_usable_api_key(k)) {
                return Some(k);
            }
        }
        if let Some(t) = self.tuning.get(provider) {
            if t.enabled != Some(false) {
                if let Some(k) = t.api_key.clone().filter(|k| is_usable_api_key(k)) {
                    return Some(k);
                }
            }
        }
        None
    }

    pub fn tuning_for(&self, provider: &str) -> Option<&ProviderTuning> {
        self.tuning.get(provider)
    }

    pub fn base_url_for(&self, reg: &Registry, provider: &str) -> Option<String> {
        // Same precedence as `api_key_for`: credentials, then tuning,
        // then the registry default. A disabled credentials entry
        // disables the provider (no base to dial).
        let normalized = |b: &str| crate::opencode_free::normalize_base(provider, b);
        if let Some(c) = self.credentials.get(provider) {
            if c.enabled == Some(false) {
                return None;
            }
            if let Some(b) = c.base_url.as_ref().filter(|b| is_usable_base_url(b)) {
                return Some(normalized(b).unwrap_or_else(|| b.clone()));
            }
        }
        if let Some(t) = self.tuning.get(provider) {
            if t.enabled != Some(false) {
                if let Some(b) = t.base_url.as_ref().filter(|b| is_usable_base_url(b)) {
                    return Some(normalized(b).unwrap_or_else(|| b.clone()));
                }
            }
        }
        reg.get(provider)
            .map(|e| e.base_url.clone())
            .filter(|b| is_usable_base_url(b))
    }

    pub fn auth_type_for(&self, reg: &Registry, provider: &str) -> AuthType {
        reg.get(provider)
            .map(|e| e.auth_type)
            .unwrap_or(AuthType::ApiKey)
    }

    pub fn format_for(&self, reg: &Registry, provider: &str) -> ProviderFormat {
        reg.get(provider)
            .map(|e| e.format)
            .unwrap_or(ProviderFormat::OpenAI)
    }
}

/// Is `id` a built-in local lane (loopback runtime) in the static registry?
fn is_local_provider_id(id: &str) -> bool {
    crate::registry::static_registry()
        .iter()
        .any(|entry| entry.id == id && entry.is_local)
}

/// Ids that participate in `<ID>_API_KEY` env lookup (static registry ids).
/// Built once; the previous form rebuilt the whole registry and leaked a
/// fresh copy of every id on each call.
pub fn known_provider_ids() -> &'static [&'static str] {
    static IDS: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        crate::registry::static_registry()
            .iter()
            .map(|e| e.id.as_str())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b2g4_invalid_retention_days_env_is_not_silent() {
        assert_eq!(parse_history_retention_days(None), None);
        assert_eq!(parse_history_retention_days(Some("")), None);
        assert_eq!(parse_history_retention_days(Some("7")), Some(7));
        // Reporter matrix: 0 / -3 / abc / 1.5 ignored (with warning),
        // 99999 clamped to the documented ceiling.
        for bad in ["0", "-3", "abc", "1.5"] {
            assert_eq!(parse_history_retention_days(Some(bad)), None, "{bad}");
        }
        assert_eq!(
            parse_history_retention_days(Some("99999")),
            Some(crate::history::MAX_RETENTION_DAYS)
        );
    }

    #[test]
    fn placeholder_master_keys_are_unset() {
        for bad in ["sk-...", "sk-xxxx-xxxx-xxxx", "sk-aaaaaaaaaaaaaaaa", "short", "your-api-key-here-1234"] {
            assert!(!is_usable_master_key(bad), "{bad}");
            assert_eq!(usable_master_key(Some(bad.to_string())), None, "{bad}");
        }
        assert!(is_usable_master_key("sk-live-9f27c1a84bd04e2f"));
        assert_eq!(usable_master_key(None), None);
        assert_eq!(usable_master_key(Some("  ".into())), None);
    }

    #[test]
    fn env_file_parsing() {
        let text = "# comment\nFOO=bar\nexport BAZ=\"quoted val\"\nEMPTY=\nQ='single'\nBAD LINE\nNUM=123\n";
        let m = parse_env_file(text);
        assert_eq!(m.get("FOO").unwrap(), "bar");
        assert_eq!(m.get("BAZ").unwrap(), "quoted val");
        assert_eq!(m.get("Q").unwrap(), "single");
        assert_eq!(m.get("NUM").unwrap(), "123");
    }

    #[test]
    fn log_filter_precedence_includes_env_file() {
        let v = |s: &str| Some(s.to_string());
        assert_eq!(resolve_log_filter(v("debug"), v("warn"), v("error")), "debug");
        assert_eq!(resolve_log_filter(None, v("warn"), v("error")), "warn");
        // The regression: a file-only OMNIROUTE_LOG used to be parsed
        // into Config::log_level but never reach the subscriber.
        assert_eq!(resolve_log_filter(None, None, v("error")), "error");
        assert_eq!(resolve_log_filter(v(""), v("  "), None), "info");
        assert_eq!(resolve_log_filter(None, None, None), "info");
    }

    #[test]
    fn credentials_file_both_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("provider-credentials.json");
        std::fs::write(&p1, r#"{"providers":{"openai":{"apiKey":"sk-1"}}}"#).unwrap();
        let m = load_credentials_file(dir.path()).unwrap();
        assert_eq!(m.get("openai").unwrap().api_key.as_deref(), Some("sk-1"));

        let p2 = dir.path().join("flat.json");
        std::fs::write(
            &p2,
            r#"{"gemini":{"api_key":"g-1","baseUrl":"https://x.y"}}"#,
        )
        .unwrap();
        // flat shape at another path is not loaded by name; verify via rename
        std::fs::rename(&p2, dir.path().join("provider-credentials.json")).unwrap();
        let m = load_credentials_file(dir.path()).unwrap();
        assert_eq!(m.get("gemini").unwrap().api_key.as_deref(), Some("g-1"));
        assert_eq!(
            m.get("gemini").unwrap().base_url.as_deref(),
            Some("https://x.y")
        );
    }

    #[test]
    fn env_api_key_mapping() {
        // ZAI_API_KEY maps to provider "zai" (uppercased id + _API_KEY)
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        std::fs::write(
            &env_path,
            "OMNIROUTE_API_KEY=sk-master-test-key-0123456789\nZAI_API_KEY=z-key\nPORT=21234\n",
        )
        .unwrap();
        // Pin the process-env layer to empty: ambient variables would
        // win over the .env file under test, and removing them here
        // would race every parallel sibling test.
        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), None, &|_| None)
            .unwrap();
        assert_eq!(cfg.port, 21234);
        assert_eq!(cfg.api_key.as_deref(), Some("sk-master-test-key-0123456789"));
        assert_eq!(cfg.api_key_for("zai").as_deref(), Some("z-key"));
    }

    #[test]
    fn invalid_port_env_fails_instead_of_falling_back() {
        let dir = tempfile::tempdir().unwrap();
        for raw in ["99999", "0", "abc"] {
            let env = |k: &str| (k == "PORT").then(|| raw.to_string());
            let err = Config::load_with_process_env(dir.path().to_path_buf(), None, &env)
                .unwrap_err();
            assert!(err.to_string().contains("invalid PORT"), "{raw}: {err}");
        }
        // An explicit --port override wins and the env value is unused.
        let env = |k: &str| (k == "PORT").then(|| "99999".to_string());
        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), Some(20130), &env)
            .unwrap();
        assert_eq!(cfg.port, 20130);
    }

    #[test]
    fn a_local_lane_env_key_alone_does_not_opt_it_in() {
        let dir = tempfile::tempdir().unwrap();
        let env = |k: &str| match k {
            "OLLAMA_API_KEY" => Some("ollama-env-key".to_string()),
            "LMSTUDIO_API_KEY" => Some("lmstudio-env-key".to_string()),
            _ => None,
        };
        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), None, &env).unwrap();
        let providers = cfg.providers_with_keys();
        assert!(!providers.iter().any(|p| p == "ollama"), "{providers:?}");
        assert!(!providers.iter().any(|p| p == "lmstudio"), "{providers:?}");
        assert_eq!(cfg.api_key_for("ollama"), None);
        assert!(!cfg.credentials.contains_key("ollama"));
    }

    #[test]
    fn a_disabled_local_credential_does_not_opt_it_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-credentials.json"),
            r#"{"ollama":{"apiKey":"stored-key","enabled":false}}"#,
        )
        .unwrap();
        let env = |k: &str| (k == "OLLAMA_API_KEY").then(|| "env-key".to_string());
        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), None, &env).unwrap();
        assert!(
            !cfg.providers_with_keys().iter().any(|p| p == "ollama"),
            "disabled credential must not make the lane routable"
        );
        assert_eq!(cfg.api_key_for("ollama"), None);
    }

    #[test]
    fn an_enabled_local_credential_opts_it_in_and_takes_the_env_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-credentials.json"),
            r#"{"ollama":{"enabled":true}}"#,
        )
        .unwrap();
        let env = |k: &str| (k == "OLLAMA_API_KEY").then(|| "env-key".to_string());
        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), None, &env).unwrap();
        assert!(cfg.providers_with_keys().iter().any(|p| p == "ollama"));
        assert_eq!(cfg.api_key_for("ollama").as_deref(), Some("env-key"));
    }

    #[test]
    fn persist_compression_config_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = crate::compression::CompressionConfig::default();
        c.enabled = true;
        c.default_mode = crate::compression::CompressionMode::Lrc;
        c.lrc_profile = "aggressive".to_string();
        c.lrc_recent_turns = Some(5);
        c.lrc_retire_args = Some(true);
        c.lrc_dump = true;
        c.lrc_dump_dir = Some(std::path::PathBuf::from("/tmp/lrc-dumps"));

        let path = persist_compression_config(dir.path(), &c).unwrap();
        assert_eq!(path, dir.path().join("omniroute.toml"));

        // The written file must parse back into an equivalent config.
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: toml::Value = toml::from_str(&text).unwrap();
        let table = doc.get("compression").expect("[compression] table");
        assert_eq!(table.get("enabled").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            table.get("default_mode").and_then(|v| v.as_str()),
            Some("lrc")
        );
        assert_eq!(
            table.get("lrc_profile").and_then(|v| v.as_str()),
            Some("aggressive")
        );
        assert_eq!(
            table.get("lrc_recent_turns").and_then(|v| v.as_integer()),
            Some(5)
        );
        assert_eq!(
            table.get("lrc_retire_args").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(table.get("lrc_dump").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            table.get("lrc_dump_dir").and_then(|v| v.as_str()),
            Some("/tmp/lrc-dumps")
        );

        // Other sections of the file must survive the write.
        let other = dir.path().join("omniroute.toml");
        std::fs::write(
            &other,
            "[server]\nport = 20128\n\n[thinking]\nmode = \"passthrough\"\n",
        )
        .unwrap();
        persist_compression_config(dir.path(), &c).unwrap();
        let text = std::fs::read_to_string(&other).unwrap();
        let doc: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(
            doc.get("server")
                .and_then(|v| v.get("port"))
                .and_then(|v| v.as_integer()),
            Some(20128)
        );
        assert_eq!(
            doc.get("thinking")
                .and_then(|v| v.get("mode"))
                .and_then(|v| v.as_str()),
            Some("passthrough")
        );
        assert!(doc.get("compression").is_some());
    }

    #[test]
    fn persist_compression_config_is_read_back_by_config_load() {
        // End-to-end: what the dashboard saves must survive a restart.
        let dir = tempfile::tempdir().unwrap();
        let mut c = crate::compression::CompressionConfig::default();
        c.enabled = true;
        c.default_mode = crate::compression::CompressionMode::Lrc;
        c.lrc_profile = "extreme".to_string();
        persist_compression_config(dir.path(), &c).unwrap();

        let cfg = Config::load_with_process_env(dir.path().to_path_buf(), None, &|_| None)
            .unwrap();
        assert!(cfg.compression.enabled);
        assert_eq!(
            cfg.compression.default_mode,
            crate::compression::CompressionMode::Lrc
        );
        assert_eq!(cfg.compression.lrc_profile, "extreme");
    }

    #[test]
    fn timeout_env_accepts_prefixed_and_bare_names() {
        let prefixed = |name: &str| match name {
            "OMNIROUTE_STREAM_IDLE_TIMEOUT_MS" => Some("111".into()),
            "STREAM_IDLE_TIMEOUT_MS" => Some("222".into()),
            _ => None,
        };
        assert_eq!(
            env_timeout_ms(&prefixed, "STREAM_IDLE_TIMEOUT_MS", 999),
            111,
            "the prefixed spelling wins"
        );
        let bare = |name: &str| (name == "STREAM_IDLE_TIMEOUT_MS").then(|| "222".into());
        assert_eq!(env_timeout_ms(&bare, "STREAM_IDLE_TIMEOUT_MS", 999), 222);
        let none = |_: &str| None;
        assert_eq!(env_timeout_ms(&none, "STREAM_IDLE_TIMEOUT_MS", 999), 999);
    }

    #[test]
    fn opencode_free_settings_default_to_the_documented_values() {
        let none = |_: &str| None;
        let settings = resolve_opencode_free_settings(&none, &OpenCodeFreeTuning::default());
        assert_eq!(
            settings.credential_mode,
            crate::opencode_free_budget::CredentialMode::Auto,
            "auto: rotate account keys when a pool exists, else anonymous"
        );
        assert_eq!(settings.daily_limit_per_account, 200);
        assert_eq!(settings.daily_limit_public, 200);
        assert!(settings.learned_limit);
        assert_eq!(settings.learned_limit_ttl_days, 7);
        assert_eq!(settings.max_in_flight_per_account, 2);
        assert!(
            !settings.session_fallback,
            "warm-session fallback ships off until the upstream validates cross-body reuse"
        );
        assert_eq!(
            settings.session_memo_file,
            crate::opencode_free::SESSION_FILE
        );
        assert_eq!(settings.learned_min_samples, 10);
        assert_eq!(settings.short_quota_cooldown_secs, 60);
        assert!(
            settings.proxy_pool.is_empty(),
            "no pool means the historical direct dial"
        );
        assert_eq!(
            settings.max_proxy_exits,
            crate::opencode_free_egress::DEFAULT_MAX_PROXY_EXITS
        );
        assert_eq!(
            settings.proxy_cooldown_secs,
            crate::opencode_free_egress::DEFAULT_PROXY_COOLDOWN_SECS
        );
    }

    #[test]
    fn opencode_free_settings_take_env_over_toml_over_defaults() {
        let toml = OpenCodeFreeTuning {
            enabled: Some(true),
            credential_mode: Some("public".into()),
            daily_limit_per_account: Some(50),
            daily_limit_public: Some(25),
            learned_limit: Some(false),
            learned_limit_ttl_days: Some(3),
            max_in_flight_per_account: Some(4),
            session_fallback: Some(false),
            session_memo_file: Some("sessions-test.json".into()),
            learned_min_samples: Some(4),
            short_quota_cooldown_secs: Some(15),
            proxy_pool: Some(vec![
                "http://user:pass@127.0.0.1:3128".to_string(),
                "socks5h://127.0.0.1:1080".to_string(),
            ]),
            max_proxy_exits: Some(2),
            proxy_cooldown_secs: Some(45),
        };
        // TOML only.
        let none = |_: &str| None;
        let settings = resolve_opencode_free_settings(&none, &toml);
        assert_eq!(
            settings.credential_mode,
            crate::opencode_free_budget::CredentialMode::Public
        );
        assert_eq!(settings.enabled, Some(true), "TOML opt-in pin");
        assert_eq!(settings.daily_limit_per_account, 50);
        assert_eq!(settings.daily_limit_public, 25);
        assert!(!settings.learned_limit);
        assert_eq!(settings.learned_limit_ttl_days, 3);
        assert_eq!(settings.max_in_flight_per_account, 4);
        assert!(!settings.session_fallback);
        assert_eq!(settings.session_memo_file, "sessions-test.json");
        assert_eq!(settings.learned_min_samples, 4);
        assert_eq!(settings.short_quota_cooldown_secs, 15);
        assert_eq!(
            settings.proxy_pool,
            vec![
                "http://user:pass@127.0.0.1:3128".to_string(),
                "socks5h://127.0.0.1:1080".to_string()
            ]
        );
        assert_eq!(settings.max_proxy_exits, 2);
        assert_eq!(settings.proxy_cooldown_secs, 45);

        // Environment wins, and the prefixed name wins over the bare one.
        let env = |name: &str| match name {
            "OMNIROUTE_OPENCODE_FREE_ENABLED" => Some("false".to_string()),
            "OMNIROUTE_OPENCODE_FREE_CREDENTIAL_MODE" => Some("key".to_string()),
            "OPENCODE_FREE_CREDENTIAL_MODE" => Some("public".to_string()),
            "OPENCODE_FREE_DAILY_LIMIT_PER_ACCOUNT" => Some("7".to_string()),
            "OMNIROUTE_OPENCODE_FREE_DAILY_LIMIT_PUBLIC" => Some("3".to_string()),
            "OMNIROUTE_OPENCODE_FREE_LEARNED_LIMIT" => Some("true".to_string()),
            "OPENCODE_FREE_LEARNED_LIMIT_TTL_DAYS" => Some("0".to_string()),
            "OMNIROUTE_OPENCODE_FREE_MAX_IN_FLIGHT_PER_ACCOUNT" => Some("0".to_string()),
            "OPENCODE_FREE_SESSION_FALLBACK" => Some("false".to_string()),
            "OMNIROUTE_OPENCODE_FREE_SESSION_MEMO_FILE" => Some("sess-env.json".to_string()),
            "OPENCODE_FREE_LEARNED_MIN_SAMPLES" => Some("0".to_string()),
            "OMNIROUTE_OPENCODE_FREE_SHORT_QUOTA_COOLDOWN_SECS" => Some("5".to_string()),
            "OMNIROUTE_OPENCODE_FREE_PROXY_POOL" => Some(
                " socks5://alice:secret@127.0.0.1:1080 , http://127.0.0.1:3128 , not-a-url,, "
                    .to_string(),
            ),
            "OMNIROUTE_OPENCODE_FREE_MAX_PROXY_EXITS" => Some("2".to_string()),
            "OMNIROUTE_OPENCODE_FREE_PROXY_COOLDOWN_SECS" => Some("10".to_string()),
            _ => None,
        };
        let settings = resolve_opencode_free_settings(&env, &toml);
        assert_eq!(
            settings.credential_mode,
            crate::opencode_free_budget::CredentialMode::Key
        );
        assert_eq!(settings.enabled, Some(false), "env opt-in pin wins over TOML");
        assert_eq!(settings.daily_limit_per_account, 7);
        assert_eq!(settings.daily_limit_public, 3);
        assert!(settings.learned_limit);
        assert_eq!(
            settings.learned_limit_ttl_days, 0,
            "0 disables re-evaluating the learned ceiling"
        );
        assert_eq!(settings.max_in_flight_per_account, 0, "0 means unlimited");
        assert!(!settings.session_fallback, "a falsy env value disables the fallback");
        assert_eq!(settings.session_memo_file, "sess-env.json");
        assert_eq!(
            settings.learned_min_samples, 0,
            "0 disables the low-usage gate"
        );
        assert_eq!(settings.short_quota_cooldown_secs, 5);
        assert_eq!(
            settings.proxy_pool,
            vec![
                "socks5://alice:secret@127.0.0.1:1080".to_string(),
                "http://127.0.0.1:3128".to_string()
            ],
            "a comma-separated env pool wins; invalid/empty entries are dropped"
        );
        assert_eq!(settings.max_proxy_exits, 2);
        assert_eq!(settings.proxy_cooldown_secs, 10);
    }

    #[test]
    fn the_legacy_use_key_flag_maps_onto_the_mode() {
        let toml = OpenCodeFreeTuning::default();
        let on = |name: &str| (name == "OMNIROUTE_OPENCODE_FREE_USE_KEY").then(|| "true".into());
        assert_eq!(
            resolve_opencode_free_settings(&on, &toml).credential_mode,
            crate::opencode_free_budget::CredentialMode::Key
        );
        let off = |name: &str| (name == "OMNIROUTE_OPENCODE_FREE_USE_KEY").then(|| "false".into());
        assert_eq!(
            resolve_opencode_free_settings(&off, &toml).credential_mode,
            crate::opencode_free_budget::CredentialMode::Public,
            "an explicit false keeps the old anonymous behaviour"
        );
    }

    #[test]
    fn the_opencode_free_toml_table_parses() {
        let parsed: TomlFile = toml::from_str(
            "[opencode_free]\ncredential_mode = \"key\"\ndaily_limit_per_account = 120\ndaily_limit_public = 60\nlearned_limit = false\nlearned_limit_ttl_days = 14\nmax_in_flight_per_account = 3\nsession_fallback = false\nsession_memo_file = \"warm.json\"\nlearned_min_samples = 12\nshort_quota_cooldown_secs = 30\nproxy_pool = [\"http://user:pass@127.0.0.1:3128\", \"socks5h://127.0.0.1:1080\"]\nmax_proxy_exits = 2\nproxy_cooldown_secs = 45\n",
        )
        .unwrap();
        assert_eq!(parsed.opencode_free.credential_mode.as_deref(), Some("key"));
        assert_eq!(parsed.opencode_free.daily_limit_per_account, Some(120));
        assert_eq!(parsed.opencode_free.daily_limit_public, Some(60));
        assert_eq!(parsed.opencode_free.learned_limit, Some(false));
        assert_eq!(parsed.opencode_free.learned_limit_ttl_days, Some(14));
        assert_eq!(parsed.opencode_free.max_in_flight_per_account, Some(3));
        assert_eq!(parsed.opencode_free.session_fallback, Some(false));
        assert_eq!(parsed.opencode_free.session_memo_file.as_deref(), Some("warm.json"));
        assert_eq!(parsed.opencode_free.learned_min_samples, Some(12));
        assert_eq!(parsed.opencode_free.short_quota_cooldown_secs, Some(30));
        assert_eq!(
            parsed.opencode_free.proxy_pool,
            Some(vec![
                "http://user:pass@127.0.0.1:3128".to_string(),
                "socks5h://127.0.0.1:1080".to_string()
            ])
        );
        assert_eq!(parsed.opencode_free.max_proxy_exits, Some(2));
        assert_eq!(parsed.opencode_free.proxy_cooldown_secs, Some(45));
    }

    #[test]
    fn persist_compression_config_refuses_to_clobber_a_corrupt_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("omniroute.toml");
        let corrupt = "[providers.openai]\napi_key = \"sk-keep-me\"\n[server\nport = ";
        std::fs::write(&path, corrupt).unwrap();
        let c = crate::compression::CompressionConfig::default();
        let err = persist_compression_config(dir.path(), &c).unwrap_err();
        assert!(err.contains("refusing to overwrite"), "unexpected: {err}");
        // The operator's file — API key and all — is byte-identical.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
    }

    #[test]
    fn persist_compression_config_writes_0600() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let c = crate::compression::CompressionConfig::default();
            let path = persist_compression_config(dir.path(), &c).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "omniroute.toml must be 0600 (mode {mode:o})");
        }
    }

    #[test]
    fn env_bools_are_case_insensitive_and_empty_is_unset() {
        for (raw, expected) in [
            ("true", true), ("True", true), ("TRUE", true), ("1", true),
            ("on", true), ("Yes", true),
            ("false", false), ("False", false), ("FALSE", false), ("0", false),
            ("off", false), ("OFF", false), ("no", false), ("No", false),
        ] {
            assert_eq!(env_bool_value("X", raw), Some(expected), "{raw}");
        }
        let get = |name: &str| match name {
            "EMPTY" => Some(String::new()),
            "BLANK" => Some("  ".to_string()),
            "OFF" => Some("False".to_string()),
            _ => None,
        };
        assert_eq!(env_bool(&get, "EMPTY"), None);
        assert_eq!(env_bool(&get, "BLANK"), None);
        assert_eq!(env_bool(&get, "OFF"), Some(false));
        assert_eq!(env_bool(&get, "MISSING"), None);
        // A typo is unset, never true: `=flase` must not enable a feature.
        assert_eq!(env_bool_value("X", "flase"), None);
        assert_eq!(env_bool_value("X", "enabled"), None);
    }

    #[test]
    fn env_numbers_warn_and_fall_back_instead_of_silently_defaulting() {
        let get = |name: &str| match name {
            "GOOD" => Some(" 42 ".to_string()),
            "BAD" => Some("30s".to_string()),
            "EMPTY" => Some(String::new()),
            _ => None,
        };
        assert_eq!(env_num::<u64>(&get, "GOOD"), Some(42));
        assert_eq!(env_num::<u64>(&get, "BAD"), None);
        assert_eq!(env_num::<u64>(&get, "EMPTY"), None);
        assert_eq!(env_num::<u64>(&get, "MISSING"), None);
    }

    #[test]
    fn data_dir_never_defaults_into_the_ts_gateway_dir() {
        let home = PathBuf::from("/home/op");
        // Fresh install: no env at all lands in our own dir.
        assert_eq!(
            resolve_data_dir_from(None, None, home.clone()),
            home.join(".omniroute-rust")
        );
        // A DATA_DIR exported for the TS gateway must not redirect us
        // into its install (that imports its providers wholesale).
        assert_eq!(
            resolve_data_dir_from(None, Some(home.join(".omniroute")), home.clone()),
            home.join(".omniroute-rust")
        );
        // Same for a custom TS dir, recognised by its sqlite store.
        let ts = tempfile::tempdir().unwrap();
        std::fs::write(ts.path().join("storage.sqlite"), b"x").unwrap();
        assert_eq!(
            resolve_data_dir_from(None, Some(ts.path().to_path_buf()), home.clone()),
            home.join(".omniroute-rust")
        );
        // A generic DATA_DIR elsewhere is still honoured, and the
        // explicit override always wins — even over a TS-shaped path,
        // because naming it is an operator decision.
        let custom = PathBuf::from("/srv/omniroute-data");
        assert_eq!(
            resolve_data_dir_from(None, Some(custom.clone()), home.clone()),
            custom
        );
        assert_eq!(
            resolve_data_dir_from(
                Some(home.join(".omniroute")),
                Some(custom),
                home.clone()
            ),
            home.join(".omniroute")
        );
        // Empty values are unset, not the current directory.
        assert_eq!(
            resolve_data_dir_from(Some(PathBuf::new()), Some(PathBuf::new()), home.clone()),
            home.join(".omniroute-rust")
        );
    }

    #[test]
    fn empty_env_entries_do_not_shadow_later_layers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "OMNIROUTE_EMPTY_TEST=\n").unwrap();
        let merged = load_env_layers(dir.path());
        assert!(!merged.contains_key("OMNIROUTE_EMPTY_TEST"));
    }
}
