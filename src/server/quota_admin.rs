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
//!   window plus the verdict [`QuotaTracker::check`] gives right now.
//! * `POST /v1/quota/reset` — zero recorded counters (operator escape hatch).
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

use crate::router::quota::{LimitSet, LimitWindows, QuotaLimits, QuotaTracker, Verdict, WindowMode};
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
        .route("/v1/quota/usage", get(usage_get))
        .route("/v1/quota/learned", get(learned_get))
        .route("/v1/quota/selection", get(selection_get))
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
        "queue_wait_ms": limits.queue_wait_ms,
    })
}

/// One account's usage in each window, plus the live verdict.
fn usage_rows(
    tracker: &QuotaTracker,
    index: &BTreeMap<String, (String, String)>,
    now: u64,
) -> Vec<Value> {
    let mut rows = Vec::with_capacity(index.len());
    for (connection_id, (provider, name)) in index {
        // `used` resolves the same budget `check` does: the account's override
        // when present, else the provider default, else "not tracked". A limit
        // that is not configured has no counter, so it reports 0 rather than
        // inventing traffic the tracker never recorded.
        let used = |limit: &'static str| {
            tracker
                .used(provider, connection_id, limit, now)
                .unwrap_or(0)
        };
        let (verdict, retry_after_ms) = match tracker.check(provider, connection_id, now) {
            Verdict::Allowed => ("allowed".to_string(), 0),
            Verdict::Exhausted {
                limit,
                retry_after_ms,
            } => (format!("exhausted:{limit}"), retry_after_ms),
            Verdict::Busy { retry_after_ms } => ("busy".to_string(), retry_after_ms),
        };
        rows.push(json!({
            "provider": provider,
            "connection_id": connection_id,
            "name": name,
            "requests": {
                "s": used("rps"), "m": used("rpm"), "h": used("rph"),
                "d": used("rpd"), "w": used("rpw"), "month": used("rp_month"),
            },
            "tokens": {
                "s": used("tps"), "m": used("tpm"), "h": used("tph"),
                "d": used("tpd"), "w": used("tpw"), "month": used("tp_month"),
            },
            "verdict": verdict,
            "retry_after_ms": retry_after_ms,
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
    let windows: LimitWindows = serde_json::from_value(raw.clone())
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
                    other => {
                        return Err(format!(
                            "{label}: {field} must be a number, got {other}"
                        ))
                    }
                };
                set_field(&mut set, field, amount);
            }
        }
        Some(other) => return Err(format!("{label}: limits must be an object, got {other}")),
    }
    let nested = raw.and_then(|value| value.get("windows"));
    set.windows = parse_windows(windows.or(nested), label)?;
    Ok(set)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LimitsDoc {
    #[serde(alias = "provider_defaults")]
    provider_defaults: BTreeMap<String, Value>,
    windows: BTreeMap<String, Value>,
    accounts: BTreeMap<String, AccountDoc>,
    #[serde(alias = "queue_wait_ms")]
    queue_wait_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AccountDoc {
    provider: Option<String>,
    #[allow(dead_code)] // echoed for readability; the roster is authoritative
    name: Option<String>,
    limits: Option<Value>,
    windows: Option<Value>,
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
        let set = parse_limit_set(
            account.limits.as_ref(),
            account.windows.as_ref(),
            &label,
        )?;
        out.accounts.insert(connection_id.to_string(), set);
    }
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
    let limits = match build_document(doc) {
        Ok(limits) => limits,
        Err(message) => return crate::errors::ApiError::new(400, message).into(),
    };
    if let Err(error) = limits.save(&state.config.data_dir) {
        return crate::errors::ApiError::new(
            500,
            format!("could not write {}: {error}", crate::router::quota::FILE_NAME),
        )
        .into();
    }
    state.quota.set_limits(limits.clone());
    state.audit(
        "quota.limits",
        format!(
            "providers={} accounts={}",
            limits.provider_defaults.len(),
            limits.accounts.len()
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
    let rows = usage_rows(&state.quota, &index, now);
    (
        StatusCode::OK,
        Json(json!({
            "accounts": rows,
            "generated_ms": now,
            "queue_wait_ms": state.quota.limits().queue_wait_ms,
        })),
    )
        .into_response()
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
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let connection_id = text("connection_id").or_else(|| text("connectionId"));
    let explicit_provider = text("provider");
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
    let cleared = state
        .quota
        .reset(provider.as_deref(), connection_id.as_deref());
    state.ratelimit.reset(
        provider.as_deref(),
        connection_id.as_deref(),
        crate::router::quota::now_ms(),
    );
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
        map.insert(
            "generatedMs".into(),
            json!(crate::router::quota::now_ms()),
        );
    }
    (StatusCode::OK, Json(snapshot)).into_response()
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
        crate::upstream_quota::refresh_all(&state).await;
    }
    let now = crate::usage_probe::now_ms();
    let readings: Vec<Value> = crate::upstream_quota::snapshot_all()
        .iter()
        .map(|r| upstream_view(r, now))
        .collect();
    let fetchers: Vec<Value> = crate::upstream_quota::fetchers()
        .iter()
        .map(|f| json!({"id": f.id, "unit": f.unit, "requiredPermissions": f.required_permissions}))
        .collect();
    (
        StatusCode::OK,
        Json(json!({"generatedMs": now, "fetchers": fetchers, "readings": readings})),
    )
        .into_response()
}

/// `POST /v1/quota/upstream/refresh` — fetch now, return the same
/// payload as the GET.
pub async fn upstream_refresh(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    crate::upstream_quota::refresh_all(&state).await;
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
    match crate::upstream_quota::snapshot_all()
        .into_iter()
        .find(|r| r.connection_id == connection_id)
    {
        Some(reading) => (StatusCode::OK, Json(upstream_view(&reading, now))).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "no upstream quota reading for this connection (unsupported provider, no credential, or not fetched yet)"})),
        )
            .into_response(),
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
        let error = doc_from(
            r#"{ "provider_defaults": { "openai": { "rpm": -1 } } }"#,
        )
        .unwrap_err();
        assert!(error.contains("non-negative integer"), "{error}");
        let error = doc_from(r#"{ "provider_defaults": { "openai": { "rpm": 1.5 } } }"#)
            .unwrap_err();
        assert!(error.contains("non-negative integer"), "{error}");
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "rpm": "60" } } }"#).unwrap_err();
        assert!(error.contains("must be a number"), "{error}");
        let error =
            doc_from(r#"{ "provider_defaults": { "openai": { "notALimit": 1 } } }"#).unwrap_err();
        assert!(error.contains("unknown limit"), "{error}");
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
        assert!(limits.accounts.contains_key("conn-blank"), "blank override is a real config");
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
        limits.provider_defaults.insert("openai".to_string(), provider);
        let mut override_set = LimitSet::default();
        override_set.tpm = Some(1_000);
        limits.accounts.insert("conn-own".to_string(), override_set);

        let mut index = BTreeMap::new();
        index.insert("conn-own".to_string(), ("openai".to_string(), "own".to_string()));
        index.insert("conn-heir".to_string(), ("openai".to_string(), "heir".to_string()));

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
    fn usage_rows_carry_the_live_verdict_and_only_configured_counters() {
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(1);
        limits.provider_defaults.insert("openai".to_string(), set);
        let tracker = QuotaTracker::new(limits);
        let now = 1_750_000_000_000;

        let mut index = BTreeMap::new();
        index.insert("conn-1".to_string(), ("openai".to_string(), "one".to_string()));
        tracker.acquire("openai", "conn-1", now);

        let rows = usage_rows(&tracker, &index, now);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["requests"]["m"], 1);
        assert_eq!(rows[0]["requests"]["h"], 0, "rph is not configured");
        assert_eq!(rows[0]["tokens"]["m"], 0);
        assert_eq!(rows[0]["verdict"], "exhausted:rpm");
        assert!(rows[0]["retry_after_ms"].as_u64().unwrap() > 0);
    }
}

