//! Quota limits administration: the dashboard's Limits page.
//!
//! The emulator in [`crate::router::quota`] reads its document from
//! `$DATA_DIR/quota-limits.json` at boot and keeps it behind a `RwLock`, so the
//! only way to change a limit without a restart is to write that document
//! through the tracker. This module is that surface:
//!
//! * `GET  /v1/quota/limits` — the operator document, split into
//!   `{provider_defaults, windows, accounts, queue_wait_ms}`.
//! * `PUT  /v1/quota/limits` — validated replace-all, persisted atomically and
//!   applied to the live tracker before the write returns.
//! * `GET  /v1/quota/usage` — per account: recorded requests/tokens in every
//!   window plus the verdict [`QuotaTracker::check`] gives right now, plus
//!   per-pool usage rows.
//! * `POST /v1/quota/reset` — zero recorded counters (operator escape hatch).
//! * `GET|PUT /v1/providers/{provider}/selection` — per-provider account
//!   selection mode override (`smart|headroom|round-robin|null` = inherit
//!   the gateway-wide mode), persisted in the `selection` settings group
//!   as `selection.provider_modes` and enforced in the selection pass.
//! * `GET|POST /v1/quota/pools`, `GET|PATCH|DELETE /v1/quota/pools/{id}` —
//!   shared-budget pool CRUD. Pools also ride in the limits document
//!   (`pools` array); a `PUT` without `pools` preserves existing pools so
//!   older dashboard saves cannot wipe them, `pools: []` clears them.
//! * Limit sets carry unit metadata: `unit` (`tokens|requests|neurons|usd`,
//!   default `tokens`) says what the `t*` budgets measure;
//!   `unitsPer1kTokens` (alias `units_per_1k_tokens`) is the conversion
//!   rate required for neuron/usd sets with a token-side budget.
//!
//! Every handler sits behind [`crate::server::auth::require_management`], the
//! same gate as `/v1/proxies`.
//!
//! Two deliberate choices worth knowing before reading the code:
//!
//! * A stored limit of `0` is spelled "no limit" everywhere in the document
//!   (upstream's `quotaScheduler` treats a falsy budget as unconfigured). The
//!   `PUT` path therefore **drops** zero and absent fields, and a provider
//!   row with nothing left is removed rather than stored as an empty default.
//! * An account override **replaces** the provider default wholesale (see
//!   [`crate::router::quota::QuotaLimits::resolve`]), so an account is rendered
//!   with its own entry only. `inherits` says whether an entry exists at all;
//!   the page copies the provider's numbers down explicitly rather than
//!   materialising an override on every save.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::router::quota::{
    LimitSet, LimitWindows, PoolMember, QuotaLimits, QuotaPool, QuotaTracker, QuotaUnit, Verdict,
    WindowMode,
};
use crate::server::AppState;

/// The twelve limits, in the order the dashboard renders them.
const LIMIT_FIELDS: [&str; 12] = [
    "rps", "tps", "rpm", "tpm", "rph", "tph", "rpd", "tpd", "rpw", "tpw", "rpMonth", "tpMonth",
];

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/quota/limits", get(limits_get).put(limits_put))
        .route("/v1/quota/pools", get(pools_get).post(pools_post))
        .route(
            "/v1/quota/pools/{id}",
            get(pool_get).patch(pool_patch).delete(pool_delete),
        )
        .route("/v1/quota/usage", get(usage_get))
        .route("/v1/quota/learned", get(learned_get))
        .route("/v1/quota/selection", get(selection_get))
        .route(
            "/v1/providers/{provider}/selection",
            get(provider_selection_get).put(provider_selection_put),
        )
        .route("/v1/quota/reset", post(reset_post))
        .route("/v1/quota/upstream", get(upstream_get))
        .route("/v1/quota/upstream/refresh", post(upstream_refresh))
        .route(
            "/v1/quota/upstream/{connection_id}",
            get(upstream_connection_get),
        )
}

// ---------------------------------------------------------------------------
// Accounts and providers
// ---------------------------------------------------------------------------

/// `connection id -> (provider, display name)` for every account this gateway
/// knows about.
///
/// The live pools are what dispatch actually routes, so they win over the
/// connection store when both know a connection. Overrides for a connection
/// that has been deleted stay in the map (provider empty, name = id) so the
/// operator can still see and remove them instead of them hiding in the file.
fn account_index(state: &AppState) -> BTreeMap<String, (String, String)> {
    let mut index: BTreeMap<String, (String, String)> = BTreeMap::new();
    for connection in state.provider_connections.all_unmasked() {
        if connection.id.trim().is_empty() {
            continue;
        }
        let name = if connection.name.trim().is_empty() {
            connection.id.clone()
        } else {
            connection.name.clone()
        };
        index.insert(connection.id, (connection.provider, name));
    }
    if let Ok(pools) = state.account_pools.read() {
        for (provider, accounts) in pools.iter() {
            for account in accounts {
                if account.connection_id.trim().is_empty() {
                    continue;
                }
                let name = if account.name.trim().is_empty() {
                    account.connection_id.clone()
                } else {
                    account.name.clone()
                };
                index.insert(account.connection_id.clone(), (provider.clone(), name));
            }
        }
    }
    for connection_id in state.quota.limits().accounts.keys() {
        index
            .entry(connection_id.clone())
            .or_insert_with(|| (String::new(), connection_id.clone()));
    }
    index
}

/// Pool members must name a connection that exists (or the
/// config/env credential spelling `{provider: id, connection_id: id}`
/// for a known provider). A bare string is a connection id, not a
/// provider name: `members: ["openai-compatible-pa"]` used to store
/// silently and never match, leaving the cap a no-op.
fn validate_pool_members_known(
    pools: &[QuotaPool],
    index: &BTreeMap<String, (String, String)>,
    known_providers: &[String],
) -> Result<(), String> {
    for pool in pools {
        for member in &pool.members {
            let known_connection = index
                .get(&member.connection_id)
                .is_some_and(|(provider, _)| {
                    member
                        .provider
                        .as_deref()
                        .is_none_or(|want| provider.is_empty() || provider == want)
                });
            let config_credential = member.provider.as_deref()
                == Some(member.connection_id.as_str())
                && known_providers.iter().any(|p| p == &member.connection_id);
            if !known_connection && !config_credential {
                return Err(format!(
                    "pool '{}' member '{}' is not a known connection_id (bare strings are connection ids, not provider names); use an existing connection id or {{provider, connection_id}}",
                    pool.id, member.connection_id
                ));
            }
        }
    }
    Ok(())
}

fn validate_pool_members(state: &AppState, pools: &[QuotaPool]) -> Result<(), String> {
    validate_pool_members_known(pools, &account_index(state), &state.providers_with_keys())
}

// ---------------------------------------------------------------------------
// Reading the document back out
// ---------------------------------------------------------------------------

/// A [`LimitSet`] as the page expects it: budgets only, windows beside them.
fn limit_values(set: &LimitSet) -> Value {
    let mut value = serde_json::to_value(set).unwrap_or_else(|_| Value::Object(Map::new()));
    if let Some(object) = value.as_object_mut() {
        object.remove("windows");
    }
    value
}

fn windows_value(set: &LimitSet) -> Value {
    serde_json::to_value(set.windows).unwrap_or_else(|_| Value::Object(Map::new()))
}

/// The stored document plus the account roster, as `GET /v1/quota/limits`
/// returns it.
fn document_view(limits: &QuotaLimits, index: &BTreeMap<String, (String, String)>) -> Value {
    let mut provider_defaults = Map::new();
    let mut windows = Map::new();
    for (provider, set) in &limits.provider_defaults {
        provider_defaults.insert(provider.clone(), limit_values(set));
        windows.insert(provider.clone(), windows_value(set));
    }

    let mut accounts = Map::new();
    for (connection_id, (provider, name)) in index {
        let own = limits.accounts.get(connection_id);
        accounts.insert(
            connection_id.clone(),
            json!({
                "provider": provider,
                "name": name,
                // An override replaces the default wholesale, so an inheriting
                // account shows no numbers of its own; `inherits` tells the page
                // to offer the copy-down button.
                "limits": own.map(limit_values).unwrap_or_else(|| Value::Object(Map::new())),
                "windows": own.map(windows_value).unwrap_or(Value::Null),
                "inherits": own.is_none(),
            }),
        );
    }
    // An override whose connection is gone is still a row, otherwise it is
    // invisible and unremovable from the UI.
    for (connection_id, set) in &limits.accounts {
        if accounts.contains_key(connection_id) {
            continue;
        }
        accounts.insert(
            connection_id.clone(),
            json!({
                "provider": "",
                "name": connection_id,
                "limits": limit_values(set),
                "windows": windows_value(set),
                "inherits": false,
            }),
        );
    }

    json!({
        "provider_defaults": provider_defaults,
        "windows": windows,
        "accounts": accounts,
        "pools": limits.pools.iter().map(|pool| pool_document(pool)).collect::<Vec<_>>(),
        "units": ["tokens", "requests", "neurons", "usd"],
        "queue_wait_ms": limits.queue_wait_ms,
    })
}

/// One pool as stored (no live usage): the shape `PUT /v1/quota/limits`
/// and `POST /v1/quota/pools` accept back.
fn pool_document(pool: &QuotaPool) -> Value {
    json!({
        "id": pool.id,
        "name": pool.name,
        "enabled": pool.enabled,
        "members": pool.members.iter().map(|member| json!({
            "provider": member.provider,
            "connection_id": member.connection_id,
        })).collect::<Vec<_>>(),
        "limits": limit_values(&pool.limits),
        "windows": windows_value(&pool.limits),
        "unit": pool.limits.unit.as_str(),
        "units_per_1k_tokens": pool.limits.units_per_1k_tokens,
    })
}

/// One pool with live usage in display units, for the pools endpoints
/// and the usage payload.
fn pool_view(tracker: &QuotaTracker, pool: &QuotaPool, now: u64) -> Value {
    let mut view = pool_document(pool);
    let names: [&'static str; 12] = [
        "rps", "tps", "rpm", "tpm", "rph", "tph", "rpd", "tpd", "rpw", "tpw", "rp_month",
        "tp_month",
    ];
    let mut used = Map::new();
    for name in names {
        if let Some(amount) = tracker.pool_used(&pool.id, name, now) {
            used.insert(name.to_string(), json!(amount));
        }
    }
    if let Some(object) = view.as_object_mut() {
        object.insert("used".to_string(), Value::Object(used));
    }
    view
}

/// One account's usage in each window, plus the live verdict.
fn usage_rows(
    tracker: &QuotaTracker,
    ratelimit: &crate::router::ratelimit::SmartRateLimiter,
    index: &BTreeMap<String, (String, String)>,
    known_models: &BTreeMap<String, Vec<String>>,
    now: u64,
) -> Vec<Value> {
    let mut rows = Vec::with_capacity(index.len());
    for (connection_id, (provider, name)) in index {
        // `used` resolves the same budget `check` does: the account's override
        // when present, else the provider default, else "not tracked". A limit
        // that is not configured has no counter, so it reports 0 rather than
        // inventing traffic the tracker never recorded.
        // Untracked is null, never fake zero; observed header/usage
        // windows fill the aggregate when no local budget tracks it.
        // Per-account observed usage: provider totals copied into
        // every row triple-counted multi-account providers.
        let observed = ratelimit.observed_windows_for_account(provider, connection_id, now);
        let observed_used = |limit: &str| {
            observed
                .iter()
                .find(|w| w["name"] == limit)
                .and_then(|w| w["used"].as_u64())
        };
        let used = |limit: &'static str| -> Value {
            match tracker
                .used(provider, connection_id, limit, now)
                .or_else(|| observed_used(limit))
            {
                Some(value) => json!(value),
                None => Value::Null,
            }
        };
        let learned_gate_rows = ratelimit.gate_rows_for_account(provider, connection_id, now);
        // A learned gate cools one model on this account; the account
        // verdict is learned-cooling only when every known model is
        // gated (set inclusion — a stale/unknown-model gate neither
        // counts nor names the summary wait/model). Borrow the
        // provider's roster slice; no per-row clone.
        let known: &[String] = known_models
            .get(provider)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (all_models_gated, summary_gate) =
            crate::router::ratelimit::gate_summary(known, &learned_gate_rows);
        let learned_cooling_ms = if all_models_gated {
            summary_gate.map(|row| row.wait_ms).unwrap_or(0)
        } else {
            0
        };
        let (verdict, retry_after_ms) = match tracker.check(provider, connection_id, now) {
            // Local budget allows but every known model is under a
            // learned/header cooldown: say so instead of `allowed`.
            Verdict::Allowed if learned_cooling_ms > 0 => {
                ("learned-cooling".to_string(), learned_cooling_ms)
            }
            Verdict::Allowed => ("allowed".to_string(), 0),
            Verdict::Exhausted {
                limit,
                retry_after_ms,
            } => (format!("exhausted:{limit}"), retry_after_ms),
            Verdict::Busy { retry_after_ms } => ("busy".to_string(), retry_after_ms),
        };
        // Windows with real numbers for the quota page: one entry per
        // configured budget, deduped by construction (each limit once).
        // Effective set includes the operator cutoff as the rpm cap,
        // so a cutoff-only account still shows its minute window.
        let mut windows: Vec<Value> = match tracker.effective_limit_set(provider, connection_id) {
            Some(set) => {
                let set = &set;
                let fields: [(&'static str, &str, &str, Option<u64>); 12] = [
                    ("rps", "per second", "requests", set.rps),
                    ("tps", "per second", set.unit.as_str(), set.tps),
                    ("rpm", "per minute", "requests", set.rpm),
                    ("tpm", "per minute", set.unit.as_str(), set.tpm),
                    ("rph", "per hour", "requests", set.rph),
                    ("tph", "per hour", set.unit.as_str(), set.tph),
                    ("rpd", "daily", "requests", set.rpd),
                    ("tpd", "daily", set.unit.as_str(), set.tpd),
                    ("rpw", "weekly", "requests", set.rpw),
                    ("tpw", "weekly", set.unit.as_str(), set.tpw),
                    ("rp_month", "monthly", "requests", set.rp_month),
                    ("tp_month", "monthly", set.unit.as_str(), set.tp_month),
                ];
                fields.into_iter().filter_map(|(name, kind, unit, limit)| {
                    let limit = limit.filter(|l| *l > 0)?;
                    let raw_used = tracker.used(provider, connection_id, name, now).unwrap_or(0);
                    // Converted units count milli-units internally.
                    let (used_v, limit_v) = if name.starts_with('t') && set.unit.milli_scaled() {
                        (raw_used as f64 / 1000.0, limit as f64)
                    } else { (raw_used as f64, limit as f64) };
                    let remaining = (limit_v - used_v).max(0.0);
                    Some(json!({
                        "name": name, "kind": kind, "unit": unit,
                        "used": used_v, "usedScope": "account",
                        "limit": limit_v, "limitScope": "account",
                        "remaining": remaining,
                        "remainingPercent": if limit_v > 0.0 { (remaining / limit_v * 100.0).clamp(0.0, 100.0) } else { 100.0 },
                        "limitLower": Value::Null,
                        "limitUpper": Value::Null,
                        "confidence": Value::Null,
                        "samples": Value::Null,
                        "intervalScope": Value::Null,
                        "learned": false,
                        "source": "local",
                    }))
                }).collect()
            }
            None => Vec::new(),
        };
        // Learned/observed windows: a stated ceiling (limitUpper) or
        // a proven floor (limitLower number, limitUpper null) both
        // reach the UI; seen-usage-only (limitLower null) does not —
        // that fabricated limits from bare usage. Floor rows carry
        // limit/remaining/pct null, source "observed", learned false.
        // Contract frozen for dashboard E slice.
        for window in &observed {
            if !window["limitLower"].is_number() {
                continue;
            }
            if let Some(existing) = windows.iter_mut().find(|w| w["name"] == window["name"]) {
                if let Some(object) = existing.as_object_mut() {
                    object.insert("limitLower".into(), window["limitLower"].clone());
                    object.insert("limitUpper".into(), window["limitUpper"].clone());
                    object.insert("confidence".into(), window["confidence"].clone());
                    object.insert("samples".into(), window["samples"].clone());
                    object.insert("intervalScope".into(), window["intervalScope"].clone());
                    if window["learned"] == true {
                        object.insert("learned".into(), json!(true));
                    }
                }
                continue;
            }
            let kind = match window["name"].as_str() {
                Some("rps" | "tps") => "per second",
                Some("rpm" | "tpm") => "per minute",
                Some("rph" | "tph") => "per hour",
                Some("rpd" | "tpd") => "daily",
                Some("rpw" | "tpw") => "weekly",
                Some("rp_month" | "tp_month") => "monthly",
                _ => "observed",
            };
            windows.push(json!({
                "name": window["name"],
                "kind": kind,
                "unit": window["unit"],
                "used": window["used"],
                "usedScope": window["usedScope"],
                "limit": window["limitUpper"],
                "limitScope": "provider-model",
                "intervalScope": window["intervalScope"],
                "limitLower": window["limitLower"],
                "limitUpper": window["limitUpper"],
                "remaining": Value::Null,
                "remainingPercent": Value::Null,
                "confidence": window["confidence"],
                "samples": window["samples"],
                "learned": window["learned"],
                "source": window["source"],
            }));
        }
        let quota_status = if windows.iter().any(|w| w["source"] == "local") {
            "local"
        } else if windows.iter().any(|w| w["learned"] == true) {
            "learned"
        } else if !windows.is_empty() {
            "observed"
        } else {
            "unknown"
        };
        rows.push(json!({
            "provider": provider,
            "connection_id": connection_id,
            "name": name,
            "windows": windows,
            "quotaStatus": quota_status,
            "requests": {
                "s": used("rps"), "m": used("rpm"), "h": used("rph"),
                "d": used("rpd"), "w": used("rpw"), "month": used("rp_month"),
            },
            "tokens": {
                "s": used("tps"), "m": used("tpm"), "h": used("tph"),
                "d": used("tpd"), "w": used("tpw"), "month": used("tp_month"),
            },
            // counts contract: requests/tokens values are this
            // account's window counts; null = unknown/not tracked,
            // 0 = tracked and zero. Never render null as 0.
            "countsScope": "account",
            "verdict": verdict,
            "retry_after_ms": retry_after_ms,
            "cooldownScope": summary_gate.map(|row| row.scope),
            "cooldownReason": summary_gate.map(|row| row.reason),
            "cooldownModel": summary_gate.map(|row| row.model.clone()),
            "anchorTimezone": "UTC",
        }));
    }
    rows
}

// ---------------------------------------------------------------------------
// Parsing a PUT body
// ---------------------------------------------------------------------------

/// Canonical field name for an incoming key; `rp_month`, `rpMonth` and
/// `rp-month` all name the same budget. `None` means the key is not a limit.
fn canonical_field(key: &str) -> Option<&'static str> {
    let lowered: String = key
        .chars()
        .filter(|c| *c != '_' && *c != '-' && *c != ' ')
        .flat_map(|c| c.to_lowercase())
        .collect();
    let canonical = match lowered.as_str() {
        "rps" => "rps",
        "tps" => "tps",
        "rpm" => "rpm",
        "tpm" => "tpm",
        "rph" => "rph",
        "tph" => "tph",
        "rpd" => "rpd",
        "tpd" => "tpd",
        "rpw" => "rpw",
        "tpw" => "tpw",
        "rpmonth" => "rpMonth",
        "tpmonth" => "tpMonth",
        _ => return None,
    };
    // Guard the table against drift: a rename above must land in LIMIT_FIELDS.
    debug_assert!(LIMIT_FIELDS.contains(&canonical));
    Some(canonical)
}

fn set_field(set: &mut LimitSet, field: &str, value: Option<u64>) {
    match field {
        "rps" => set.rps = value,
        "tps" => set.tps = value,
        "rpm" => set.rpm = value,
        "tpm" => set.tpm = value,
        "rph" => set.rph = value,
        "tph" => set.tph = value,
        "rpd" => set.rpd = value,
        "tpd" => set.tpd = value,
        "rpw" => set.rpw = value,
        "tpw" => set.tpw = value,
        "rpMonth" => set.rp_month = value,
        "tpMonth" => set.tp_month = value,
        _ => {}
    }
}

fn window_entries(windows: &LimitWindows) -> [(&'static str, WindowMode); 12] {
    [
        ("rps", windows.rps),
        ("tps", windows.tps),
        ("rpm", windows.rpm),
        ("tpm", windows.tpm),
        ("rph", windows.rph),
        ("tph", windows.tph),
        ("rpd", windows.rpd),
        ("tpd", windows.tpd),
        ("rpw", windows.rpw),
        ("tpw", windows.tpw),
        ("rpMonth", windows.rp_month),
        ("tpMonth", windows.tp_month),
    ]
}

fn parse_windows(raw: Option<&Value>, label: &str) -> Result<LimitWindows, String> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok(LimitWindows::default());
    };
    // Unknown window keys / timezone fields are write errors, never
    // silently ignored: anchors are UTC only, and a dropped
    // `timezone: "Asia/Tehran"` would reset at the wrong hour.
    let normalized = if let Some(object) = raw.as_object() {
        let mut map = Map::new();
        for (key, value) in object {
            // Same canonicalisation as limit keys (`rp_month`/`rpMonth`/
            // `rp-month` are one budget); normalize before deserializing
            // so a variant spelling is applied, not silently dropped by
            // the camelCase field names.
            let Some(canonical) = canonical_field(key) else {
                return Err(format!(
                    "{label}: unknown window '{key}' (anchors are UTC; timezone is not configurable)"
                ));
            };
            if let Some(fixed) = value.get("fixed").and_then(|v| v.as_object()) {
                for field in fixed.keys() {
                    if !matches!(
                        field.as_str(),
                        "anchorMinute" | "anchor_minute" | "anchorWeekday" | "anchor_weekday"
                    ) {
                        return Err(format!(
                            "{label}: unknown fixed-window field '{field}' (anchors are UTC)"
                        ));
                    }
                }
            }
            map.insert(canonical.to_string(), value.clone());
        }
        Value::Object(map)
    } else {
        raw.clone()
    };
    let windows: LimitWindows = serde_json::from_value(normalized)
        .map_err(|error| format!("{label}: invalid windows: {error}"))?;
    for (name, mode) in window_entries(&windows) {
        if let WindowMode::Fixed {
            anchor_weekday: Some(weekday),
            ..
        } = mode
        {
            if weekday > 6 {
                return Err(format!(
                    "{label}: {name} anchorWeekday must be 0 (Sunday) ..= 6 (Saturday), got {weekday}"
                ));
            }
        }
    }
    Ok(windows)
}

/// Build a [`LimitSet`] from a JSON object: absent/null = no limit, `0` = no
/// limit (the document's own spelling), a negative or fractional number is a
/// client bug and is refused rather than silently clamped.
fn parse_limit_set(
    raw: Option<&Value>,
    windows: Option<&Value>,
    label: &str,
) -> Result<LimitSet, String> {
    let mut set = LimitSet::default();
    match raw {
        None | Some(Value::Null) => {}
        Some(Value::Object(object)) => {
            for (key, value) in object {
                if key.eq_ignore_ascii_case("windows") {
                    continue;
                }
                if key.eq_ignore_ascii_case("unit") {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| format!("{label}: unit must be a string, got {value}"))?;
                    set.unit = QuotaUnit::parse(raw).ok_or_else(|| {
                        format!(
                            "{label}: unknown unit '{raw}' (expected tokens|requests|neurons|usd)"
                        )
                    })?;
                    continue;
                }
                if key.eq_ignore_ascii_case("unitsPer1kTokens")
                    || key.eq_ignore_ascii_case("units_per_1k_tokens")
                {
                    set.units_per_1k_tokens = match value {
                        Value::Null => None,
                        Value::Number(number) => Some(number.as_f64().ok_or_else(|| {
                            format!("{label}: units_per_1k_tokens must be a number")
                        })?),
                        other => {
                            return Err(format!(
                                "{label}: units_per_1k_tokens must be a number, got {other}"
                            ))
                        }
                    };
                    continue;
                }
                let Some(field) = canonical_field(key) else {
                    return Err(format!("{label}: unknown limit '{key}'"));
                };
                let amount = match value {
                    Value::Null => None,
                    Value::Number(number) => {
                        let amount = number.as_u64().ok_or_else(|| {
                            format!("{label}: {field} must be a non-negative integer, got {number}")
                        })?;
                        // 0 is how the document spells "unlimited".
                        (amount > 0).then_some(amount)
                    }
                    other => return Err(format!("{label}: {field} must be a number, got {other}")),
                };
                set_field(&mut set, field, amount);
            }
        }
        Some(other) => return Err(format!("{label}: limits must be an object, got {other}")),
    }
    let nested = raw.and_then(|value| value.get("windows"));
    set.windows = parse_windows(windows.or(nested), label)?;
    set.validate_unit(label)?;
    Ok(set)
}

/// Parse one pool object (limits document + pools CRUD share the shape).
/// Members may be `{provider?, connection_id}` objects or bare
/// connection-id strings; `unit`/`units_per_1k_tokens` may sit on the
/// pool or inside `limits`.
fn parse_pool(raw: &Value) -> Result<QuotaPool, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| format!("pool must be an object, got {raw}"))?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let id = text("id").unwrap_or_default();
    let label = if id.is_empty() {
        "pool".to_string()
    } else {
        format!("pool '{id}'")
    };
    let members_raw = object
        .get("members")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label}: members must be an array"))?;
    let mut members = Vec::with_capacity(members_raw.len());
    for member in members_raw {
        match member {
            Value::String(connection_id) => members.push(PoolMember {
                provider: None,
                connection_id: connection_id.trim().to_string(),
            }),
            Value::Object(member) => {
                let connection_id = member
                    .get("connection_id")
                    .or_else(|| member.get("connectionId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let provider = member
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                members.push(PoolMember {
                    provider,
                    connection_id,
                });
            }
            other => {
                return Err(format!(
                    "{label}: member must be a connection id string or object, got {other}"
                ))
            }
        }
    }
    // Pool-level unit shorthand folds into the limits object.
    let mut limits_raw = object.get("limits").cloned().unwrap_or_else(|| json!({}));
    if let Some(limits_object) = limits_raw.as_object_mut() {
        for key in ["unit", "units_per_1k_tokens", "unitsPer1kTokens"] {
            if !limits_object.contains_key(key) {
                if let Some(value) = object.get(key) {
                    limits_object.insert(key.to_string(), value.clone());
                }
            }
        }
    }
    let limits = parse_limit_set(Some(&limits_raw), object.get("windows"), &label)?;
    let pool = QuotaPool {
        id,
        name: text("name").unwrap_or_default(),
        members,
        limits,
        enabled: object
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    pool.validate()?;
    Ok(pool)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct LimitsDoc {
    /// Echoed by GET for the page; accepted and ignored on PUT so a
    /// round-tripped document is not refused.
    #[allow(dead_code)]
    units: Option<Value>,
    #[serde(alias = "provider_defaults")]
    provider_defaults: BTreeMap<String, Value>,
    windows: BTreeMap<String, Value>,
    accounts: BTreeMap<String, AccountDoc>,
    /// Absent = preserve existing pools on PUT; present (incl. `[]`) =
    /// replace them.
    pools: Option<Vec<Value>>,
    #[serde(alias = "queue_wait_ms")]
    queue_wait_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
struct AccountDoc {
    provider: Option<String>,
    #[allow(dead_code)] // echoed for readability; the roster is authoritative
    name: Option<String>,
    limits: Option<Value>,
    windows: Option<Value>,
    /// Echoed by GET; accepted and ignored on PUT (round-trip).
    /// A wrong-shape `accounts: {id: {rpm: 2}}` is now a 400 naming
    /// the unknown field instead of a silently dropped cap.
    #[allow(dead_code)]
    inherits: Option<bool>,
}

/// Turn the page's document into the tracker's, refusing anything that would
/// change the meaning of a stored number.
fn build_document(doc: LimitsDoc) -> Result<QuotaLimits, String> {
    let mut out = QuotaLimits::default();
    if let Some(wait) = doc.queue_wait_ms {
        out.queue_wait_ms = wait;
    }
    for (key, raw) in &doc.provider_defaults {
        let provider = key.trim();
        if provider.is_empty() {
            return Err("provider id must not be empty".to_string());
        }
        let label = format!("provider '{provider}'");
        let set = parse_limit_set(Some(raw), doc.windows.get(key), &label)?;
        // Nothing left to enforce: keep the provider unconfigured rather than
        // storing an empty default the page would render as a real row.
        if set.is_empty() {
            continue;
        }
        out.provider_defaults.insert(provider.to_string(), set);
    }
    for (key, account) in &doc.accounts {
        let connection_id = key.trim();
        if connection_id.is_empty() {
            return Err("account connection id must not be empty".to_string());
        }
        // Both keys absent means "no override" (the client dropped it); an
        // explicit object — even one with every field blank — is an override
        // that disables the provider default, which is a real configuration.
        if account.limits.is_none() && account.windows.is_none() {
            continue;
        }
        let label = format!("account '{connection_id}'");
        let set = parse_limit_set(account.limits.as_ref(), account.windows.as_ref(), &label)?;
        out.accounts.insert(connection_id.to_string(), set);
    }
    if let Some(pools) = &doc.pools {
        for raw in pools {
            out.pools.push(parse_pool(raw)?);
        }
    }
    out.validate()?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn require_management_or_reply(state: &Arc<AppState>, headers: &HeaderMap) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

fn pool_touches_internal(state: &AppState, pool: &QuotaPool) -> bool {
    pool.members.iter().any(|member| {
        crate::server::admin::internal_connection_touched(state, &member.connection_id)
            || member.provider.as_deref().is_some_and(|provider| {
                crate::server::admin::internal_provider_touched(state, provider)
            })
            || crate::server::admin::internal_provider_touched(state, &member.connection_id)
    })
}

fn limits_diff_touches_internal(
    state: &AppState,
    before: &QuotaLimits,
    after: &QuotaLimits,
) -> bool {
    if before.queue_wait_ms != after.queue_wait_ms
        && crate::server::admin::any_internal_connection(state)
    {
        return true;
    }
    let providers: std::collections::HashSet<&String> = before
        .provider_defaults
        .keys()
        .chain(after.provider_defaults.keys())
        .collect();
    if providers.iter().any(|provider| {
        before.provider_defaults.get(*provider) != after.provider_defaults.get(*provider)
            && crate::server::admin::internal_provider_touched(state, provider)
    }) {
        return true;
    }
    let accounts: std::collections::HashSet<&String> = before
        .accounts
        .keys()
        .chain(after.accounts.keys())
        .collect();
    if accounts.iter().any(|account| {
        before.accounts.get(*account) != after.accounts.get(*account)
            && (crate::server::admin::internal_connection_touched(state, account)
                || crate::server::admin::internal_provider_touched(state, account))
    }) {
        return true;
    }
    let pool_ids: std::collections::HashSet<&String> = before
        .pools
        .iter()
        .chain(after.pools.iter())
        .map(|pool| &pool.id)
        .collect();
    pool_ids.iter().any(|id| {
        let b = before.pools.iter().find(|pool| &pool.id == *id);
        let a = after.pools.iter().find(|pool| &pool.id == *id);
        b != a
            && (b.is_some_and(|pool| pool_touches_internal(state, pool))
                || a.is_some_and(|pool| pool_touches_internal(state, pool)))
    })
}

fn quota_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    touches: bool,
    what: &str,
) -> Option<Response> {
    crate::server::admin::internal_routing_gate(state, headers, touches, what)
        .err()
        .map(Into::into)
}

/// `GET /v1/quota/limits`
pub async fn limits_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let index = account_index(&state);
    (
        StatusCode::OK,
        Json(document_view(&state.quota.limits(), &index)),
    )
        .into_response()
}

/// `PUT /v1/quota/limits` — replace the whole document.
///
/// Validation runs before anything is written, and the file is committed
/// atomically, so a refused body leaves both the file and the live tracker
/// untouched.
pub async fn limits_put(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let doc: LimitsDoc = match serde_json::from_slice(&body) {
        Ok(doc) => doc,
        Err(error) => {
            return crate::errors::ApiError::new(400, format!("invalid quota document: {error}"))
                .into()
        }
    };
    // A document without `pools` (older dashboard) preserves the pools
    // it does not know about; `pools: []` is the explicit clear.
    let preserve_pools = doc.pools.is_none();
    let mut limits = match build_document(doc) {
        Ok(limits) => limits,
        Err(message) => return crate::errors::ApiError::new(400, message).into(),
    };
    // Serialize against pool CRUD / onboarding edits: the preserved
    // pools must be the ones live at write time, not at parse time.
    let _gate = crate::server::admin::gate_apply_lock();
    let _update = state.quota.lock_limits_update();
    if preserve_pools {
        limits.pools = state.quota.limits().pools;
    } else if let Err(message) = validate_pool_members(&state, &limits.pools) {
        return crate::errors::ApiError::new(400, message).into();
    }
    if let Some(response) = quota_gate(
        &state,
        &headers,
        limits_diff_touches_internal(&state, &state.quota.limits(), &limits),
        "changing quota limits for an internal provider connection",
    ) {
        return response;
    }
    if let Err(error) = limits.save(&state.config.data_dir) {
        return crate::errors::ApiError::new(
            500,
            format!(
                "could not write {}: {error}",
                crate::router::quota::FILE_NAME
            ),
        )
        .into();
    }
    state.quota.set_limits(limits.clone());
    state.audit(
        "quota.limits",
        format!(
            "providers={} accounts={} pools={}",
            limits.provider_defaults.len(),
            limits.accounts.len(),
            limits.pools.len()
        ),
        true,
    );
    let index = account_index(&state);
    (StatusCode::OK, Json(document_view(&limits, &index))).into_response()
}

/// `GET /v1/quota/usage`
pub async fn usage_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let now = crate::router::quota::now_ms();
    let index = account_index(&state);
    let known_models: BTreeMap<String, Vec<String>> = index
        .values()
        .map(|(provider, _)| provider.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|provider| {
            let models = state.models_for_provider(&provider);
            (provider, models)
        })
        .collect();
    let rows = usage_rows(&state.quota, &state.ratelimit, &index, &known_models, now);
    let pools: Vec<Value> = state
        .quota
        .limits()
        .pools
        .iter()
        .map(|pool| pool_view(&state.quota, pool, now))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "accounts": rows,
            "pools": pools,
            "generated_ms": now,
            "queue_wait_ms": state.quota.limits().queue_wait_ms,
        })),
    )
        .into_response()
}

/// Persist a mutated limits document and apply it live, or report the
/// write failure without touching the live tracker.
fn save_limits(state: &Arc<AppState>, limits: QuotaLimits) -> Result<(), Response> {
    if let Err(message) = limits.validate() {
        return Err(crate::errors::ApiError::new(400, message).into());
    }
    limits.save(&state.config.data_dir).map_err(|error| {
        let response: Response = crate::errors::ApiError::new(
            500,
            format!(
                "could not write {}: {error}",
                crate::router::quota::FILE_NAME
            ),
        )
        .into();
        response
    })?;
    state.quota.set_limits(limits);
    Ok(())
}

/// `GET /v1/quota/pools` — every pool with live usage in display units.
pub async fn pools_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let now = crate::router::quota::now_ms();
    let pools: Vec<Value> = state
        .quota
        .limits()
        .pools
        .iter()
        .map(|pool| pool_view(&state.quota, pool, now))
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "pools": pools,
            "units": ["tokens", "requests", "neurons", "usd"],
            "generated_ms": now,
        })),
    )
        .into_response()
}

/// `POST /v1/quota/pools` — create or replace one pool by id.
/// 201 when created, 200 when an existing pool was replaced.
pub async fn pools_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return crate::errors::ApiError::new(400, format!("invalid pool: {error}")).into()
        }
    };
    let pool = match parse_pool(&raw) {
        Ok(pool) => pool,
        Err(message) => return crate::errors::ApiError::new(400, message).into(),
    };
    if let Err(message) = validate_pool_members(&state, std::slice::from_ref(&pool)) {
        return crate::errors::ApiError::new(400, message).into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let _update = state.quota.lock_limits_update();
    let mut limits = state.quota.limits();
    let created = !limits.pools.iter().any(|existing| existing.id == pool.id);
    {
        let before = limits.pools.iter().find(|existing| existing.id == pool.id);
        let changed = before != Some(&pool);
        let touches = changed
            && (before.is_some_and(|b| pool_touches_internal(&state, b))
                || pool_touches_internal(&state, &pool));
        if let Some(response) = quota_gate(
            &state,
            &headers,
            touches,
            "changing a quota pool for an internal provider connection",
        ) {
            return response;
        }
    }
    match limits
        .pools
        .iter_mut()
        .find(|existing| existing.id == pool.id)
    {
        Some(slot) => *slot = pool.clone(),
        None => limits.pools.push(pool.clone()),
    }
    if let Err(response) = save_limits(&state, limits) {
        return response;
    }
    state.audit("quota.pool.upsert", format!("pool={}", pool.id), true);
    let now = crate::router::quota::now_ms();
    (
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(json!({
            "pool": pool_view(&state.quota, &pool, now),
            "created": created,
        })),
    )
        .into_response()
}

/// `GET /v1/quota/pools/{id}`
pub async fn pool_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let limits = state.quota.limits();
    match limits.pools.iter().find(|pool| pool.id == id) {
        Some(pool) => (
            StatusCode::OK,
            Json(json!({ "pool": pool_view(&state.quota, pool, crate::router::quota::now_ms()) })),
        )
            .into_response(),
        None => crate::errors::ApiError::new(404, format!("pool '{id}' not found")).into(),
    }
}

/// `PATCH /v1/quota/pools/{id}` — partial update: `name`, `enabled`,
/// `members` (replaces the list), `limits`+`windows` (replaces the
/// budget set). Absent fields keep their stored values.
pub async fn pool_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let raw: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return crate::errors::ApiError::new(400, format!("invalid pool patch: {error}")).into()
        }
    };
    let _gate = crate::server::admin::gate_apply_lock();
    let _update = state.quota.lock_limits_update();
    let mut limits = state.quota.limits();
    let Some(existing) = limits.pools.iter().find(|pool| pool.id == id).cloned() else {
        return crate::errors::ApiError::new(404, format!("pool '{id}' not found")).into();
    };
    // Merge over the stored document, then parse the whole pool so
    // validation sees exactly what would be stored.
    let mut merged = pool_document(&existing);
    if let (Some(merged_object), Some(patch_object)) = (merged.as_object_mut(), raw.as_object()) {
        for (key, value) in patch_object {
            if key != "id" {
                merged_object.insert(key.clone(), value.clone());
            }
        }
    }
    let pool = match parse_pool(&merged) {
        Ok(pool) => pool,
        Err(message) => return crate::errors::ApiError::new(400, message).into(),
    };
    if raw.get("members").is_some() {
        if let Err(message) = validate_pool_members(&state, std::slice::from_ref(&pool)) {
            return crate::errors::ApiError::new(400, message).into();
        }
    }
    {
        let touches = existing != pool
            && (pool_touches_internal(&state, &existing) || pool_touches_internal(&state, &pool));
        if let Some(response) = quota_gate(
            &state,
            &headers,
            touches,
            "changing a quota pool for an internal provider connection",
        ) {
            return response;
        }
    }
    if let Some(slot) = limits.pools.iter_mut().find(|pool| pool.id == id) {
        *slot = pool.clone();
    }
    if let Err(response) = save_limits(&state, limits) {
        return response;
    }
    state.audit("quota.pool.patch", format!("pool={id}"), true);
    (
        StatusCode::OK,
        Json(json!({
            "pool": pool_view(&state.quota, &pool, crate::router::quota::now_ms())
        })),
    )
        .into_response()
}

/// `DELETE /v1/quota/pools/{id}`
pub async fn pool_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let _update = state.quota.lock_limits_update();
    let mut limits = state.quota.limits();
    if let Some(existing) = limits.pools.iter().find(|pool| pool.id == id) {
        if let Some(response) = quota_gate(
            &state,
            &headers,
            pool_touches_internal(&state, existing),
            "deleting a quota pool for an internal provider connection",
        ) {
            return response;
        }
    }
    let before = limits.pools.len();
    limits.pools.retain(|pool| pool.id != id);
    if limits.pools.len() == before {
        return crate::errors::ApiError::new(404, format!("pool '{id}' not found")).into();
    }
    if let Err(response) = save_limits(&state, limits) {
        return response;
    }
    state.audit("quota.pool.delete", format!("pool={id}"), true);
    (StatusCode::OK, Json(json!({ "deleted": true, "id": id }))).into_response()
}

/// `GET /v1/quota/learned` — smart-429 state: per provider+model estimated
/// quota intervals [lower, upper] with confidence/samples, last 429
/// attribution, and per-key cooldowns. Dashboard UI is Eli's follow-up;
/// this is the API contract for it.
pub async fn learned_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let now = crate::router::quota::now_ms();
    let mut snapshot = state.ratelimit.snapshot_json(now);
    if let Some(map) = snapshot.as_object_mut() {
        map.insert("generatedMs".into(), json!(now));
    }
    (StatusCode::OK, Json(snapshot)).into_response()
}

/// `POST /v1/quota/reset` — `{provider?, connection_id?}`.
///
/// Both absent clears every account; a provider alone clears its accounts.
pub async fn reset_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let body: Value = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(error) => {
                return crate::errors::ApiError::new(400, format!("invalid body: {error}")).into()
            }
        }
    };
    // Strict DTO: a typo'd field must not clear every account.
    let Some(object) = body.as_object() else {
        return crate::errors::ApiError::new(
            400,
            "quota reset body must be a JSON object naming provider, connection_id, pool_id, or {\"all\":true}",
        )
        .into();
    };
    for (key, value) in object {
        match key.as_str() {
            "provider" | "connection_id" | "connectionId" | "pool_id" | "poolId" => {
                if !value.is_string() {
                    return crate::errors::ApiError::new(400, format!("{key} must be a string"))
                        .into();
                }
            }
            "all" => {
                if !value.is_boolean() {
                    return crate::errors::ApiError::new(400, "all must be a boolean").into();
                }
            }
            other => {
                return crate::errors::ApiError::new(
                    400,
                    format!("unknown field '{other}' in quota reset body"),
                )
                .into()
            }
        }
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let reset_all = body.get("all").and_then(Value::as_bool) == Some(true);
    if !reset_all
        && text("provider").is_none()
        && text("connection_id").is_none()
        && text("connectionId").is_none()
        && text("pool_id").is_none()
        && text("poolId").is_none()
    {
        return crate::errors::ApiError::new(
            400,
            "quota reset needs provider, connection_id, pool_id, or {\"all\":true} to clear everything",
        )
        .into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let connection_id = text("connection_id").or_else(|| text("connectionId"));
    let explicit_provider = text("provider");
    if let Some(pool_id) = text("pool_id").or_else(|| text("poolId")) {
        if !state
            .quota
            .limits()
            .pools
            .iter()
            .any(|pool| pool.id == pool_id)
        {
            return crate::errors::ApiError::new(404, format!("pool '{pool_id}' not found")).into();
        }
        if let Some(pool) = state
            .quota
            .limits()
            .pools
            .iter()
            .find(|pool| pool.id == pool_id)
        {
            if let Some(response) = quota_gate(
                &state,
                &headers,
                pool_touches_internal(&state, pool),
                "resetting quota for an internal provider connection",
            ) {
                return response;
            }
        }
        let cleared = state.quota.reset_pool(&pool_id);
        state.audit("quota.reset", format!("pool={pool_id}"), true);
        return (
            StatusCode::OK,
            Json(json!({
                "reset": usize::from(cleared),
                "pool_id": pool_id,
                "systems_reset": ["quota_counters"],
                "systems_not_reset": ["upstream_anchors", "api_key_spend", "provider_cutoffs_config"],
            })),
        )
            .into_response();
    }
    let index = account_index(&state);
    let provider = match (&connection_id, &explicit_provider) {
        (Some(_connection_id), Some(provider)) => Some(provider.clone()),
        (Some(connection_id), None) => match index.get(connection_id) {
            // An account we cannot attribute to a provider has no budget to
            // clear; say so instead of reporting a no-op as a success.
            Some((provider, _)) if !provider.is_empty() => Some(provider.clone()),
            _ => {
                return crate::errors::ApiError::new(
                    404,
                    format!("account '{connection_id}' is not known to any provider"),
                )
                .into()
            }
        },
        (None, provider) => provider.clone(),
    };
    if let Some(provider) = &provider {
        let known = state.registry.get(provider).is_some()
            || index.values().any(|(p, _)| p == provider)
            || state
                .quota
                .limits()
                .provider_defaults
                .contains_key(provider);
        if !known {
            return crate::errors::ApiError::new(404, format!("provider '{provider}' not found"))
                .into();
        }
    }
    {
        let touches = if reset_all && provider.is_none() && connection_id.is_none() {
            crate::server::admin::any_internal_connection(&state)
        } else {
            provider
                .as_deref()
                .is_some_and(|p| crate::server::admin::internal_provider_touched(&state, p))
                || connection_id
                    .as_deref()
                    .is_some_and(|id| crate::server::admin::internal_connection_touched(&state, id))
        };
        if let Some(response) = quota_gate(
            &state,
            &headers,
            touches,
            "resetting quota for an internal provider connection",
        ) {
            return response;
        }
    }
    let cleared = state
        .quota
        .reset(provider.as_deref(), connection_id.as_deref());
    state.ratelimit.reset(
        provider.as_deref(),
        connection_id.as_deref(),
        crate::router::quota::now_ms(),
    );
    // The escape hatch must escape: circuit cooldowns/breakers for
    // the same scope clear too, or a lying header keeps the account
    // bricked after reset (learned state cleared, dispatch still 503).
    let circuits_cleared =
        state
            .circuits
            .reset_cooldowns(provider.as_deref(), None, connection_id.as_deref());
    state.audit(
        "quota.reset",
        format!(
            "provider={} connection_id={}",
            provider.as_deref().unwrap_or("*"),
            connection_id.as_deref().unwrap_or("*")
        ),
        true,
    );
    (
        StatusCode::OK,
        Json(json!({
            "reset": cleared,
            "provider": provider,
            "connection_id": connection_id,
            "circuits_cleared": circuits_cleared,
            "systems_reset": ["quota_counters", "learned_rate_limits", "circuit_cooldowns"],
            "systems_not_reset": ["upstream_anchors", "api_key_spend", "provider_cutoffs_config"],
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `GET /v1/quota/selection` — smart account-selection state: mode, pin
/// count, affinity hit rate, estimated cache savings vs cold ingest, and
/// per-reason selection counts. Dashboard panel is Eli's follow-up; the
/// `selection` settings group (mode/TTL/thresholds/cache groups) is
/// editable via PATCH /v1/settings.
pub async fn selection_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let config = state
        .selection_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_default();
    let mut snapshot = state
        .selection
        .snapshot_json(&config, crate::router::quota::now_ms());
    if let Some(map) = snapshot.as_object_mut() {
        map.insert("generatedMs".into(), json!(crate::router::quota::now_ms()));
    }
    (StatusCode::OK, Json(snapshot)).into_response()
}

fn provider_selection_json(state: &AppState, provider_id: &str) -> Value {
    let config = state
        .selection_config
        .read()
        .map(|c| c.clone())
        .unwrap_or_default();
    json!({
        "provider_id": provider_id,
        "mode": config.provider_mode(provider_id).map(|m| m.as_str()),
        "effective_mode": config.mode_for(provider_id).as_str(),
        "global_mode": config.mode.as_str(),
    })
}

/// `GET /v1/providers/{provider}/selection` — the provider's selection-mode
/// override (`mode: null` = inherit), the mode actually in force, and
/// the gateway-wide mode it inherits from.
pub async fn provider_selection_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(provider_id): axum::extract::Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    if !crate::router::selection::valid_provider_id(&provider_id) {
        return crate::errors::ApiError::new(400, "invalid provider id").into();
    }
    (
        StatusCode::OK,
        Json(provider_selection_json(&state, &provider_id)),
    )
        .into_response()
}

/// `PUT /v1/providers/{provider}/selection` — `{mode: "smart"|"headroom"|
/// "round-robin"|null}`; `null` clears the override back to inherit.
/// Unknown mode (or a missing `mode` field) is a 400 and stores
/// nothing. Persisted in the settings document
/// (`selection.provider_modes`, so settings backup carries it) and
/// published to the live selection config before replying — a
/// persistence failure is a 500, never a pretend save.
pub async fn provider_selection_put(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(provider_id): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> Response {
    // Proof captured before authorization (Eli BLOCK9): this
    // writes the settings document, so it crosses the same
    // writer-gate choke as settings PATCH/POST — the proof
    // is rechecked inside the gate before the stored
    // document is loaded.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    if !crate::router::selection::valid_provider_id(&provider_id) {
        return crate::errors::ApiError::new(400, "invalid provider id").into();
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => {
            return crate::errors::ApiError::new(400, format!("invalid body: {error}")).into()
        }
    };
    let mode =
        match body.get("mode") {
            Some(Value::Null) => None,
            Some(Value::String(raw)) => match crate::router::selection::SelectionMode::parse(raw) {
                Some(mode) => Some(mode),
                None => return crate::errors::ApiError::new(
                    400,
                    format!(
                        "unknown selection mode {raw:?} (expected smart|headroom|round-robin|null)"
                    ),
                )
                .into(),
            },
            Some(_) => {
                return crate::errors::ApiError::new(
                    400,
                    "mode must be \"smart\", \"headroom\", \"round-robin\" or null",
                )
                .into()
            }
            None => {
                return crate::errors::ApiError::new(
                    400,
                    "missing required field: mode (null clears the override)",
                )
                .into()
            }
        };
    // Same write lock as settings PATCH/POST: serialise the
    // read-modify-write so a concurrent settings edit cannot lose (or
    // be lost by) this override. The gate judges the stored
    // document under that lock (not the derived live config) and
    // the gate-apply lock, so a stale admin no-op cannot land
    // after an operator change or internal-connection creation.
    // Lock order settings write lock -> gate-apply -> restore
    // writer gate, as in settings PATCH/POST.
    let _guard = crate::server::settings_store::write_lock().await;
    let _gate = crate::server::admin::gate_apply_lock();
    // Writer gate + proof recheck (Eli BLOCK9), held across
    // load-gate-update-refresh below: a credential revoked or
    // evicted while this queued refuses instead of landing,
    // and the override merges onto the restored document
    // rather than overwriting it with a stale
    // read-modify-write. No await past this point.
    let Some(_writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "provider_selection.update",
            "stale credential proof refused; selection unchanged",
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "credential is no longer current; log in again and retry",
        )
        .into();
    };
    let store = crate::server::settings_store::SettingsStore::new(&state.config.data_dir);
    {
        let current = store
            .load()
            .selection
            .provider_modes
            .get(&provider_id)
            .copied();
        if let Some(response) = quota_gate(
            &state,
            &headers,
            current != mode
                && crate::server::admin::internal_provider_touched(&state, &provider_id),
            "changing account selection for an internal provider connection",
        ) {
            return response;
        }
    }
    let saved = store.update(|doc| match mode {
        Some(mode) => {
            doc.selection
                .provider_modes
                .insert(provider_id.clone(), mode);
        }
        None => {
            doc.selection.provider_modes.remove(&provider_id);
        }
    });
    match saved {
        Ok(saved) => {
            state.refresh_settings(&saved);
            state.audit(
                "provider_selection.update",
                format!(
                    "provider={} mode={}",
                    provider_id,
                    mode.map(|m| m.as_str()).unwrap_or("inherit")
                ),
                true,
            );
            (
                StatusCode::OK,
                Json(provider_selection_json(&state, &provider_id)),
            )
                .into_response()
        }
        Err(error) => crate::errors::ApiError::new(500, error).into(),
    }
}

/// One upstream reading as the dashboard consumes it: the reading plus
/// per-model remaining-request estimates at the documented typical
/// request shape, so the UI never re-derives neuron math.
fn upstream_view(reading: &crate::upstream_quota::QuotaReading, now: u128) -> Value {
    let mut value = serde_json::to_value(reading).unwrap_or_else(|_| json!({}));
    if let Some(map) = value.as_object_mut() {
        map.insert("fresh".into(), json!(reading.fresh(now)));
        map.insert("estimatedFresh".into(), json!(reading.estimated_fresh(now)));
        map.insert(
            "estRequestShape".into(),
            json!({
                "inputTokens": crate::upstream_quota::EST_INPUT_TOKENS,
                "outputTokens": crate::upstream_quota::EST_OUTPUT_TOKENS,
            }),
        );
        if let Some(prices) = map.get_mut("modelPrices").and_then(Value::as_array_mut) {
            for (row, price) in prices.iter_mut().zip(reading.model_prices.iter()) {
                if let Some(row) = row.as_object_mut() {
                    row.insert(
                        "estRequestsRemaining".into(),
                        match price.est_requests_remaining(reading.estimated_remaining_today) {
                            Some(n) => json!(n),
                            None => Value::Null,
                        },
                    );
                }
            }
        }
    }
    value
}

/// One provider's header-learned/observed reading for
/// `/v1/quota/upstream`, or `None` when nothing is known. A
/// floor-only interval (observed usage, no stated ceiling) is
/// still a reading (`source: "observed"`): requiring a ceiling
/// put actively-serving providers in `unknownProviders` with an
/// empty learnedReadings list. Windows carry the seam contract
/// fields (`usedScope: "provider"`, `intervalScope`, nulls for
/// unknown limit/remaining — never fake zero).
fn learned_reading(provider: &str, windows: Vec<Value>) -> Option<Value> {
    let known = windows
        .iter()
        .any(|w| w["learned"] == true || w["limitLower"].is_number());
    if !known {
        return None;
    }
    let source = if windows.iter().any(|w| w["learned"] == true) {
        "learned"
    } else {
        "observed"
    };
    Some(json!({"provider": provider, "source": source, "windows": windows}))
}

/// Credential fingerprints of enabled connections carrying a usable key.
///
/// The reading cache is keyed by credential and outlives a disable,
/// delete, or key rotation until the next refresh prunes nothing — so
/// reads filter through this set, or a disabled key's allocation keeps
/// counting in the quota sums. A credential shared with an enabled
/// sibling stays: the budget belongs to the key, not the connection
/// that happened to fetch it.
fn enabled_reading_credentials(state: &AppState) -> std::collections::HashSet<String> {
    state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|conn| conn.enabled)
        .filter_map(|conn| {
            conn.api_key
                .filter(|key| crate::config::is_usable_api_key(key))
        })
        .map(|key| crate::usage_probe::credential_id(&key))
        .collect()
}

fn retain_enabled_readings(
    readings: Vec<std::sync::Arc<crate::upstream_quota::QuotaReading>>,
    enabled_credentials: &std::collections::HashSet<String>,
) -> Vec<std::sync::Arc<crate::upstream_quota::QuotaReading>> {
    readings
        .into_iter()
        .filter(|reading| enabled_credentials.contains(&reading.credential))
        .collect()
}

/// `GET /v1/quota/upstream` — provider-reported quota (Cloudflare
/// neurons today) per covered connection, from cache. `?refresh=1`
/// fetches first. Management-gated; no secrets in the payload.
pub async fn upstream_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    if matches!(query.get("refresh").map(String::as_str), Some("1" | "true")) {
        crate::upstream_quota::refresh_all_for_principal(
            &state,
            crate::server::auth::is_admin_key_credential(&state, &headers),
        )
        .await;
    }
    let now = crate::usage_probe::now_ms();
    let readings: Vec<Value> = retain_enabled_readings(
        crate::upstream_quota::snapshot_all(),
        &enabled_reading_credentials(&state),
    )
    .iter()
    .map(|r| upstream_view(r, now))
    .collect();
    let fetchers: Vec<Value> = crate::upstream_quota::fetchers()
        .iter()
        .map(|f| json!({"id": f.id, "unit": f.unit, "requiredPermissions": f.required_permissions}))
        .collect();
    // Providers without a fetcher still report what headers taught
    // us, or explicit unknown — never an empty list implying zero.
    let now_u64 = now as u64;
    let mut learned: Vec<Value> = Vec::new();
    let mut unknown: Vec<Value> = Vec::new();
    for provider in state.providers_with_keys() {
        let windows = state.ratelimit.observed_windows(&provider, now_u64);
        if let Some(reading) = learned_reading(&provider, windows) {
            learned.push(reading);
        } else if !readings
            .iter()
            .any(|r| r["provider"].as_str() == Some(provider.as_str()))
        {
            unknown.push(json!({"provider": provider, "source": "unknown", "windows": []}));
        }
    }
    (
        StatusCode::OK,
        Json(json!({"generatedMs": now, "fetchers": fetchers, "readings": readings, "learnedReadings": learned, "unknownProviders": unknown})),
    )
        .into_response()
}

/// `POST /v1/quota/upstream/refresh` — fetch now, return the same
/// payload as the GET.
pub async fn upstream_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    crate::upstream_quota::refresh_all_for_principal(
        &state,
        crate::server::auth::is_admin_key_credential(&state, &headers),
    )
    .await;
    upstream_get(
        State(state),
        headers,
        axum::extract::Query(std::collections::HashMap::new()),
    )
    .await
}

/// `GET /v1/quota/upstream/{connection_id}` — one connection's reading
/// for the provider-details page; 404 when the connection has no
/// upstream fetcher or no reading yet.
pub async fn upstream_connection_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(connection_id): axum::extract::Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let now = crate::usage_probe::now_ms();
    match retain_enabled_readings(
        crate::upstream_quota::snapshot_all(),
        &enabled_reading_credentials(&state),
    )
    .into_iter()
    .find(|r| r.connection_id == connection_id)
    {
        Some(reading) => (StatusCode::OK, Json(upstream_view(&reading, now))).into_response(),
        None => crate::errors::ApiError::new(
            404,
            "no upstream quota reading for this connection (unsupported provider, no credential, or not fetched yet)",
        )
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_from(json_text: &str) -> Result<QuotaLimits, String> {
        let doc: LimitsDoc = serde_json::from_str(json_text).map_err(|e| e.to_string())?;
        build_document(doc)
    }

    #[test]
    fn quota_contract_seam_fixture() {
        // Seam contract r30-B (Eli UI2): exact field names/scopes.
        // Multi-account pm: m1 used2, m2 used3, m3 used7 in window.
        let now = crate::router::quota::now_ms();
        let ratelimit = crate::router::ratelimit::SmartRateLimiter::default();
        for (account, count) in [("m1", 2u64), ("m2", 3), ("m3", 7)] {
            for i in 0..count {
                ratelimit.record_success("pm", "model", account, 10, None, now + i);
            }
        }
        let tracker = QuotaTracker::new(QuotaLimits::default());
        let index: BTreeMap<String, (String, String)> = ["m1", "m2", "m3"]
            .iter()
            .map(|id| (id.to_string(), ("pm".to_string(), id.to_string())))
            .collect();
        let rows = usage_rows(&tracker, &ratelimit, &index, &BTreeMap::new(), now + 100);
        let m1 = rows.iter().find(|r| r["connection_id"] == "m1").unwrap();
        assert_eq!(m1["countsScope"], "account");
        assert_eq!(
            m1["requests"]["m"], 2,
            "per-account count, not provider total"
        );
        let rpm = m1["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "rpm")
            .expect("floor window present");
        // Floor-only account row: own floor, null ceiling/remaining,
        // null pooled samples/confidence.
        assert_eq!(rpm["used"], 2);
        assert_eq!(rpm["usedScope"], "account");
        assert_eq!(rpm["limit"], Value::Null);
        assert_eq!(rpm["limitLower"], 2, "own floor, not m3's 7");
        assert_eq!(rpm["limitUpper"], Value::Null);
        assert_eq!(rpm["remaining"], Value::Null);
        assert_eq!(rpm["remainingPercent"], Value::Null);
        assert_eq!(rpm["confidence"], Value::Null);
        assert_eq!(rpm["samples"], Value::Null);
        // Estimates are per provider+model+account now (G4):
        // intervalScope names that scope for the UI seam.
        assert_eq!(rpm["intervalScope"], "account-model");
        assert_eq!(rpm["learned"], false);
        assert_eq!(rpm["source"], "observed");
        // Upstream reading: floor-only state is a reading, not unknown.
        let windows = ratelimit.observed_windows("pm", now + 100);
        let reading = learned_reading("pm", windows).expect("observed reading");
        assert_eq!(reading["provider"], "pm");
        assert_eq!(reading["source"], "observed");
        let rpm = reading["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "rpm")
            .unwrap()
            .clone();
        assert_eq!(rpm["used"], 12, "provider scope sums accounts");
        assert_eq!(rpm["usedScope"], "provider");
        assert_eq!(rpm["limitLower"], 7, "pooled floor at provider scope");
        assert!(learned_reading("nope", Vec::new()).is_none());
    }

    #[test]
    fn pool_members_must_name_known_connections() {
        let index: BTreeMap<String, (String, String)> = [(
            "conn-a".to_string(),
            ("openai-compatible-pa".to_string(), "A".to_string()),
        )]
        .into_iter()
        .collect();
        let providers = vec!["openai-compatible-pa".to_string()];
        let bare_provider = parse_pool(&json!({
            "id": "p", "members": ["openai-compatible-pa"], "limits": {"rpm": 5}
        }))
        .unwrap();
        let err = validate_pool_members_known(&[bare_provider], &index, &providers).unwrap_err();
        assert!(err.contains("not a known connection_id"), "{err}");
        let good = parse_pool(&json!({
            "id": "p", "members": ["conn-a"], "limits": {"rpm": 5}
        }))
        .unwrap();
        assert!(validate_pool_members_known(&[good], &index, &providers).is_ok());
        // Config/env credential spelling stays valid.
        let config_cred = parse_pool(&json!({
            "id": "p",
            "members": [{"provider": "openai-compatible-pa", "connection_id": "openai-compatible-pa"}],
            "limits": {"rpm": 5}
        }))
        .unwrap();
        assert!(validate_pool_members_known(&[config_cred], &index, &providers).is_ok());
        // Provider mismatch on a known connection is refused.
        let mismatch = parse_pool(&json!({
            "id": "p",
            "members": [{"provider": "other", "connection_id": "conn-a"}],
            "limits": {"rpm": 5}
        }))
        .unwrap();
        assert!(validate_pool_members_known(&[mismatch], &index, &providers).is_err());
    }

    #[test]
    fn upstream_readings_drop_disabled_credentials() {
        let reading = |credential: &str, connection_id: &str| {
            std::sync::Arc::new(crate::upstream_quota::QuotaReading {
                credential: credential.to_string(),
                connection_id: connection_id.to_string(),
                allocation_per_day: 10_000.0,
                ..Default::default()
            })
        };
        let enabled: std::collections::HashSet<String> =
            ["cred-live".to_string()].into_iter().collect();
        let kept = retain_enabled_readings(
            vec![
                reading("cred-live", "conn-live"),
                reading("cred-disabled", "conn-disabled"),
                reading("cred-rotated-away", "conn-live"),
            ],
            &enabled,
        );
        assert_eq!(kept.len(), 1, "only the enabled credential's reading counts");
        assert_eq!(kept[0].connection_id, "conn-live");
    }

    #[test]
    fn zero_and_absent_budgets_mean_unlimited() {
        let limits = doc_from(
            r#"{
                "provider_defaults": { "openai": { "rps": 5, "tpm": 0, "rpd": null } },
                "windows": {}
            }"#,
        )
        .unwrap();
        let set = &limits.provider_defaults["openai"];
        assert_eq!(set.rps, Some(5));
        assert_eq!(set.tpm, None, "0 is the document's spelling for unlimited");
        assert_eq!(set.rpd, None);
        assert_eq!(limits.queue_wait_ms, 5_000, "absent keeps the default wait");
    }

    #[test]
    fn negative_and_fractional_budgets_are_refused() {
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "rpm": -1 } } }"#).unwrap_err();
        assert!(error.contains("non-negative integer"), "{error}");
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "rpm": 1.5 } } }"#).unwrap_err();
        assert!(error.contains("non-negative integer"), "{error}");
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "rpm": "60" } } }"#).unwrap_err();
        assert!(error.contains("must be a number"), "{error}");
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "notALimit": 1 } } }"#).unwrap_err();
        assert!(error.contains("unknown limit"), "{error}");
    }

    #[test]
    fn wrong_shape_account_override_is_refused_not_dropped() {
        // accounts:{id:{rpm:2}} used to parse as an empty override,
        // silently dropping the cap (and wiping provider defaults).
        let error = doc_from(r#"{ "accounts": { "conn-1": { "rpm": 2 } } }"#).unwrap_err();
        assert!(error.contains("rpm"), "{error}");
        let error = doc_from(r#"{ "bogus_top_level": {} }"#).unwrap_err();
        assert!(error.contains("bogus_top_level"), "{error}");
        // GET round-trip fields stay accepted.
        assert!(doc_from(
            r#"{ "units": ["tokens"], "accounts": { "conn-1": { "provider": "openai", "inherits": true } } }"#
        )
        .is_ok());
    }

    #[test]
    fn weekly_weekday_outside_zero_to_six_is_refused() {
        let error = doc_from(
            r#"{
                "provider_defaults": { "openai": { "rpw": 10 } },
                "windows": { "openai": {
                    "rpw": { "fixed": { "anchorMinute": 540, "anchorWeekday": 7 } }
                } }
            }"#,
        )
        .unwrap_err();
        assert!(error.contains("anchorWeekday"), "{error}");

        let limits = doc_from(
            r#"{
                "provider_defaults": { "openai": { "rpw": 10 } },
                "windows": { "openai": {
                    "rpw": { "fixed": { "anchorMinute": 540, "anchorWeekday": 1 } }
                } }
            }"#,
        )
        .unwrap();
        assert_eq!(
            limits.provider_defaults["openai"].windows.rpw,
            WindowMode::Fixed {
                anchor_minute: 540,
                anchor_weekday: Some(1)
            }
        );
    }

    #[test]
    fn a_provider_row_with_no_budget_is_dropped_and_a_blank_override_is_kept() {
        let limits = doc_from(
            r#"{
                "provider_defaults": { "openai": { "rpm": 0 } },
                "accounts": {
                    "conn-blank": { "provider": "openai", "limits": {} },
                    "conn-inherit": { "provider": "openai" }
                }
            }"#,
        )
        .unwrap();
        assert!(
            limits.provider_defaults.is_empty(),
            "an all-blank provider row is not a limit"
        );
        assert!(
            limits.accounts.contains_key("conn-blank"),
            "blank override is a real config"
        );
        assert!(
            !limits.accounts.contains_key("conn-inherit"),
            "no limits and no windows means 'inherit', not 'unlimited'"
        );
    }

    #[test]
    fn the_view_marks_inheriting_accounts_and_never_invents_limits() {
        let mut limits = QuotaLimits::default();
        let mut provider = LimitSet::default();
        provider.rpm = Some(60);
        limits
            .provider_defaults
            .insert("openai".to_string(), provider);
        let mut override_set = LimitSet::default();
        override_set.tpm = Some(1_000);
        limits.accounts.insert("conn-own".to_string(), override_set);

        let mut index = BTreeMap::new();
        index.insert(
            "conn-own".to_string(),
            ("openai".to_string(), "own".to_string()),
        );
        index.insert(
            "conn-heir".to_string(),
            ("openai".to_string(), "heir".to_string()),
        );

        let view = document_view(&limits, &index);
        assert_eq!(view["accounts"]["conn-own"]["inherits"], false);
        assert_eq!(view["accounts"]["conn-own"]["limits"]["tpm"], 1_000);
        assert_eq!(view["accounts"]["conn-heir"]["inherits"], true);
        assert!(
            view["accounts"]["conn-heir"]["limits"]
                .as_object()
                .unwrap()
                .is_empty(),
            "an inheriting account shows nothing of its own"
        );
        assert_eq!(view["provider_defaults"]["openai"]["rpm"], 60);
        assert!(view["provider_defaults"]["openai"].get("windows").is_none());
        assert_eq!(view["windows"]["openai"]["rpm"], "rolling");
    }

    #[test]
    fn a_put_document_reaches_the_file_and_the_tracker() {
        let dir = tempfile::tempdir().unwrap();
        let limits = doc_from(
            r#"{
                "provider_defaults": {
                    "openai": { "rpm": 60, "rpw": 3 },
                    "anthropic": { "rps": 2 }
                },
                "windows": {
                    "openai": { "rpw": { "fixed": { "anchorMinute": 540, "anchorWeekday": 1 } } }
                },
                "accounts": { "conn-1": { "provider": "openai", "limits": { "rpm": 600 } } },
                "queue_wait_ms": 250
            }"#,
        )
        .unwrap();
        limits.save(dir.path()).unwrap();
        let tracker = QuotaTracker::load(dir.path());
        assert_eq!(tracker.limits(), limits);
        assert_eq!(tracker.limits().queue_wait_ms, 250);
        assert_eq!(
            tracker.limits().provider_defaults["openai"].windows.rpw,
            WindowMode::Fixed {
                anchor_minute: 540,
                anchor_weekday: Some(1)
            }
        );
        assert_eq!(tracker.limits().accounts["conn-1"].rpm, Some(600));
    }

    #[test]
    fn pools_and_units_parse_from_the_document() {
        let limits = doc_from(
            r#"{
                "provider_defaults": {
                    "cloudflare": {"tpd": 10000, "unit": "neurons", "units_per_1k_tokens": 0.02}
                },
                "pools": [{
                    "id": "cf-shared",
                    "name": "Cloudflare shared",
                    "members": ["conn-a", {"provider": "cloudflare", "connectionId": "conn-b"}],
                    "unit": "neurons",
                    "unitsPer1kTokens": 0.02,
                    "limits": {"tpd": 10000, "rpm": 60}
                }]
            }"#,
        )
        .unwrap();
        let provider = &limits.provider_defaults["cloudflare"];
        assert_eq!(provider.unit, QuotaUnit::Neurons);
        assert_eq!(provider.units_per_1k_tokens, Some(0.02));
        assert_eq!(limits.pools.len(), 1);
        let pool = &limits.pools[0];
        assert_eq!(pool.members.len(), 2);
        assert_eq!(pool.members[0].connection_id, "conn-a");
        assert_eq!(pool.members[1].provider.as_deref(), Some("cloudflare"));
        assert_eq!(pool.limits.unit, QuotaUnit::Neurons);
        assert_eq!(pool.limits.tpd, Some(10000));
        // The view echoes pools + units back in the same shape.
        let view = document_view(&limits, &BTreeMap::new());
        assert_eq!(view["pools"][0]["id"], "cf-shared");
        assert_eq!(view["pools"][0]["unit"], "neurons");
        assert_eq!(view["pools"][0]["limits"]["tpd"], 10000);
        assert_eq!(
            view["units"],
            json!(["tokens", "requests", "neurons", "usd"])
        );
        // Explicit empty pools clears; absent pools is distinguishable.
        let cleared = doc_from(r#"{"pools": []}"#).unwrap();
        assert!(cleared.pools.is_empty());
    }

    #[test]
    fn bad_units_and_pools_are_refused() {
        for (doc, needle) in [
            (
                r#"{"provider_defaults": {"x": {"tpd": 5, "unit": "bananas"}}}"#,
                "unknown unit",
            ),
            (
                r#"{"provider_defaults": {"x": {"tpd": 5, "unit": "usd"}}}"#,
                "requires units_per_1k_tokens",
            ),
            (
                r#"{"pools": [{"id": "p", "members": [], "limits": {"rpm": 1}}]}"#,
                "at least one member",
            ),
            (
                r#"{"pools": [{"id": "p", "members": ["a"], "limits": {"rpm": 1}}, {"id": "p", "members": ["b"], "limits": {"rpm": 1}}]}"#,
                "duplicate pool id",
            ),
            (
                r#"{"pools": [{"id": "bad id", "members": ["a"], "limits": {"rpm": 1}}]}"#,
                "may only contain",
            ),
        ] {
            let error = doc_from(doc).unwrap_err();
            assert!(error.contains(needle), "{error} should contain {needle}");
        }
    }

    #[test]
    fn usage_rows_carry_the_live_verdict_and_only_configured_counters() {
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        limits.provider_defaults.insert("openai".to_string(), set);
        let tracker = QuotaTracker::new(limits);
        let now = 1_750_000_000_000;

        let mut index = BTreeMap::new();
        index.insert(
            "conn-1".to_string(),
            ("openai".to_string(), "one".to_string()),
        );
        tracker.acquire("openai", "conn-1", now);

        let rows = usage_rows(
            &tracker,
            &crate::router::ratelimit::SmartRateLimiter::new(None),
            &index,
            &BTreeMap::new(),
            now,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["requests"]["m"], 1);
        assert!(
            rows[0]["requests"]["h"].is_null(),
            "rph untracked is null, not fake zero"
        );
        assert!(rows[0]["tokens"]["m"].is_null());
        assert_eq!(rows[0]["verdict"], "exhausted:rpm");
        assert_eq!(rows[0]["windows"][0]["name"], "rpm");
        assert_eq!(rows[0]["windows"][0]["used"], 1.0);
        assert_eq!(rows[0]["windows"][0]["remaining"], 0.0);
        assert!(rows[0]["retry_after_ms"].as_u64().unwrap() > 0);
    }

    #[test]
    fn usage_rows_surface_floor_only_observed_windows() {
        let tracker = QuotaTracker::new(QuotaLimits::default());
        let limiter = crate::router::ratelimit::SmartRateLimiter::new(None);
        let now = 1_750_000_000_000u64;
        for i in 0..5 {
            limiter.record_success("openai", "m", "conn-1", 10, None, now + i);
        }
        let mut index = BTreeMap::new();
        index.insert(
            "conn-1".to_string(),
            ("openai".to_string(), "one".to_string()),
        );
        let rows = usage_rows(&tracker, &limiter, &index, &BTreeMap::new(), now + 10);
        let windows = rows[0]["windows"].as_array().unwrap();
        let rpm = windows
            .iter()
            .find(|w| w["name"] == "rpm")
            .expect("floor window reaches UI");
        assert!(rpm["limitLower"].as_u64().unwrap() >= 5, "{rpm}");
        assert!(
            rpm["limit"].is_null() && rpm["limitUpper"].is_null(),
            "{rpm}"
        );
        assert!(
            rpm["remaining"].is_null() && rpm["remainingPercent"].is_null(),
            "{rpm}"
        );
        assert_eq!(rpm["learned"], false, "{rpm}");
        assert_eq!(rpm["source"], "observed", "{rpm}");
        assert_eq!(rpm["kind"], "per minute", "{rpm}");
        assert_eq!(rows[0]["quotaStatus"], "observed", "{}", rows[0]);
    }

    async fn body_json(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn provider_selection_override_persists_clears_and_rejects_unknown_modes() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        // Unauthenticated is refused before anything else.
        let (status, _) = body_json(
            provider_selection_get(
                State(state.clone()),
                HeaderMap::new(),
                axum::extract::Path("anthropic".to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Management gate: dashboard session (fresh data dir = the
        // documented default password, same as the HTTP suites).
        let token = state.auth.login("CHANGEME").expect("default login");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );

        // Inherit by default: mode null, effective = global (smart).
        let (status, body) = body_json(
            provider_selection_get(
                State(state.clone()),
                headers.clone(),
                axum::extract::Path("anthropic".to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["provider_id"], "anthropic");
        assert_eq!(body["mode"], Value::Null);
        assert_eq!(body["effective_mode"], "smart");
        assert_eq!(body["global_mode"], "smart");

        // Unknown mode: 400, nothing stored.
        let (status, _) = body_json(
            provider_selection_put(
                State(state.clone()),
                headers.clone(),
                axum::extract::Path("anthropic".to_string()),
                axum::body::Bytes::from(r#"{"mode":"chaos"}"#),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Missing mode field is not a silent clear.
        let (status, _) = body_json(
            provider_selection_put(
                State(state.clone()),
                headers.clone(),
                axum::extract::Path("anthropic".to_string()),
                axum::body::Bytes::from(r#"{}"#),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(state
            .selection_config
            .read()
            .unwrap()
            .provider_modes
            .is_empty());

        // Set the override: live config and the settings document both
        // carry it (the document is what backup/restart read).
        let (status, body) = body_json(
            provider_selection_put(
                State(state.clone()),
                headers.clone(),
                axum::extract::Path("anthropic".to_string()),
                axum::body::Bytes::from(r#"{"mode":"round-robin"}"#),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["mode"], "round-robin");
        assert_eq!(body["effective_mode"], "round-robin");
        assert_eq!(body["global_mode"], "smart");
        assert_eq!(
            state.selection_config.read().unwrap().mode_for("anthropic"),
            crate::router::selection::SelectionMode::RoundRobin
        );
        let on_disk = crate::server::settings_store::SettingsStore::new(dir.path()).load();
        assert_eq!(
            on_disk.selection.provider_modes.get("anthropic"),
            Some(&crate::router::selection::SelectionMode::RoundRobin)
        );
        // A fresh state over the same data dir (restart) keeps it.
        let restarted = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        assert_eq!(
            restarted
                .selection_config
                .read()
                .unwrap()
                .mode_for("anthropic"),
            crate::router::selection::SelectionMode::RoundRobin
        );

        // null clears back to inherit, live and on disk.
        let (status, body) = body_json(
            provider_selection_put(
                State(state.clone()),
                headers,
                axum::extract::Path("anthropic".to_string()),
                axum::body::Bytes::from(r#"{"mode":null}"#),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["mode"], Value::Null);
        assert_eq!(body["effective_mode"], "smart");
        assert!(
            crate::server::settings_store::SettingsStore::new(dir.path())
                .load()
                .selection
                .provider_modes
                .is_empty()
        );
    }

    #[test]
    fn block9_provider_selection_put_rechecks_proof_and_merges_onto_restored() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Eli BLOCK9 sibling: provider_selection_put writes the
        // settings document, so it crosses the same choke as
        // settings PATCH/POST — proof captured before auth,
        // rechecked inside the writer gate, load-merge-write
        // held inside it. A session evicted during the gate
        // wait refuses and writes nothing; a still-current
        // session merges onto the restored document instead of
        // overwriting it with a stale read-modify-write.
        fn queued_put(state: &Arc<AppState>, token: &str, inside: impl FnOnce()) -> u16 {
            let gate = crate::server::backup::restore_writer_gate();
            let (tx, rx) = std::sync::mpsc::channel();
            let queued_state = state.clone();
            let queued_token = token.to_string();
            let queued = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let status = runtime.block_on(async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {queued_token}").parse().unwrap(),
                    );
                    provider_selection_put(
                        State(queued_state),
                        headers,
                        axum::extract::Path("anthropic".to_string()),
                        axum::body::Bytes::from(r#"{"mode":"round-robin"}"#),
                    )
                    .await
                    .status()
                    .as_u16()
                });
                let _ = tx.send(status);
            });
            assert!(
                rx.recv_timeout(std::time::Duration::from_millis(500))
                    .is_err(),
                "provider selection writer must wait out the gated section"
            );
            inside();
            drop(gate);
            let status = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
            queued.join().unwrap();
            status
        }

        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state.auth.login("CHANGEME").unwrap();
        let evicted = token.clone();
        let status = queued_put(&state, &token, || {
            state.auth.logout(&evicted).unwrap();
        });
        assert_eq!(status, 401, "evicted session proof refused");
        assert!(
            crate::server::settings_store::SettingsStore::new(dir.path())
                .load()
                .selection
                .provider_modes
                .is_empty(),
            "queued put wrote nothing"
        );

        let token = state.auth.login("CHANGEME").unwrap();
        let status = queued_put(&state, &token, || {
            // The restore's document write, inside the gate.
            let mut restored = crate::server::settings::Settings::default();
            restored.ui.log_page_size = 99;
            crate::server::settings_store::SettingsStore::new(dir.path())
                .replace(restored)
                .unwrap();
        });
        assert_eq!(status, 200, "still-current session put lands");
        let saved = crate::server::settings_store::SettingsStore::new(dir.path()).load();
        assert_eq!(
            saved.selection.provider_modes.get("anthropic"),
            Some(&crate::router::selection::SelectionMode::RoundRobin),
            "override applied"
        );
        assert_eq!(
            saved.ui.log_page_size, 99,
            "restored field survived the queued merge"
        );
    }
}
