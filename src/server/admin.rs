//! Dashboard/management endpoints: login/logout, API-key CRUD,
//! provider-connection CRUD + connection test (parity: original dashboard
//! auth + `/api/keys` + `/api/providers` management).

use crate::server::providers_admin::{
    mask_key, BatchVisibilityError, BatchVisibilitySelector, ProviderConnection,
};
use crate::state::AppState;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::sync::Arc;

/// Serialises a management gate decision with the write it judges,
/// and with every write that can change the internal-connection set
/// the decision reads (connection/proxy store mutations take it at
/// the store layer). Without it an admin routing change judged
/// public could land after an operator creates an internal
/// connection and silently reroute it, and a stale admin no-op
/// could land after an operator tightening and undo it. Reentrant
/// per thread: handlers hold it across read+gate+apply while the
/// store mutations inside re-acquire it as a no-op. Never hold it
/// across an `.await` or a network probe; lock order is settings
/// write lock, then this, then store locks.
pub(crate) struct GateApplyGuard {
    _inner: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for GateApplyGuard {
    fn drop(&mut self) {
        GATE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

thread_local! {
    static GATE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn gate_apply_lock() -> GateApplyGuard {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let depth = GATE_DEPTH.with(|d| d.get());
    GATE_DEPTH.with(|d| d.set(depth + 1));
    let inner = if depth == 0 {
        Some(
            LOCK.get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    } else {
        None
    };
    GateApplyGuard { _inner: inner }
}

/// Judge a model spec by the identity routing uses: the `[1m]` /
/// `:1m` / `:-1m` context suffix and a trailing `=weight` are not
/// part of the name, in either order, repeated. An alias or combo
/// named `llama-local[1m]` claims the `llama-local` request, so the
/// gate must see `llama-local`.
pub(crate) fn normalize_model_spec(spec: &str) -> String {
    let mut current = spec.trim().to_string();
    loop {
        let weighted = current
            .rsplit_once('=')
            .filter(|(_, suffix)| suffix.trim().parse::<f64>().is_ok())
            .map(|(head, _)| head.trim().to_string());
        let next = match weighted {
            Some(head) => head,
            None => crate::model::strip_context_window_suffix(&current).0,
        };
        if next == current {
            return current;
        }
        current = next;
    }
}

/// Every spelling routing can judge a spec by. The combo router
/// resolves aliases on the exact raw string, `parse_model` resolves
/// after stripping the context suffix, combo member expansion
/// strips any `=suffix` (numeric or not) for combo/auto reference,
/// and the gate's own identity strips suffix+numeric weight. An
/// alias keyed `b[1m]` or `b=2` is invisible to a gate that only
/// looks up the normalized spelling, so alias/combo/declared-model
/// lookups run over all of these. Combo members do not actually
/// alias-resolve, so this over-approximates there — accepted
/// sabotage prevention, safe direction.
pub(crate) fn spec_spellings(spec: &str) -> Vec<String> {
    let raw = spec.trim().to_string();
    let mut out: Vec<String> = Vec::new();
    let mut push = |v: String| {
        let v = v.trim().to_string();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    };
    push(raw.clone());
    if let Some(bare) = raw.strip_prefix("combo/") {
        push(bare.to_string());
    }
    push(crate::model::strip_context_window_suffix(&raw).0);
    if let Some((head, _)) = raw.rsplit_once('=') {
        if !head.trim().is_empty() {
            push(head.to_string());
            push(crate::model::strip_context_window_suffix(head).0);
        }
    }
    push(normalize_model_spec(&raw));
    let bare = spec_bare(&raw);
    push(bare.clone());
    push(normalize_model_spec(&bare));
    out
}

// ── auth ────────────────────────────────────────────────────────────────

/// `; Secure` when the request reached us over HTTPS through a trusted
/// proxy. Login and logout must agree on this: a clearing cookie without
/// `Secure` cannot delete the `Secure` cookie login set (and forcing
/// `Secure` on a plain-HTTP LAN origin would make the browser drop the
/// clearing cookie instead). Direct traffic is plain HTTP, so the
/// forwarded proto is only believed from a trusted proxy peer.
fn secure_cookie_suffix(
    state: &AppState,
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
) -> &'static str {
    if crate::server::auth::forwarded_proto(remote, headers, &state.config.trusted_proxies)
        .as_deref()
        == Some("https")
    {
        "; Secure"
    } else {
        ""
    }
}

/// `POST /v1/auth/login` {password} → session in an HttpOnly cookie only.
/// The token never appears in the JSON body, so dashboard JS (and anything
/// that can read a response body) cannot lift it into storage.
pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    // Strict DTO first: junk bodies (null/[]/123/missing/oversized) are
    // 400s and never feed the lockout counter.
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => {
            return crate::errors::ApiError::new(400, crate::plain_json_error(&e)).into()
        }
    };
    let Some(object) = body.as_object() else {
        return crate::errors::ApiError::new(400, "login body must be a JSON object").into();
    };
    if object.keys().any(|k| k != "password") {
        return crate::errors::ApiError::new(400, "unknown field in login body").into();
    }
    let Some(password) = object.get("password").and_then(|p| p.as_str()) else {
        return crate::errors::ApiError::new(400, "password must be a string").into();
    };
    if password.is_empty() || password.chars().count() > 1024 {
        return crate::errors::ApiError::new(400, "password must be 1..=1024 chars").into();
    }
    let password = password.to_string();
    let client = crate::server::auth::login_identity(remote, &headers, &state.config.trusted_proxies);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let direct_loopback =
        crate::server::auth::effectively_loopback(remote, &headers);
    // Check-and-count atomically, before verification: a parallel
    // burst must not overshoot the lockout threshold while PBKDF2
    // verifications are in flight. Settled exactly once below.
    if let Err(retry_after) = state.auth.reserve_login_attempt(client, now, direct_loopback) {
        // Name the wait in the body too: dashboard/clients that
        // ignore `Retry-After` otherwise retry blindly.
        let mut resp: axum::response::Response = crate::errors::ApiError::new(
            429,
            format!(
                "too many failed login attempts; try again in {retry_after} seconds"
            ),
        )
        .into();
        resp.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_str(&retry_after.to_string())
                .unwrap_or(axum::http::HeaderValue::from_static("60")),
        );
        return resp;
    }
    if state.auth.is_redacted_placeholder_password() {
        state.auth.release_login_attempt(client, direct_loopback);
        return crate::errors::ApiError::new(
            503,
            "dashboard password is a redacted-backup placeholder; login is locked until `omniroute reset-password` or OMNIROUTE_ADMIN_PASSWORD is set",
        )
        .into();
    }
    if let Some(load_error) = state.auth.load_error() {
        state.auth.release_login_attempt(client, direct_loopback);
        return crate::errors::ApiError::new(503, load_error.to_string()).into();
    }
    // CHANGEME restricted: loopback only, proxy-aware (a same-host
    // reverse proxy must not make remote users "loopback").
    if password == crate::server::security::CHANGEME
        && state.auth.is_default_password()
        && !crate::server::auth::effectively_loopback(remote, &headers)
    {
        state.auth.release_login_attempt(client, direct_loopback);
        state.audit("auth.login", "default password refused from non-loopback", false);
        return crate::errors::ApiError::new(
            403,
            "default password login is loopback-only: set OMNIROUTE_ADMIN_PASSWORD or run `omniroute reset-password`, then log in",
        )
        .into();
    }
    let Some(verify_guard) = state.auth.try_begin_verify_guard() else {
        state.auth.release_login_attempt(client, direct_loopback);
        let mut resp: axum::response::Response =
            crate::errors::ApiError::new(429, "too many concurrent login attempts").into();
        resp.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        return resp;
    };
    let verified = state.auth.login_result(&password);
    drop(verify_guard);
    let verified = match verified {
        Ok(v) => v,
        Err(e) => {
            // Correct password, unpersistable session: not a failed
            // login, so refund the reservation instead of counting
            // it toward lockout.
            state.auth.release_login_attempt(client, direct_loopback);
            state.audit("auth.login", "session persist failed", false);
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    match verified {
        Some(token) => {
            state.auth.record_successful_login_identity(client, direct_loopback);
            let secure = secure_cookie_suffix(&state, remote, &headers);
            let cookie = format!(
                "omniroute_session={token}; HttpOnly; Path=/; Max-Age=604800; SameSite=Strict{secure}"
            );
            state.audit_as("operator-session", "auth.login", "password accepted", true);
            (
                axum::http::StatusCode::OK,
                [
                    (axum::http::header::SET_COOKIE, cookie),
                    (
                        axum::http::header::CONTENT_TYPE,
                        "application/json".to_string(),
                    ),
                    (
                        axum::http::header::CACHE_CONTROL,
                        "no-store".to_string(),
                    ),
                ],
                json!({"ok": true, "expires_in_days": 7}).to_string(),
            )
                .into_response()
        }
        None => {
            // The reservation stands as the counted failure.
            state.audit("auth.login", "invalid password", false);
            crate::errors::ApiError::new(401, "invalid password").into()
        }
    }
}

/// `POST /v1/auth/logout` — revoke the presented session (and expire the
/// session cookie so a stale cookie cannot resurrect the login).
pub async fn logout(
    State(state): State<Arc<AppState>>,
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut logout_error = None;
    // No token presented (e.g. retry after a failed logout already
    // expired the cookie) still flushes the snapshot, so the retry
    // can prove revocation durable instead of a false clean 200.
    let logout_result = match crate::server::auth::session_token(&headers) {
        Some(t) => state.auth.logout(&t),
        None => state.auth.flush_sessions(),
    };
    {
        match logout_result {
            Ok(()) => state.audit("auth.logout", "session revoked", true),
            Err(e) => {
                // Revoked in memory, but a restart could resurrect
                // it from the stale file: say so instead of
                // reporting a clean logout. The cookie still
                // expires below.
                state.audit("auth.logout", "session revocation not durable", false);
                logout_error = Some(e);
            }
        }
    }
    // Mirror login's cookie attributes (incl. `Secure` behind an HTTPS
    // proxy) or the browser keeps the session cookie login set.
    let secure = secure_cookie_suffix(&state, remote, &headers);
    if let Some(e) = logout_error {
        let mut resp: axum::response::Response = crate::errors::ApiError::new(500, e).into();
        resp.headers_mut().insert(
            axum::http::header::SET_COOKIE,
            axum::http::HeaderValue::from_str(&format!(
                "omniroute_session=; HttpOnly; Path=/; Max-Age=0; SameSite=Strict{secure}"
            ))
            .unwrap_or(axum::http::HeaderValue::from_static(
                "omniroute_session=; HttpOnly; Path=/; Max-Age=0; SameSite=Strict",
            )),
        );
        return resp;
    }
    (
        axum::http::StatusCode::OK,
        [
            (
                axum::http::header::SET_COOKIE,
                format!(
                    "omniroute_session=; HttpOnly; Path=/; Max-Age=0; SameSite=Strict{secure}"
                ),
            ),
            (
                axum::http::header::CONTENT_TYPE,
                "application/json".to_string(),
            ),
            (
                axum::http::header::CACHE_CONTROL,
                "no-store".to_string(),
            ),
        ],
        json!({"ok": true}).to_string(),
    )
        .into_response()
}

/// `POST /v1/auth/change-password` {current_password, new_password}
/// Requires an operator session (the same tier as backup export/restore):
/// an admin API key or the master key must not rotate the password, or its
/// holder could log in as the operator and walk through the backup gate
/// that deliberately excludes API keys. The unconfigured local-dev default
/// (no keys, login disabled) stays open like every management surface.
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> axum::response::Response {
    // Capture the record generation before ANY proof check
    // (session, default-password state, current password): the
    // change rechecks it under lock, so a proof captured before
    // an operator-recovery rotation cannot re-rotate afterwards.
    let generation = state.auth.record_generation();
    // An explicit API-key Bearer decides alone: it cannot rotate the
    // password by riding a valid session cookie.
    let session = if crate::server::auth::ambiguous_credentials(&headers)
        || crate::server::auth::explicit_api_key_bearer(&headers)
    {
        None
    } else {
        crate::server::auth::session_token(&headers)
            .filter(|t| state.auth.session_valid(t))
    };
    let open_dev = crate::server::auth::open_dev_default(&state);
    if session.is_none() && !open_dev {
        return crate::errors::ApiError::new(
            403,
            "password change requires an operator session: log in via /v1/auth/login (API keys are not accepted)",
        )
        .into();
    }
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return crate::errors::ApiError::new(400, "invalid JSON body").into();
    };
    let Some(object) = body.as_object() else {
        return crate::errors::ApiError::new(400, "body must be a JSON object").into();
    };
    if object
        .keys()
        .any(|k| k != "current_password" && k != "new_password")
    {
        return crate::errors::ApiError::new(400, "unknown field in change-password body").into();
    }
    for field in ["current_password", "new_password"] {
        if let Some(v) = object.get(field) {
            if !v.is_string() {
                return crate::errors::ApiError::new(400, format!("{field} must be a string"))
                    .into();
            }
        }
    }
    let new_password = body
        .get("new_password")
        .and_then(|p| p.as_str())
        .unwrap_or("");
    if new_password.chars().count() < 8 || new_password.chars().count() > 1024 {
        return crate::errors::ApiError::new(400, "new password must be 8..=1024 chars").into();
    }
    let current = body
        .get("current_password")
        .and_then(|p| p.as_str())
        .unwrap_or("");
    // An untouched default password may be replaced without re-verification (the
    // forced-change flow). Any real password must be proved first — otherwise a
    // stale literal "CHANGEME" would let a hijacked session rotate the password.
    let needs_verify = !state.auth.is_default_password();
    let now = crate::server::security::now_ms();
    if needs_verify {
        if let Some(wait) = state.auth.reconfirm_retry_after(now) {
            let mut resp: axum::response::Response = crate::errors::ApiError::new(
                429,
                format!(
                    "too many failed password confirmations; try again in {wait} seconds"
                ),
            )
            .into();
            resp.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_str(&wait.to_string())
                    .unwrap_or(axum::http::HeaderValue::from_static("60")),
            );
            return resp;
        }
    }
    // One gated composite (Eli BLOCK7 minor): password change,
    // vault force-lock, and admin-key revocation must not let a
    // restore interleave — ungated, a restore landing between
    // the change and the revocation had its restored admin
    // keys revoked by a rotation that predated them, and a
    // stale vault unlock could land after the change but
    // before the force-lock. Each step reenters the gate.
    let _writer_gate = crate::server::backup::restore_writer_gate();
    // Open-dev sibling (Eli BLOCK8): a session proof is
    // rechecked with the generation inside change_password,
    // but the no-session open-dev proof was only checked
    // before the gate wait. A restore/first-key creation that
    // closed the unconfigured default while this change queued
    // must not let it rotate the now-configured password.
    if session.is_none() && !crate::server::auth::open_dev_default(&state) {
        state.audit(
            "auth.change_password",
            "stale open-dev proof refused; password unchanged",
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "the unconfigured local-dev default no longer applies; log in and retry",
        )
        .into();
    }
    // One shared-cap slot covers every PBKDF2 run below: verifying the
    // current password AND hashing the new one cost the same 600k
    // iterations. Releasing the slot between them (or never taking it
    // on the default-password path) let a hijacked session fan out
    // unbounded concurrent hashes past the cap login/reconfirm obey.
    // Saturation is not a verdict: no failed guess is recorded for a
    // password that was never checked. The slot is taken after the
    // writer gate so a change queued behind a restore does not hold
    // login/reconfirm capacity while it waits.
    let Some(verify_guard) = state.auth.try_begin_verify_guard() else {
        let mut resp: axum::response::Response =
            crate::errors::ApiError::new(429, "too many concurrent verifications").into();
        resp.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("1"),
        );
        return resp;
    };
    if needs_verify && !state.auth.verify(current) {
        drop(verify_guard);
        state.auth.record_failed_reconfirm(now);
        return crate::errors::ApiError::new(401, "current_password does not match").into();
    }
    if needs_verify {
        state.auth.record_successful_reconfirm();
    }
    let change = state
        .auth
        .change_password(new_password, session.as_deref(), generation);
    drop(verify_guard);
    let sessions_degraded = match change {
        Ok(degraded) => degraded,
        Err(crate::server::security::ChangePasswordError::Stale) => {
            state.audit(
                "auth.change_password",
                "stale session/password proof refused; password unchanged",
                false,
            );
            return crate::errors::ApiError::new(
                401,
                "session or current password is no longer current; log in again and retry",
            )
            .into();
        }
        Err(crate::server::security::ChangePasswordError::Persist(e)) => {
            state.audit(
                "auth.change_password",
                "persist failed; password unchanged",
                false,
            );
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    state.secret_redaction.lock_vault_forced();
    // Password rotation is the compromise response: admin API keys
    // minted under the old password must not survive it. A persist
    // failure there is partial success, reported as such — the
    // password did change, so a 500 inviting retry with the old
    // password would be a lie.
    let (revoked_admin, revoke_error) = match state.api_keys.revoke_admin_keys() {
        Ok(n) => (n, None),
        Err(e) => (0, Some(e)),
    };
    drop(_writer_gate);
    let partial = sessions_degraded || revoke_error.is_some();
    state.audit(
        "auth.change_password",
        format!(
            "admin password rotated; vault locked; {revoked_admin} admin API key(s) revoked{}{}",
            if sessions_degraded {
                "; session persistence degraded (keeper may not survive restart)"
            } else {
                ""
            },
            revoke_error
                .as_ref()
                .map(|e| format!("; admin-key revocation failed: {e}"))
                .unwrap_or_default()
        ),
        !partial,
    );
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "ok": true,
            "using_default_password": false,
            "message": match (state.config.admin_password.is_some(), partial) {
                (true, true) => "password updated with warnings (see audit log), and OMNIROUTE_ADMIN_PASSWORD is set and will re-pin the password on restart",
                (true, false) => "password updated, but OMNIROUTE_ADMIN_PASSWORD is set and will re-pin the password on restart",
                (false, true) => "password updated with warnings (see audit log)",
                (false, false) => "password updated",
            },
        })),
    )
        .into_response()
}

/// `GET /v1/auth/me` — session state for dashboard boot.
pub async fn me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    let authed = crate::server::auth::management_allowed(&state, &headers).is_ok();
    let method = if crate::server::auth::session_token(&headers)
        .map(|t| state.auth.session_valid(&t))
        .unwrap_or(false)
    {
        "session"
    } else if state.config.api_key.is_some() {
        "api-key"
    } else {
        "open"
    };
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "authenticated": authed,
            "method": method,
            "login_required": !authed,
            "using_default_password": authed && state.auth.is_default_password(),
            "redacted_placeholder_password": state.auth.is_redacted_placeholder_password(),
            "password_env_pinned": authed && state.config.admin_password.is_some(),
        })),
    )
        .into_response()
}

// ── API keys ────────────────────────────────────────────────────────────

fn key_json(k: &crate::server::security::ApiKeyEntry, key_display: &str) -> Value {
    json!({
        "id": k.id, "name": k.name, "key": key_display, "role": k.role,
        "modelAccessMode": k.model_access_mode, "allowedModels": k.allowed_models,
        "allowedCombos": k.allowed_combos, "allowedProviders": k.allowed_providers,
        "noLog": k.no_log,
        "allowUsageCommand": k.allow_usage_command,
        "usageLimitEnabled": k.usage_limit_enabled,
        "dailyUsageLimitUsd": k.daily_usage_limit_usd,
        "weeklyUsageLimitUsd": k.weekly_usage_limit_usd,
        "chaosModeEnabled": k.chaos_mode_enabled,
        "enabled": k.enabled,
        "active": k.is_active_at(crate::server::security::now_ms()),
        "expired": k.is_expired_at(crate::server::security::now_ms()),
        "created_at_ms": k.created_at_ms,
        "last_used_at_ms": k.last_used_at_ms, "total_requests": k.total_requests,
        "type": k.key_type, "expiresAtMs": k.expires_at_ms, "cost_usd": k.cost_usd,
        "dailySpentUsd": k.spend_view(crate::server::security::now_ms()).0,
        "weeklySpentUsd": k.spend_view(crate::server::security::now_ms()).1,
        "unpricedRequests": k.unpriced_requests,
        "unpricedBlocked": k.unpriced_blocked(),
        // Stored for parity but not implemented: enabling either is a 400,
        // never a silent no-op toggle.
        "chaosModeSupported": false, "allowUsageCommandSupported": false,
        "status": crate::server::security::ApiKeyStore::status_of(k, crate::server::security::now_ms()),
    })
}


/// Optional server-side pagination + search for list endpoints:
/// `?limit=&offset=&q=`. Absent parameters keep the legacy
/// whole-list response the dashboard expects; when present, the
/// payload is bounded and carries `total`/`offset`/`limit` so a
/// client with hundreds of keys/accounts need not pull (or render)
/// the entire roster to show one page. `limit` is clamped to
/// 1..=1000; malformed values are a 400, never a silent full list.
struct PageParams {
    limit: Option<usize>,
    offset: usize,
    query: String,
}

fn page_params(uri: &axum::http::Uri) -> Result<PageParams, crate::errors::ApiError> {
    let q = crate::server::dashboard::Query::from_uri(uri);
    let parse_usize = |name: &str| -> Result<Option<usize>, crate::errors::ApiError> {
        match q.get(name) {
            None => Ok(None),
            Some(raw) => raw.trim().parse::<usize>().map(Some).map_err(|_| {
                crate::errors::ApiError::new(
                    400,
                    format!("{name} must be a non-negative integer"),
                )
            }),
        }
    };
    Ok(PageParams {
        limit: parse_usize("limit")?.map(|limit| limit.clamp(1, 1000)),
        offset: parse_usize("offset")?.unwrap_or(0),
        query: q.get("q").unwrap_or_default().trim().to_ascii_lowercase(),
    })
}

impl PageParams {
    fn matches(&self, fields: &[&str]) -> bool {
        self.query.is_empty()
            || fields
                .iter()
                .any(|field| field.to_ascii_lowercase().contains(&self.query))
    }
}

/// `GET /v1/api-keys` — list (keys masked).
pub async fn api_keys_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let page = match page_params(&uri) {
        Ok(page) => page,
        Err(e) => return e.into(),
    };
    let all = state.api_keys.list();
    let filtered: Vec<_> = all
        .iter()
        .filter(|k| page.matches(&[&k.id, &k.name, &k.role]))
        .collect();
    let total = filtered.len();
    let keys: Vec<Value> = filtered
        .into_iter()
        .skip(page.offset)
        .take(page.limit.unwrap_or(usize::MAX))
        .map(|k| key_json(k, &mask_key(&k.key)))
        .collect();
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "api_keys": keys,
            "total": total,
            "offset": page.offset,
            "limit": page.limit,
        })),
    )
        .into_response()
}

/// Uniform body for every successful `PATCH /v1/api-keys/{id}`. A scoping
/// write passes the entry it just persisted; an enable-only write passes the
/// boolean it applied and leaves the scoping fields describing the stored key.
/// Parse an optional `expiresAtMs` field. Absent/null/0 = never expires;
/// anything that is not a non-negative integer is a 400, never a silent
/// clear (a malformed PATCH must not un-expire a key).
fn parse_expires_at_ms(body: &Value) -> Result<Option<u128>, crate::errors::ApiError> {
    match body.get("expiresAtMs").or_else(|| body.get("expires_at_ms")) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|ms| (ms > 0).then_some(ms as u128))
            .ok_or_else(|| {
                crate::errors::ApiError::new(
                    400,
                    "expiresAtMs must be a non-negative integer (epoch ms) or null",
                )
            }),
    }
}

fn patch_response(
    id: &str,
    entry: Option<&crate::server::security::ApiKeyEntry>,
    enabled: Option<bool>,
) -> Value {
    match entry {
        Some(e) => json!({
            "ok": true,
            "id": id,
            "enabled": e.enabled,
            "active": e.is_active_at(crate::server::security::now_ms()),
            "expired": e.is_expired_at(crate::server::security::now_ms()),
            "role": e.role,
            "type": e.key_type,
            "key": {
                "name": e.name,
                "expiresAtMs": e.expires_at_ms,
                "modelAccessMode": e.model_access_mode,
                "allowedModels": e.allowed_models,
                "allowedCombos": e.allowed_combos,
                "allowedProviders": e.allowed_providers,
            },
        }),
        None => json!({
            "ok": true,
            "id": id,
            "enabled": enabled,
        }),
    }
}

fn requested_mode_is_not_restricted(body: &Value) -> bool {
    body.get("modelAccessMode")
        .or_else(|| body.get("model_access_mode"))
        .and_then(|v| v.as_str())
        != Some("restricted")
}

/// Validate a raw `allowedProviders` list: bare provider ids only
/// (a trailing `/*` is tolerated and normalized away), at most 256
/// entries of at most 128 chars. A `provider/model` entry here would
/// never match a provider and would silently deny everything, so it
/// is a 400 naming the entry instead.
#[allow(clippy::result_large_err)]
fn validate_allowed_providers(list: &[String]) -> Result<(), crate::errors::ApiError> {
    if list.len() > 256 {
        return Err(crate::errors::ApiError::new(
            400,
            "allowedProviders accepts at most 256 providers",
        ));
    }
    for entry in list {
        let id = entry.trim();
        let bare = id.strip_suffix("/*").unwrap_or(id);
        if bare.is_empty()
            || bare.chars().count() > 128
            || bare.contains('/')
            || bare.chars().any(char::is_whitespace)
        {
            return Err(crate::errors::ApiError::new(
                400,
                format!(
                    "allowedProviders entry '{entry}' is not a bare provider id (expected e.g. \"openai\", not \"openai/model\")"
                ),
            ));
        }
    }
    Ok(())
}

/// `POST /v1/api-keys` {name?, role?} — full secret shown once.
pub async fn api_keys_create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    // Proof captured before authorization (Eli BLOCK8): the
    // writer below waits on the restore gate inside `mutate`, so
    // the proof is rechecked inside that gate before minting.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    // Unknown fields are 400s: a typo'd `expires_at_ms`/`daily_limit`
    // must not silently mint a never-expiring unbudgeted key. Both
    // camelCase and snake_case spellings of every field are accepted.
    const KNOWN: &[&str] = &[
        "name", "role", "type", "enabled",
        "modelAccessMode", "model_access_mode",
        "allowedModels", "allowed_models", "allowedCombos", "allowed_combos",
        "allowedProviders", "allowed_providers",
        "noLog", "no_log", "allowUsageCommand", "allow_usage_command",
        "usageLimitEnabled", "usage_limit_enabled",
        "dailyUsageLimitUsd", "daily_usage_limit_usd",
        "weeklyUsageLimitUsd", "weekly_usage_limit_usd",
        "chaosModeEnabled", "chaos_mode_enabled",
        "expiresAtMs", "expires_at_ms",
    ];
    if let Some(object) = body.as_object() {
        for key in object.keys() {
            if !KNOWN.contains(&key.as_str()) {
                return crate::errors::ApiError::new(
                    400,
                    format!("unknown field '{key}' in api-key create body"),
                )
                .into();
            }
        }
    }
    for field in [
        "enabled", "noLog", "no_log", "allowUsageCommand", "allow_usage_command",
        "usageLimitEnabled", "usage_limit_enabled", "chaosModeEnabled",
        "chaos_mode_enabled",
    ] {
        if let Some(v) = body.get(field) {
            if !v.is_boolean() {
                return crate::errors::ApiError::new(400, format!("{field} must be a boolean"))
                    .into();
            }
        }
    }
    // Present-but-wrong-typed fields are 400s, never silent defaults: a
    // numeric modelAccessMode used to create an unrestricted key, a string
    // allowedModels a restricted key with an empty allow list.
    for field in ["name", "role", "modelAccessMode", "model_access_mode"] {
        if let Some(v) = body.get(field) {
            if !v.is_string() {
                return crate::errors::ApiError::new(400, format!("{field} must be a string"))
                    .into();
            }
        }
    }
    for field in [
        "allowedModels", "allowed_models", "allowedCombos", "allowed_combos",
        "allowedProviders", "allowed_providers",
    ] {
        if let Some(v) = body.get(field) {
            if !v.is_array() {
                return crate::errors::ApiError::new(
                    400,
                    format!("{field} must be an array of strings"),
                )
                .into();
            }
        }
    }
    let name = body
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("default");
    let role = body
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("default");
    if role != "admin" && role != "default" {
        return crate::errors::ApiError::new(400, "role must be \"admin\" or \"default\"").into();
    }
    if let Err(e) =
        crate::server::auth::require_not_admin_key(&state, &headers, "creating an API key")
    {
        return e.into();
    }
    if let Some(t) = body.get("type") {
        let valid = matches!(t.as_str(), Some("admin" | "standard" | "restricted"));
        let consistent = match t.as_str() {
            Some("admin") => role == "admin",
            Some("standard") => role != "admin" && requested_mode_is_not_restricted(&body),
            Some("restricted") => role != "admin",
            _ => false,
        };
        if !valid || !consistent {
            return crate::errors::ApiError::new(
                400,
                "type must agree with role/modelAccessMode (admin|standard|restricted)",
            )
            .into();
        }
    }
    if let Err(e) = crate::validate_stored_name("name", name, 200) {
        return crate::errors::ApiError::new(400, e).into();
    }
    // Same scoping rules as PATCH: an unknown mode or a malformed list must be
    // rejected here rather than silently create a key that behaves as "all".
    let requested_mode = body
        .get("modelAccessMode")
        .or_else(|| body.get("model_access_mode"))
        .and_then(|x| x.as_str());
    if let Some(mode) = requested_mode {
        if mode != "all" && mode != "restricted" {
            return crate::errors::ApiError::new(
                400,
                "modelAccessMode must be \"all\" or \"restricted\"",
            )
            .into();
        }
    }
    // An admin role bypasses the allow list, so `role: "admin"` together with
    // `restricted` would store a scope that never takes effect.
    if role == "admin" && requested_mode == Some("restricted") {
        return crate::errors::ApiError::new(
            400,
            "an admin key cannot be model-restricted (admins bypass the allow list)",
        )
        .into();
    }
    // Both spellings are accepted on create: the dashboard historically posts
    // camelCase, while PATCH (and the documented shape) uses snake_case.
    let scoping_arr = |camel: &str, snake: &str| -> Option<&Vec<Value>> {
        body.get(camel)
            .or_else(|| body.get(snake))
            .and_then(|x| x.as_array())
    };
    for (camel, snake) in [
        ("allowedModels", "allowed_models"),
        ("allowedCombos", "allowed_combos"),
        ("allowedProviders", "allowed_providers"),
    ] {
        if let Some(arr) = scoping_arr(camel, snake) {
            if arr.len() > 1024
                || arr.iter().any(|v| {
                    v.as_str().is_some_and(|s| {
                        s.chars().count() > 200 || s.chars().any(|c| c.is_control())
                    })
                })
            {
                return crate::errors::ApiError::new(
                    400,
                    format!("{snake} accepts at most 1024 entries of 200 characters"),
                )
                .into();
            }
            if arr.iter().any(|v| v.as_str().is_none()) {
                return crate::errors::ApiError::new(
                    400,
                    format!("{snake} must be an array of strings"),
                )
                .into();
            }
        }
    }
    let clean_list = |arr: Option<&Vec<Value>>| -> Vec<String> {
        let mut out: Vec<String> = arr
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str())
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out.dedup();
        out
    };
    let allowed_models = clean_list(scoping_arr("allowedModels", "allowed_models"));
    let allowed_combos = clean_list(scoping_arr("allowedCombos", "allowed_combos"));
    // Provider access is independent of modelAccessMode (empty = all
    // providers; non-empty = deny-by-default), so unlike the model
    // lists it needs no "restricted" mode and is enforced for admin
    // keys too.
    let allowed_providers = clean_list(scoping_arr("allowedProviders", "allowed_providers"));
    if let Err(e) = validate_allowed_providers(&allowed_providers) {
        return e.into();
    }
    // An allow list next to mode "all" is inactive scope the operator
    // believes is enforced. Reject it; restricted is the enforcing mode.
    if requested_mode != Some("restricted")
        && (!allowed_models.is_empty() || !allowed_combos.is_empty())
    {
        return crate::errors::ApiError::new(
            400,
            "allowedModels/allowedCombos require modelAccessMode \"restricted\"",
        )
        .into();
    }
    let expires_at_ms = match parse_expires_at_ms(&body) {
        Ok(v) => v,
        Err(e) => return e.into(),
    };
    if expires_at_ms.is_some_and(|at| at <= crate::server::security::now_ms()) {
        return crate::errors::ApiError::new(
            400,
            "expiresAtMs is in the past; the key would be born expired",
        )
        .into();
    }
    for field in [
        "dailyUsageLimitUsd", "daily_usage_limit_usd",
        "weeklyUsageLimitUsd", "weekly_usage_limit_usd",
    ] {
        if let Some(v) = body.get(field) {
            if !v.is_null() && v.as_f64().is_none_or(|n| !n.is_finite() || n < 0.0) {
                return crate::errors::ApiError::new(
                    400,
                    format!("{field} must be a non-negative USD amount or null"),
                )
                .into();
            }
        }
    }
    for field in [
        "chaosModeEnabled", "chaos_mode_enabled",
        "allowUsageCommand", "allow_usage_command",
    ] {
        if body.get(field).and_then(|x| x.as_bool()) == Some(true) {
            return crate::errors::ApiError::new(
                400,
                format!("{field} is not implemented in this gateway; refusing to store a toggle that does nothing"),
            )
            .into();
        }
    }
    let bool_field = |camel: &str, snake: &str| {
        body.get(camel)
            .or_else(|| body.get(snake))
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
    };
    let usd_field = |camel: &str, snake: &str| {
        body.get(camel)
            .or_else(|| body.get(snake))
            .and_then(|x| x.as_f64())
    };
    // Gate + proof recheck (Eli BLOCK8), held across the mint
    // and the enabled=false follow-up write: a session evicted
    // or an open-dev default closed by a restore/rotation that
    // landed while this create queued must not mint a key on
    // the restored state. (Admin proofs never reach here:
    // require_not_admin_key above refused them.)
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "api_key.create",
            "stale credential proof refused; no key created",
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "credential is no longer current; log in again and retry",
        )
        .into();
    };
    let entry = match state.api_keys.try_create_scoped(
        name,
        role,
        requested_mode,
        allowed_models,
        allowed_combos,
        allowed_providers,
        bool_field("noLog", "no_log"),
        bool_field("allowUsageCommand", "allow_usage_command"),
        bool_field("usageLimitEnabled", "usage_limit_enabled"),
        usd_field("dailyUsageLimitUsd", "daily_usage_limit_usd"),
        usd_field("weeklyUsageLimitUsd", "weekly_usage_limit_usd"),
        bool_field("chaosModeEnabled", "chaos_mode_enabled"),
        expires_at_ms,
    ) {
        Ok(entry) => entry,
        Err(e) => {
            state.audit("api_key.create", format!("name={name} persist failed"), false);
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    let entry = if body.get("enabled").and_then(|x| x.as_bool()) == Some(false) {
        match state.api_keys.set_enabled(&entry.id, false) {
            Ok(_) => state.api_keys.reveal(&entry.id).unwrap_or(entry),
            Err(e) => return crate::errors::ApiError::new(500, e).into(),
        }
    } else {
        entry
    };
    drop(writer_gate);
    state.audit(
        "api_key.create",
        format!(
            "name={name} role={role} mode={:?} models={:?} combos={:?} providers={:?}",
            requested_mode.unwrap_or("all"),
            entry.allowed_models,
            entry.allowed_combos,
            entry.allowed_providers
        ),
        true,
    );
    (
        axum::http::StatusCode::CREATED,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({ "api_key": key_json(&entry, &entry.key) })),
    )
        .into_response()
}

/// `PATCH /v1/api-keys/{id}` {enabled}.
pub async fn api_keys_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    // Proof captured before authorization (Eli BLOCK8); see
    // api_keys_create.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let mut body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    const KNOWN_PATCH: &[&str] = &[
        "enabled", "name", "type", "role",
        "modelAccessMode", "model_access_mode",
        "allowedModels", "allowed_models", "allowedCombos", "allowed_combos",
        "allowedProviders", "allowed_providers",
        "noLog", "no_log", "allowUsageCommand", "allow_usage_command",
        "usageLimitEnabled", "usage_limit_enabled",
        "dailyUsageLimitUsd", "daily_usage_limit_usd",
        "weeklyUsageLimitUsd", "weekly_usage_limit_usd",
        "chaosModeEnabled", "chaos_mode_enabled",
        "expiresAtMs", "expires_at_ms",
    ];
    if let Some(object) = body.as_object() {
        for key in object.keys() {
            if !KNOWN_PATCH.contains(&key.as_str()) {
                return crate::errors::ApiError::new(
                    400,
                    format!("unknown field '{key}' in api-key patch body"),
                )
                .into();
            }
        }
    }
    // Accept the camelCase spellings create accepts; silently ignoring
    // them reported a scoping change that never happened.
    for (camel, snake) in [
        ("modelAccessMode", "model_access_mode"),
        ("allowedModels", "allowed_models"),
        ("allowedCombos", "allowed_combos"),
        ("allowedProviders", "allowed_providers"),
    ] {
        if body.get(snake).is_none() {
            if let Some(v) = body.get(camel).cloned() {
                body[snake] = v;
            }
        }
    }
    // Present-but-wrong-typed fields are 400s (see create): each of these
    // used to be silently ignored under a 200.
    if let Some(v) = body.get("enabled") {
        if !v.is_boolean() {
            return crate::errors::ApiError::new(400, "enabled must be a boolean").into();
        }
    }
    if let Some(v) = body.get("name") {
        match v.as_str() {
            Some(n) if !n.trim().is_empty() => {
                if let Err(e) = crate::validate_stored_name("name", n, 200) {
                    return crate::errors::ApiError::new(400, e).into();
                }
            }
            _ => {
                return crate::errors::ApiError::new(
                    400,
                    "name must be a non-empty string (max 200)",
                )
                .into()
            }
        }
    }
    if let Some(v) = body.get("type") {
        match v.as_str() {
            Some("admin" | "standard" | "restricted") => {}
            _ => {
                return crate::errors::ApiError::new(
                    400,
                    "type must be \"admin\", \"standard\" or \"restricted\"",
                )
                .into()
            }
        }
    }
    // A scoping PATCH may omit `enabled` (the update_fields path leaves it
    // alone); a bare `{enabled}` PATCH keeps working. Everything is validated
    // *before* any write, so a rejected PATCH leaves no half-applied change
    // (an `enabled:false` surviving a failed scoping update would lock the key
    // out while the caller saw only a 400).
    for field in ["dailyUsageLimitUsd", "weeklyUsageLimitUsd"] {
        if let Some(v) = body.get(field) {
            if !v.is_null() && v.as_f64().is_none_or(|n| !n.is_finite() || n < 0.0) {
                return crate::errors::ApiError::new(
                    400,
                    format!("{field} must be a non-negative USD amount or null"),
                )
                .into();
            }
        }
    }
    for field in [
        "noLog", "no_log", "allowUsageCommand", "allow_usage_command",
        "usageLimitEnabled", "usage_limit_enabled",
        "chaosModeEnabled", "chaos_mode_enabled",
    ] {
        if let Some(v) = body.get(field) {
            if !v.is_boolean() {
                return crate::errors::ApiError::new(
                    400,
                    format!("{field} must be a boolean"),
                )
                .into();
            }
        }
    }
    for (camel, snake) in [
        ("noLog", "no_log"),
        ("allowUsageCommand", "allow_usage_command"),
        ("usageLimitEnabled", "usage_limit_enabled"),
        ("chaosModeEnabled", "chaos_mode_enabled"),
    ] {
        if let (Some(a), Some(b)) = (body.get(camel), body.get(snake)) {
            if a != b {
                return crate::errors::ApiError::new(
                    400,
                    format!("conflicting {camel}/{snake} values"),
                )
                .into();
            }
        }
    }
    for field in ["chaosModeEnabled", "chaos_mode_enabled", "allowUsageCommand", "allow_usage_command"] {
        if body.get(field).and_then(|x| x.as_bool()) == Some(true) {
            return crate::errors::ApiError::new(
                400,
                format!("{field} is not implemented in this gateway; refusing to store a toggle that does nothing"),
            )
            .into();
        }
    }
    if body.get("type").and_then(|v| v.as_str()) == Some("admin") {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "promoting an API key to admin",
        ) {
            return e.into();
        }
    }
    let has_scoping = body.get("model_access_mode").is_some()
        || body.get("allowed_models").is_some()
        || body.get("allowed_combos").is_some()
        || body.get("allowed_providers").is_some();
    // `type: "admin"` promotes the role, and an admin bypasses the allow list
    // entirely (see model_access_entry). Letting one PATCH carry both would let
    // a scoping edit silently turn into a privilege escalation, so the two are
    // separate writes.
    if has_scoping && body.get("type").is_some() {
        return crate::errors::ApiError::new(
            400,
            "`type` and model-scoping fields must be patched separately",
        )
        .into();
    }
    if has_scoping {
        if let Some(mode) = body.get("model_access_mode") {
            match mode.as_str() {
                Some("all" | "restricted") => {}
                _ => {
                    return crate::errors::ApiError::new(
                        400,
                        "model_access_mode must be \"all\" or \"restricted\"",
                    )
                    .into()
                }
            }
        }
        for field in ["allowed_models", "allowed_combos", "allowed_providers"] {
            if let Some(list) = body.get(field) {
                let valid = list.as_array().is_some_and(|items| {
                    items.len() <= 1024
                        && items.iter().all(|v| {
                            v.as_str().is_some_and(|s| {
                                s.chars().count() <= 200
                                    && !s.chars().any(|c| c.is_control())
                            })
                        })
                });
                if !valid {
                    return crate::errors::ApiError::new(
                        400,
                        format!("{field} must be an array of strings"),
                    )
                    .into();
                }
            }
        }
        if let Some(list) = body.get("allowed_providers").and_then(|v| v.as_array()) {
            let raw: Vec<String> = list
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect();
            if let Err(e) = validate_allowed_providers(&raw) {
                return e.into();
            }
        }
    }
    if let Err(e) = parse_expires_at_ms(&body) {
        return e.into();
    }
    // Gate + proof recheck (Eli BLOCK8), held across the
    // checked patch: a queued PATCH must not land after a
    // restore/rotation revoked the session or admin key that
    // authorized it. The admin classification comes from the
    // rechecked proof, never a bool captured before the gate
    // wait — a revoked admin key must not fall through to the
    // operator widening allowance, and a still-current admin
    // key keeps the tighten-only check below.
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "api_key.update",
            format!("id={id} stale credential proof refused; key unchanged"),
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "credential is no longer current; log in again and retry",
        )
        .into();
    };
    let admin_credential = proof.as_ref().is_some_and(|proof| proof.is_admin());
    // Check-and-apply atomically in the store: every stateful
    // gate below judges the exact entry the patch lands on.
    // Separate reveal-then-write let a stale admin no-op
    // (enabled:true on an enabled key) land after an operator
    // tightening and silently undo it.
    let body_for_check = body.clone();
    let checked = state.api_keys.update_fields_checked(&id, &body, |existing| {
        let body = &body_for_check;
        // Restricting an admin key stores scope that never takes
        // effect (admins bypass the allow list); create rejects
        // the pair, so does PATCH. Demote the type first.
        if body.get("model_access_mode").and_then(|v| v.as_str()) == Some("restricted")
            && existing.role == "admin"
        {
            return Err((
                400,
                "an admin key cannot be model-restricted (admins bypass the allow list)"
                    .to_string(),
            ));
        }
        // Promoting a restricted key to admin would leave the
        // same inert scope behind; clear it first, separately.
        if body.get("type").and_then(|v| v.as_str()) == Some("admin")
            && existing.model_access_mode == "restricted"
        {
            return Err((
                400,
                "clear the model restriction before promoting this key to admin"
                    .to_string(),
            ));
        }
        if admin_credential {
            let existing = Some(existing);
            // Renaming is an identity change (audit/requester
            // attribution follows the name): an admin key must not
            // rename any key, operator's included — same ownership
            // split as reveal/rotate/delete.
            let widens = body
                .get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|name| {
                    existing.as_ref().is_none_or(|e| e.name != name)
                })
                || body.get("enabled").and_then(|v| v.as_bool()) == Some(true)
                && existing.as_ref().is_some_and(|e| !e.enabled)
                || body.get("model_access_mode").and_then(|v| v.as_str()) == Some("all")
                    && existing
                        .as_ref()
                        .is_some_and(|e| e.model_access_mode != "all")
                || body.get("type").is_some()
                || body.get("role").is_some()
                || body.get("expiresAtMs").is_some()
                || body.get("expires_at_ms").is_some()
                || body.get("dailyUsageLimitUsd").is_some()
                || body.get("daily_usage_limit_usd").is_some()
                || body.get("weeklyUsageLimitUsd").is_some()
                || body.get("weekly_usage_limit_usd").is_some()
                || (body.get("usageLimitEnabled").and_then(|v| v.as_bool()) == Some(false)
                    || body.get("usage_limit_enabled").and_then(|v| v.as_bool())
                        == Some(false))
                    && existing.as_ref().is_some_and(|e| e.usage_limit_enabled)
                || (body.get("noLog").and_then(|v| v.as_bool()) == Some(true)
                    || body.get("no_log").and_then(|v| v.as_bool()) == Some(true))
                    && existing.as_ref().is_some_and(|e| !e.no_log)
                || body
                    .get("allowed_providers")
                    .and_then(|v| v.as_array())
                    .is_some_and(|list| {
                        match existing.as_ref() {
                            None => true,
                            Some(existing) if existing.allowed_providers.is_empty() => false,
                            Some(existing) => {
                                list.is_empty()
                                    || list.iter().any(|v| {
                                        v.as_str().is_none_or(|name| {
                                            !existing.allowed_providers.iter().any(|c| {
                                                crate::server::security::canonical_provider_id(c)
                                                    == crate::server::security::canonical_provider_id(
                                                        name,
                                                    )
                                            })
                                        })
                                    })
                            }
                        }
                    })
                || ["allowed_models", "allowed_combos"].iter().any(|field| {
                    let Some(list) = body.get(field).and_then(|v| v.as_array()) else {
                        return false;
                    };
                    let Some(existing) = existing.as_ref() else {
                        return true;
                    };
                    let current = if *field == "allowed_models" {
                        &existing.allowed_models
                    } else {
                        &existing.allowed_combos
                    };
                    existing.model_access_mode != "restricted"
                        || list.iter().any(|v| {
                            v.as_str().is_none_or(|name| !current.iter().any(|c| c == name))
                        })
                });
            if widens {
                return Err((
                    403,
                    "widening an API key requires an operator session or the master key: admin API keys are scoped management automation, not the operator"
                        .to_string(),
                ));
            }
        }
        Ok(())
    });
    let updated = match checked {
        Ok(Some(Ok(entry))) => Some(entry),
        Ok(Some(Err((status, message)))) => {
            return crate::errors::ApiError::new(status, message).into();
        }
        Ok(None) => {
            return crate::errors::ApiError::new(404, format!("api key '{id}' not found"))
                .into();
        }
        Err(e) => {
            state.audit("api_key.update", format!("id={id} persist failed"), false);
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    drop(writer_gate);
    if let Some(enabled) = body.get("enabled").and_then(|x| x.as_bool()) {
        state.audit("api_key.toggle", format!("id={id} enabled={enabled}"), true);
    }
    state.audit(
        if has_scoping { "api_key.scope" } else { "api_key.update" },
        format!(
            "id={id} name={:?} type={:?} expires_at_ms={:?} mode={:?} models={:?} combos={:?} providers={:?}",
            updated.as_ref().map(|e| e.name.clone()).unwrap_or_default(),
            updated.as_ref().map(|e| e.key_type.clone()).unwrap_or_default(),
            updated.as_ref().and_then(|e| e.expires_at_ms),
            updated
                .as_ref()
                .map(|e| e.model_access_mode.clone())
                .unwrap_or_default(),
            updated
                .as_ref()
                .map(|e| e.allowed_models.clone())
                .unwrap_or_default(),
            updated
                .as_ref()
                .map(|e| e.allowed_combos.clone())
                .unwrap_or_default(),
            updated
                .as_ref()
                .map(|e| e.allowed_providers.clone())
                .unwrap_or_default(),
        ),
        updated.is_some(),
    );
    match updated {
        Some(entry) => (
            axum::http::StatusCode::OK,
            axum::Json(patch_response(&id, Some(&entry), None)),
        )
            .into_response(),
        None => crate::errors::ApiError::new(404, format!("api key '{id}' not found")).into(),
    }
}

/// `DELETE /v1/api-keys/{id}` — revoke.
pub async fn api_keys_revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    // Proof captured before authorization (Eli BLOCK8); see
    // api_keys_create.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if let Err(e) =
        crate::server::auth::require_not_admin_key(&state, &headers, "revoking an API key")
    {
        return e.into();
    }
    // Gate + proof recheck (Eli BLOCK8): a queued revoke must
    // not delete a restored key after the authorizing session
    // was evicted by the restore/rotation it waited out.
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "api_key.revoke",
            format!("id={id} stale credential proof refused; key unchanged"),
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "credential is no longer current; log in again and retry",
        )
        .into();
    };
    let revoked = match state.api_keys.revoke(&id) {
        Ok(revoked) => revoked,
        Err(e) => {
            state.audit("api_key.revoke", format!("id={id} persist failed"), false);
            return crate::errors::ApiError::new(500, e).into();
        }
    };
    drop(writer_gate);
    if revoked {
        state.audit("api_key.revoke", format!("id={id}"), true);
        (
            axum::http::StatusCode::OK,
            axum::Json(json!({"ok": true, "id": id})),
        )
            .into_response()
    } else {
        crate::errors::ApiError::new(404, format!("api key '{id}' not found")).into()
    }
}

// ── provider connections ────────────────────────────────────────────────

fn conn_json(c: &ProviderConnection) -> Value {
    conn_json_reveal(c, false)
}

fn conn_json_reveal(c: &ProviderConnection, reveal_key: bool) -> Value {
    json!({
        "id": c.id, "provider": c.provider, "name": c.name,
        "api_key": match c.api_key.as_ref() {
            Some(k) if reveal_key => Value::String(k.clone()),
            Some(k) => Value::String(mask_key(k)),
            None => Value::Null,
        },
        "apiKeyFull": reveal_key && c.api_key.as_ref().is_some_and(|k| !k.trim().is_empty()),
        "credentialConfigured": c.api_key.as_ref().is_some_and(|k| !k.trim().is_empty())
            || c.oauth.access_token.as_ref().is_some_and(|t| !t.trim().is_empty())
            || c.oauth.refresh_token.as_ref().is_some_and(|t| !t.trim().is_empty()),
        "baseUrl": c.base_url, "allowInternal": c.allow_internal_effective(),
        "allowInternalInferred": c.allow_internal_inferred,
        "allowInternalTokenUrl": c.allow_internal_token_url, "apiType": c.api_type,
        "customKind": c.effective_custom_kind().map(|k| k.as_str()),
        // Optional custom chat path (`psd.chatPath` parity). Echoed as
        // configured; sanitization (leading `/`, no traversal/NUL) happens
        // when the compatible-family entry registers, so an invalid value
        // simply falls back to the derived default path.
        "chatPath": c.chat_path,
        // Optional per-connection egress; hand-edited in the store file. The
        // URL may carry user:pass, so the view is masked exactly like an api
        // key: mode + masked host:port, never the credentials. The store keeps
        // the full URL and the update endpoint still accepts it.
        "proxyUrl": match c.proxy_url.as_deref() {
            Some(url) => Value::String(crate::upstream::egress::mask_proxy_url(url)),
            None => Value::Null,
        },
        "searchProvider": c.search_provider,
        // OAuth status only: token presence + expiry + the non-secret
        // routing metadata. Token values and client secrets (inside
        // providerSpecificData) are never echoed.
        "oauth": {
            "hasAccessToken": c.oauth.access_token.as_ref().is_some_and(|t| !t.trim().is_empty()),
            "hasRefreshToken": c.oauth.refresh_token.as_ref().is_some_and(|t| !t.trim().is_empty()),
            "expiresAt": c.oauth.expires_at,
            "tokenUrl": c.oauth.token_url(),
            "clientId": c.oauth.metadata_str_any(&["clientId", "client_id"]),
        },
        "models": c.model_list, "enabled": c.enabled,
        // Operator priority within the provider (1 = preferred), or null
        // when the operator never reordered this provider's accounts.
        "priority": c.priority,
        // Designated free account for the OpenCode free lane (see
        // ProviderConnection::free_lane_account).
        "freeLaneAccount": c.free_lane_account,
        "syncedModels": c.synced_models, "syncedAtMs": c.synced_at_ms,
        "modelMetadata": c.model_metadata,
        "hiddenModels": c.hidden_models,
        "created_at_ms": c.created_at_ms,
    })
}

/// Newest request-ring outcome per connection, as `(message, ts_ms)` for
/// connections whose latest served request failed. Ring rows name the
/// account by display name, so a name shared by two connections of one
/// provider is ambiguous and gets no attribution rather than a wrong one.
/// Snapshot order is newest first; first sighting per account wins.
fn last_errors_by_connection(
    conns: &[ProviderConnection],
    newest_first: &[crate::state::RequestLogEntry],
) -> std::collections::HashMap<String, (String, u128)> {
    let mut by_name: std::collections::HashMap<(&str, &str), Option<&str>> =
        std::collections::HashMap::new();
    for c in conns {
        by_name
            .entry((c.provider.as_str(), c.name.as_str()))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(c.id.as_str()));
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: std::collections::HashMap<String, (String, u128)> =
        std::collections::HashMap::new();
    for e in newest_first {
        let (Some(provider), Some(account)) = (e.provider.as_deref(), e.account.as_deref())
        else {
            continue;
        };
        let Some(Some(id)) = by_name.get(&(provider, account)) else {
            continue;
        };
        if !seen.insert((*id).to_string()) {
            continue;
        }
        if e.status >= 400 {
            let model = e.routed_model.as_deref().unwrap_or(&e.model);
            out.insert(
                (*id).to_string(),
                (format!("HTTP {} · {}", e.status, model), e.ts_ms),
            );
        }
    }
    out
}

/// `GET /v1/provider-connections` — list (api keys masked unless the
/// operator enabled full-key display and this is an operator session).
pub async fn provider_connections_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let page = match page_params(&uri) {
        Ok(page) => page,
        Err(e) => return e.into(),
    };
    // Borrow under the read lock and serialise one connection at a
    // time on a blocking thread. The old path cloned every
    // connection (synced model lists included, ~10k strings at
    // Pedro scale) and built a whole-response Value tree per
    // request; 16 concurrent polls were a visible slice of peak
    // RSS. conn_json masks keys/proxy URLs and echoes OAuth status
    // only, so borrowing unmasked rows leaks nothing.
    let reveal_key = crate::server::settings::show_full_api_keys(&state, &headers);
    let st = state.clone();
    let body = tokio::task::spawn_blocking(move || {
        let ring = st.request_log_snapshot(500);
        st.provider_connections.with_connections(|listed| {
            // The dashboard renders c.last_error (error badge, tile
            // status, home attention) but nothing ever sent it, so a
            // failing account looked healthy. Derive it from the
            // request ring: the newest entry for the account
            // decides — an error surfaces, a later success clears it.
            let errors = last_errors_by_connection(listed, &ring);
            let filtered: Vec<_> = listed
                .iter()
                .filter(|c| page.matches(&[&c.id, &c.provider, &c.name]))
                .collect();
            let total = filtered.len();
            let mut out = Vec::with_capacity(64 * 1024);
            out.extend_from_slice(b"{\"connections\":[");
            for (i, c) in filtered
                .into_iter()
                .skip(page.offset)
                .take(page.limit.unwrap_or(usize::MAX))
                .enumerate()
            {
                if i > 0 {
                    out.push(b',');
                }
                let mut v = conn_json_reveal(c, reveal_key);
                if let Some((msg, at_ms)) = errors.get(&c.id) {
                    v["last_error"] = json!(msg);
                    v["last_error_at_ms"] = json!(at_ms);
                }
                // Standing terminal verdict from real dispatch
                // (cleared by a success or a credential edit).
                // `auth_rejected` is the honest name for what the UI
                // once wanted to call "banned": a 401/403 proves
                // rejection, not a ban. `credits_exhausted` is only
                // the literal 402 verdict, never a local quota window.
                let verdict = st
                    .circuits
                    .account_verdict(&format!("{}#{}", c.provider, c.id));
                v["auth_rejected"] = json!(
                    verdict == Some(crate::router::circuit::AccountVerdict::AuthRejected)
                );
                v["credits_exhausted"] = json!(
                    verdict == Some(crate::router::circuit::AccountVerdict::CreditsExhausted)
                );
                // Last manual test outcome, so a failed test turns the
                // account status red/yellow instead of staying green
                // "Connected" for non-auth failures.
                if let Some((ok, detail, at_ms)) = st
                    .circuits
                    .last_probe(&format!("{}#{}", c.provider, c.id))
                {
                    v["last_probe_ok"] = json!(ok);
                    v["last_probe_error"] = json!(if ok { String::new() } else { detail });
                    v["last_probe_at_ms"] = json!(at_ms);
                }
                let _ = serde_json::to_writer(&mut out, &v);
            }
            out.extend_from_slice(
                format!(
                    "],\"total\":{total},\"offset\":{},\"limit\":{}}}",
                    page.offset,
                    page.limit
                        .map(|limit| limit.to_string())
                        .unwrap_or_else(|| "null".to_string())
                )
                .as_bytes(),
            );
            out
        })
    })
    .await
    .unwrap_or_else(|_| b"{\"connections\":[]}".to_vec());
    (
        axum::http::StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "application/json"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

/// Refresh a just-created or just-edited connection without waiting for the
/// background cadence. A dashboard connection starts with an empty model list,
/// so the operator would otherwise see no models until the next TTL round.
pub(crate) fn spawn_connection_sync(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    conn: ProviderConnection,
) -> bool {
    // The immediate sync dials the connection's credentials and
    // rewrites its synced roster: the same operator-tier surface as
    // manual sync-models. Gate here, at the one spawn point, so a
    // write that is itself admin-allowed (import rename/no-op of a
    // designated or internal row) cannot convert into an admin dial.
    if internal_connection_probe_gate(state, headers, &conn).is_err() {
        return false;
    }
    // A literal internal base without the per-connection opt-in is
    // not dialled for any caller, operator included — the same
    // refusal manual sync-models returns, applied at spawn so a
    // create/edit/import cannot convert into a background dial.
    if literal_internal_base_dial_gate(state, &conn).is_err() {
        return false;
    }
    let admin_triggered = crate::server::auth::is_admin_key_credential(state, headers);
    // OMNIROUTE_PROVIDER_SYNC_AUTOUPDATE=false means no dialing without
    // being asked: the immediate create/edit sync honours it too, not
    // just the periodic background round. Manual sync-models remains.
    if !conn.enabled || !state.config.provider_sync_auto_update {
        return false;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let provider = conn.provider.clone();
        let id = conn.id.clone();
        match crate::provider_sync::sync_connection_once(&state, conn, admin_triggered).await {
            Ok(count) => tracing::info!(
                "provider sync: immediate sync for {provider} ({id}) synced {count} models"
            ),
            Err(e) => {
                tracing::warn!("provider sync: immediate sync for {provider} ({id}) failed: {e}")
            }
        }
    });
    true
}

/// Effective base: the connection's own, else config/registry default
/// (ollama/lmstudio defaults are loopback). The opt-in flag does not
/// change where traffic actually dials, so internal classification
/// must not depend on it: omitting `allowInternal` on an ollama
/// create stamped `Some(false)` yet sync/inference still dialled
/// 127.0.0.1:11434.
pub(crate) fn effective_base_url(
    state: &AppState,
    conn: &ProviderConnection,
) -> Option<String> {
    conn.base_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| state.base_url_for(&state.registry, &conn.provider))
}

/// Whether this connection's own effective endpoints are internal,
/// regardless of the allowInternal flags (see above). Covers base,
/// OAuth token URL, OAuth authorize URL, and the per-connection
/// proxy pin: a public base behind a loopback `proxy_url` dials
/// loopback on every probe/sync/OAuth exchange, so it sits inside
/// the same boundary as a loopback base. One classification for
/// every gate — mutation, arming, reroute, extras, probe — never a
/// narrower twin a sibling surface can slip past.
pub(crate) fn internal_opted_in(state: &AppState, conn: &ProviderConnection) -> bool {
    let internal = crate::server::providers_admin::url_host_is_internal;
    // Union of every base a dial path can pick: own, overlay
    // (inference/state resolver), config credentials/tuning/registry
    // (probe resolver). Overlay-public + config-internal classified
    // public while probes dialled internal with a sibling key.
    let dial_bases = [
        conn.base_url.clone(),
        state.base_url_for(&state.registry, &conn.provider),
        state.config.base_url_for(&state.registry, &conn.provider),
        state
            .registry
            .get(&conn.provider)
            .map(|e| e.base_url.clone()),
    ];
    dial_bases
        .iter()
        .any(|b| b.as_deref().is_some_and(internal))
        || state
            .account_pools
            .read()
            .map(|pools| {
                pools.get(&conn.provider).is_some_and(|accounts| {
                    accounts.iter().any(|a| {
                        (a.connection_id == conn.id || a.connection_id.is_empty())
                            && (a.base_url.as_deref().is_some_and(internal)
                                || a.proxy_url.as_deref().is_some_and(internal))
                    })
                })
            })
            .unwrap_or(true)
        || conn.oauth.token_url().is_some_and(internal)
        || conn
            .oauth
            .metadata_str_any(&["authorizeUrl", "authorize_url", "authorizationUrl"])
            .is_some_and(internal)
        || conn.proxy_url.as_deref().is_some_and(internal)
}

/// Whether the egress this connection's traffic would leave through
/// dials an internal endpoint: account pin, provider assignment, or
/// global chain (either hop, tunnel or relay), else the settings
/// egress fallback. An unresolvable plan fails closed (internal): a
/// dangling pin must not read as public. Mirrors `exit_for_egress`
/// precedence.
pub(crate) fn egress_is_internal(
    state: &AppState,
    provider: &str,
    connection_id: &str,
    required_proxy_url: Option<&str>,
) -> bool {
    let internal = crate::server::providers_admin::url_host_is_internal;
    match crate::upstream::egress::EgressPlan::resolve_parts_account(
        &state.proxies,
        provider,
        Some(connection_id),
        required_proxy_url,
    ) {
        Ok(plan) if !plan.is_direct() => plan.dial_urls().into_iter().any(internal),
        Ok(_) => {
            required_proxy_url.is_none()
                && state.proxies.proxies_enabled()
                && state.settings_group_live("proxy_defaults")
                && state
                    .settings()
                    .proxy_defaults
                    .egress_proxy_url
                    .as_deref()
                    .is_some_and(internal)
        }
        Err(_) => true,
    }
}

/// Whether dialing for this connection touches an internal endpoint
/// at all: its own endpoints or its effective egress.
pub(crate) fn connection_dial_is_internal(
    state: &AppState,
    conn: &ProviderConnection,
) -> bool {
    internal_opted_in(state, conn)
        || egress_is_internal(state, &conn.provider, &conn.id, conn.proxy_url.as_deref())
        || free_lane_dial_is_internal(state, &conn.provider)
}

/// The free-lane probe/chat dial can replace the base with the
/// configured lane URL and the egress with a configured pool exit:
/// an internal configured target puts free-lane providers inside
/// the boundary even when the connection itself is public.
pub(crate) fn free_lane_dial_is_internal(state: &AppState, provider: &str) -> bool {
    if !crate::opencode_free::is_free_lane_provider(provider) {
        return false;
    }
    let internal = crate::server::providers_admin::url_host_is_internal;
    crate::opencode_free::configured_chat_base(&state.config.opencode_free_url)
        .as_deref()
        .is_some_and(internal)
        || internal(&state.config.opencode_free_url)
        || state
            .config
            .opencode_free_proxy_pool
            .iter()
            .any(|url| internal(url))
}

/// Rerouting egress (provider/global/settings proxy assignment or
/// clearing) for a connection whose effective endpoint is internal
/// is operator/master tier: a public proxy in front of a loopback
/// provider leaks its traffic and can strangle or redirect it.
#[allow(clippy::result_large_err)]
pub(crate) fn internal_reroute_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: Option<&str>,
) -> Result<(), crate::errors::ApiError> {
    let affected = state
        .provider_connections
        .all_unmasked()
        .iter()
        .any(|conn| {
            provider.is_none_or(|p| conn.provider == p) && connection_dial_is_internal(state, conn)
        });
    if affected {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "rerouting egress for an internal provider connection",
        )?;
    }
    Ok(())
}


/// Routing-config mutations (combos, aliases, prefixes, selection,
/// quota, resilience) can reroute, re-arm or sabotage an internal
/// connection without touching the connection row itself, so the
/// connection-mutation gate never sees them. The narrow rule Eli
/// set: gate only when the change touches an internal-effective
/// connection/provider (before or after); public-only routing
/// config stays admin-automatable. Identity resolution must match
/// routing: provider id, catalogue/custom prefix, static alias,
/// legacy custom slug, model-alias chain, nested combo (managed or
/// config), account pin/subset, and bare model served by an
/// internal connection all count.
pub(crate) fn internal_connections(state: &AppState) -> Vec<ProviderConnection> {
    state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|conn| connection_dial_is_internal(state, conn))
        .collect()
}

/// Providers whose dial is internal with no dashboard row at all:
/// config credentials/tuning, credential overlay, config account
/// pool entries, or the configured free lane. Routing/quota/
/// resilience gates scanning dashboard rows only saw these as
/// public and let admin config reroute them.
pub(crate) fn config_internal_providers(state: &AppState) -> Vec<String> {
    let internal = crate::server::providers_admin::url_host_is_internal;
    let mut out: Vec<String> = Vec::new();
    let mut consider = |provider: &str, bases: &[Option<&str>]| {
        if out.iter().any(|p| p == provider) {
            return;
        }
        let resolver_internal = state
            .base_url_for(&state.registry, provider)
            .as_deref()
            .is_some_and(internal)
            || state
                .config
                .base_url_for(&state.registry, provider)
                .as_deref()
                .is_some_and(internal);
        if resolver_internal
            || bases.iter().any(|b| b.is_some_and(internal))
            || egress_is_internal(state, provider, "", None)
        {
            out.push(provider.to_string());
        }
    };
    for (provider, c) in &state.config.credentials {
        if c.enabled != Some(false) {
            consider(provider, &[c.base_url.as_deref()]);
        }
    }
    for (provider, t) in &state.config.tuning {
        if t.enabled != Some(false) {
            consider(provider, &[t.base_url.as_deref()]);
        }
    }
    if let Ok(overlay) = state.credentials_overlay.read() {
        for (provider, c) in overlay.iter() {
            if c.enabled != Some(false) {
                consider(provider, &[c.base_url.as_deref()]);
            }
        }
    }
    if let Ok(pools) = state.account_pools.read() {
        for (provider, accounts) in pools.iter() {
            for account in accounts {
                if account.connection_id.is_empty() {
                    consider(
                        provider,
                        &[account.base_url.as_deref(), account.proxy_url.as_deref()],
                    );
                }
            }
        }
    }
    for provider in ["opencode", "opencode-zen"] {
        if free_lane_dial_is_internal(state, provider) && !out.iter().any(|p| p == provider) {
            out.push(provider.to_string());
        }
    }
    out
}

/// Every provider id with an internal dial, dashboard or config-only.
pub(crate) fn internal_provider_ids(state: &AppState) -> Vec<String> {
    let mut out: Vec<String> = internal_connections(state)
        .into_iter()
        .map(|c| c.provider)
        .collect();
    for provider in config_internal_providers(state) {
        if !out.contains(&provider) {
            out.push(provider);
        }
    }
    out
}

pub(crate) fn any_internal_connection(state: &AppState) -> bool {
    state
        .provider_connections
        .all_unmasked()
        .iter()
        .any(|conn| connection_dial_is_internal(state, conn))
        || !config_internal_providers(state).is_empty()
}

pub(crate) fn internal_connection_touched(state: &AppState, connection_id: &str) -> bool {
    let id = connection_id.trim();
    !id.is_empty()
        && internal_connections(state)
            .iter()
            .any(|conn| conn.id == id)
}

pub(crate) fn internal_provider_touched(state: &AppState, provider: &str) -> bool {
    let normalized = normalize_model_spec(provider);
    let token = normalized.trim();
    if token.is_empty() {
        return false;
    }
    let internal = internal_provider_ids(state);
    if internal.is_empty() {
        return false;
    }
    let canonical = crate::server::security::canonical_provider_id;
    let known = crate::server::provider_prefixes::known_provider_ids(state);
    let mut identities: Vec<String> = vec![token.to_string()];
    if let Some(resolved) = state.provider_prefixes.resolve(token) {
        identities.push(resolved);
    }
    if let Some(resolved) = state.provider_prefixes.resolve_dynamic(token, &known) {
        identities.push(resolved);
    }
    if let Some(resolved) = crate::registry::resolve_provider_alias(token) {
        identities.push(resolved.to_string());
    }
    internal.iter().any(|provider| {
        identities
            .iter()
            .any(|identity| canonical(identity) == canonical(provider))
            || state.provider_prefixes.prefix_for(provider) == token
    })
}

fn spec_head(spec: &str) -> String {
    let bare = spec_bare(spec);
    let bare = bare.strip_prefix("search/").unwrap_or(&bare);
    bare.split('/').next().unwrap_or(bare).trim().to_string()
}

fn spec_bare(spec: &str) -> String {
    let normalized = normalize_model_spec(spec);
    normalized
        .strip_prefix("combo/")
        .unwrap_or(&normalized)
        .trim()
        .to_string()
}

pub(crate) fn model_spec_touches_internal(state: &AppState, spec: &str) -> bool {
    model_spec_touches_internal_seen(state, spec, &mut std::collections::HashSet::new())
}

fn model_spec_touches_internal_seen(
    state: &AppState,
    spec: &str,
    seen: &mut std::collections::HashSet<String>,
) -> bool {
    // Seen is keyed by the raw spelling, tagged by kind: the same
    // normalized name can be a public alias key and an internal
    // combo name, and each identity must be judged on its own.
    let raw = spec.trim().to_string();
    let seen_key = format!("spec:{raw}");
    if raw.is_empty() || !seen.insert(seen_key) {
        return false;
    }
    let normalized = normalize_model_spec(&raw);
    let spec = normalized.as_str();
    let spellings = spec_spellings(&raw);
    // Alias chain first, on every spelling routing resolves: the
    // exact raw key (`b[1m]`, `b=2`), the suffix-stripped key
    // parse_model uses, and the normalized key.
    for spelling in &spellings {
        if let Some(resolved) = state.model_aliases.resolve(spelling) {
            if model_spec_touches_internal_seen(state, &resolved, seen) {
                return true;
            }
        }
    }
    let bare_owned = spec_bare(spec);
    let bare = bare_owned.as_str();
    if (bare == "auto" || bare.starts_with("auto/") || raw.starts_with("search/"))
        && any_internal_connection(state)
    {
        return true;
    }
    // Nested combo by name (managed wins, config fallback), whether
    // spelled bare or combo/<name>, with any `=suffix` member
    // expansion would strip. A combo also claims a request naming
    // a model it declares (`models`, or a provider spec's model),
    // so declared identities are judged too.
    let combo_name = bare;
    let declares = |models: &[String], providers: &[String]| {
        models
            .iter()
            .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
            .any(|m| spellings.iter().any(|sp| sp == m))
            || providers
                .iter()
                .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
                .any(|spec| {
                crate::router::combo::parse_provider_spec(spec)
                    .1
                    .is_some_and(|m| spellings.iter().any(|sp| sp == &m))
            })
    };
    for combo in state.combos.list() {
        let named = spellings
            .iter()
            .any(|sp| normalize_model_spec(&combo.name) == normalize_model_spec(sp))
            || normalize_model_spec(&combo.name) == combo_name;
        if (named || declares(&combo.models, &combo.providers))
            && combo_touches_internal_seen(state, &combo, seen)
        {
            return true;
        }
    }
    for combo in &state.config.combos {
        let named = spellings
            .iter()
            .any(|sp| normalize_model_spec(&combo.name) == normalize_model_spec(sp))
            || normalize_model_spec(&combo.name) == combo_name;
        if named || declares(&combo.models, &combo.providers) {
            let specs = combo
                .providers
                .iter()
                .chain(combo.models.iter())
                .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
                .cloned()
                .collect::<Vec<_>>();
            if specs
                .iter()
                .any(|s| model_spec_touches_internal_seen(state, s, seen))
            {
                return true;
            }
        }
    }
    if internal_provider_touched(state, &spec_head(spec)) {
        return true;
    }
    // Bare model (no provider head that resolves): an internal
    // connection serving that model id is a candidate.
    let model = bare.rsplit('/').next().unwrap_or(bare);
    // Bare-model heuristics route claude-*/gpt-*/gemini-*/llama-3*
    // and friends to a fixed provider even when the exact id is no
    // seed/declared model: judge that provider too.
    if let Some((provider, _)) = crate::model::resolve_bare_model(bare) {
        if internal_provider_touched(state, provider) {
            return true;
        }
    }
    // Router bare-model identity is models_for_provider: registry
    // seeds + config credential/tuning models + synced/declared
    // connection models. Checking connection lists only let an
    // alias/combo naming a seed model reroute internal traffic.
    // One grouped connection scan for every internal provider, not
    // a whole-store rescan per provider; the grouped lists are
    // identical to models_for_provider per provider.
    let internal_providers = internal_provider_ids(state);
    let models_by_provider = state.models_for_providers(&internal_providers);
    internal_providers.iter().any(|provider| {
        models_by_provider
            .get(provider)
            .is_some_and(|models| models.iter().any(|m| m == bare || m == model))
            || state
                .registry
                .models_for(provider)
                .iter()
                .any(|m| m == bare || m == model)
            || state
                .config
                .credentials
                .get(provider)
                .is_some_and(|c| c.model_list.iter().any(|m| m == bare || m == model))
            || state
                .config
                .tuning
                .get(provider)
                .is_some_and(|t| t.models.iter().any(|m| m == bare || m == model))
    })
        || internal_connections(state).iter().any(|conn| {
            conn.model_list.iter().any(|m| m == bare || m == model)
                || conn.synced_models.iter().any(|m| m == bare || m == model)
        })
}

pub(crate) fn combo_touches_internal(
    state: &AppState,
    combo: &crate::server::combos_admin::ManagedCombo,
) -> bool {
    combo_touches_internal_seen(state, combo, &mut std::collections::HashSet::new())
}

fn combo_touches_internal_seen(
    state: &AppState,
    combo: &crate::server::combos_admin::ManagedCombo,
    seen: &mut std::collections::HashSet<String>,
) -> bool {
    let combo_name = format!("combo:{}:{}", combo.id, combo.name);
    if !seen.insert(combo_name) {
        return false;
    }
    for target in combo
        .targets
        .iter()
        .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
    {
        if target
            .connection_id
            .as_deref()
            .is_some_and(|id| internal_connection_touched(state, id))
            || target
                .allowed_connection_ids
                .iter()
                .any(|id| internal_connection_touched(state, id))
            || model_spec_touches_internal_seen(state, &target.target, seen)
        {
            return true;
        }
    }
    combo
        .providers
        .iter()
        .chain(combo.models.iter())
        .take(crate::server::combos_admin::MAX_COMBO_TARGETS)
        .any(|spec| model_spec_touches_internal_seen(state, spec, seen))
}

/// Another stored combo/alias routing through `name`: renaming or
/// deleting the named combo reroutes the referrer too.
pub(crate) fn combo_name_referenced_by_internal(
    state: &AppState,
    name: &str,
    exclude_id: &str,
) -> bool {
    let name_owned = normalize_model_spec(name);
    let name = name_owned.as_str();
    let references = |spec: &str| {
        let bare = spec_bare(spec);
        bare == name
            || spec_head(spec) == name && !bare.contains('/')
            || spec_spellings(spec)
                .iter()
                .any(|sp| normalize_model_spec(sp) == name || sp == name)
    };
    state.combos.list().iter().any(|other| {
        other.id != exclude_id
            && (other.targets.iter().any(|t| references(&t.target))
                || other.providers.iter().any(|s| references(s))
                || other.models.iter().any(|s| references(s)))
            && combo_touches_internal(state, other)
    }) || state.config.combos.iter().any(|other| {
        other
            .providers
            .iter()
            .chain(other.models.iter())
            .any(|s| references(s))
            && other
                .providers
                .iter()
                .chain(other.models.iter())
                .any(|s| model_spec_touches_internal(state, s))
    }) || state
        .model_aliases
        .all()
        .values()
        .any(|target| references(target) && model_spec_touches_internal(state, target))
}

#[allow(clippy::result_large_err)]
pub(crate) fn internal_routing_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    touches_internal: bool,
    what: &str,
) -> Result<(), crate::errors::ApiError> {
    if touches_internal {
        crate::server::auth::require_not_admin_key(state, headers, what)?;
    }
    Ok(())
}

/// Admin API keys are scoped management automation: they must not arm
/// an internal (loopback/LAN/metadata) provider endpoint. Creating or
/// enabling a connection with `allowInternal`/`allowInternalTokenUrl`
/// newly true — or newly enabling an already-opted-in internal
/// connection — requires an operator session or the master key, the
/// same tier as minting keys. Retargeting an already-armed connection
/// to a different endpoint (base URL, OAuth token URL, or chat path)
/// is arming a new internal target and is gated the same way. So is
/// ANY other mutation of an already-opted-in internal connection
/// (rename, credential swap, disable, model-list edit, disarm): a
/// leaked admin key must not sabotage the operator's local provider
/// inside the boundary the arming gate draws. A byte-identical
/// no-op round-trip stays allowed.
/// Free-lane designation is operator consent, not admin automation.
/// An enabled designated account counts as prior use and grandfathers
/// the built-in lane on at the next settings refresh or restart, so
/// designating a row, enabling a designated row, or mutating the
/// identity (provider/key/endpoint/proxy/oauth) of a designated row
/// requires an operator session or the master key — even when the
/// lane is already explicitly opted in. Undesignating is the same
/// tier: it strips the operator protection so a following write can
/// delete/retarget the row as public. Disabling alone, renaming and
/// no-op round-trips stay admin-automatable.
#[allow(clippy::result_large_err)]
pub(crate) fn free_lane_designation_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    before: Option<&ProviderConnection>,
    after: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    let was_designated = before.is_some_and(|b| b.free_lane_account);
    let designates = after.free_lane_account && !was_designated;
    let undesignates = was_designated && !after.free_lane_account;
    let enables_designated = after.free_lane_account
        && after.enabled
        && !before.is_some_and(|b| b.free_lane_account && b.enabled);
    // Identity judged even when the same write undesignates.
    let identity_mutated = was_designated
        && before.is_some_and(|b| {
            b.provider != after.provider
                || b.api_key != after.api_key
                || b.base_url != after.base_url
                || b.proxy_url != after.proxy_url
                || b.account_id != after.account_id
                || b.custom_kind != after.custom_kind
                || b.api_type != after.api_type
                || b.chat_path != after.chat_path
                || b.search_provider != after.search_provider
                || b.force_responses_upstream != after.force_responses_upstream
                || b.allow_internal != after.allow_internal
                || b.allow_internal_token_url != after.allow_internal_token_url
                || b.requires_plain_string_content != after.requires_plain_string_content
                || b.model_list != after.model_list
                || b.synced_models != after.synced_models
                || b.hidden_models != after.hidden_models
                || b.priority != after.priority
                || b.synced_at_ms != after.synced_at_ms
                || b.created_at_ms != after.created_at_ms
                || b.allow_internal_inferred != after.allow_internal_inferred
                || serde_json::to_value(&b.model_metadata).ok()
                    != serde_json::to_value(&after.model_metadata).ok()
                || serde_json::to_value(&b.oauth).ok() != serde_json::to_value(&after.oauth).ok()
        });
    if designates || undesignates || enables_designated || identity_mutated {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "designating, undesignating, enabling or retargeting a free-lane account",
        )?;
    }
    Ok(())
}

/// Rerouting egress for a designated free-lane account is the same
/// identity move as PATCHing its `proxyUrl` (operator-tier above),
/// whichever surface does it: distribute, account pin, provider
/// assignment, global chain, pool-record edit, master switch, or
/// settings egress. `provider` scopes to that provider's designated
/// rows; `None` is any designated row.
#[allow(clippy::result_large_err)]
pub(crate) fn designated_reroute_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    provider: Option<&str>,
) -> Result<(), crate::errors::ApiError> {
    let affected = state
        .provider_connections
        .all_unmasked()
        .iter()
        .any(|conn| conn.free_lane_account && provider.is_none_or(|p| conn.provider == p));
    if affected {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "rerouting egress for a free-lane account",
        )?;
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
pub(crate) fn internal_arming_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    before: Option<&ProviderConnection>,
    after: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    let armed = |conn: &ProviderConnection| -> bool {
        conn.enabled && connection_dial_is_internal(state, conn)
    };
    let newly_opted_in = (after.allow_internal_effective()
        && !before.is_some_and(|b| b.allow_internal_effective()))
        || (after.allow_internal_token_url
            && !before.is_some_and(|b| b.allow_internal_token_url));
    let newly_armed = armed(after) && !before.is_some_and(armed);
    // An already-armed connection retargeted at a different endpoint
    // arms that new target: no opt-in/armed transition fires, so the
    // endpoint identity itself must be compared.
    // Per-dimension, regardless of `enabled`: a disabled retarget is
    // still dialled by probe/test/sync, which do not check enabled.
    // Full endpoint-identity tuple: provider/kind/api-type/search/
    // account/proxy changes move the effective target too.
    let internal = crate::server::providers_admin::url_host_is_internal;
    let base_internal = effective_base_url(state, after).as_deref().is_some_and(internal);
    let token_internal = after.oauth.token_url().is_some_and(internal)
        || after
            .oauth
            .metadata_str_any(&["authorizeUrl", "authorize_url", "authorizationUrl"])
            .is_some_and(internal);
    let proxy_internal = after.proxy_url.as_deref().is_some_and(internal);
    let retargeted = before.is_some_and(|b| {
        (base_internal
            && (b.base_url != after.base_url
                || b.chat_path != after.chat_path
                || b.provider != after.provider
                || b.custom_kind != after.custom_kind
                || b.api_type != after.api_type
                || b.force_responses_upstream != after.force_responses_upstream
                || b.search_provider != after.search_provider
                || b.account_id != after.account_id))
            || (token_internal
                && (b.oauth.token_url() != after.oauth.token_url()
                    || b.provider != after.provider))
            || (proxy_internal && b.proxy_url != after.proxy_url)
    }) || (before.is_none() && proxy_internal);
    // Any mutation of an existing internal-opted-in connection, not
    // just endpoint moves. Serialized comparison covers every field
    // (credential, name, enabled, models, oauth, ...) without a
    // hand-maintained list that a new field could slip past.
    let mutates_internal = before.is_some_and(|b| {
        connection_dial_is_internal(state, b)
            && serde_json::to_value(b).ok() != serde_json::to_value(after).ok()
    });
    // Creating an internal-effective connection at all (even disabled:
    // probe/test/sync dial disabled rows) is arming it.
    let creates_internal = before.is_none() && connection_dial_is_internal(state, after);
    if newly_opted_in || newly_armed || retargeted || mutates_internal || creates_internal {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "allowing, retargeting or modifying an internal provider endpoint",
        )?;
    }
    Ok(())
}

/// Same tier for mutations that have no before/after pair to compare
/// (delete, model delete, batch visibility, reorder): touching an
/// internal-opted-in connection at all requires operator/master.
#[allow(clippy::result_large_err)]
pub(crate) fn internal_connection_mutation_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    conn: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    if connection_dial_is_internal(state, conn) {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "modifying an internal provider connection",
        )?;
    }
    Ok(())
}

/// Designated-row counterpart for mutations with no before/after
/// pair (batch visibility, model delete, reorder): routing state of
/// an operator-designated free-lane account is operator-tier, same
/// as the identity fields PATCH gates.
#[allow(clippy::result_large_err)]
pub(crate) fn designated_connection_mutation_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    conn: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    if conn.free_lane_account {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "modifying a free-lane account",
        )?;
    }
    Ok(())
}

/// Same tier for the other internal dials an admin key could arm: a
/// pool proxy or the settings egress proxy pointing at an internal
/// host is dialled by traffic/probes once assigned, so creating or
/// retargeting one to an internal host requires an operator session
/// or the master key. An unchanged internal value (a rename, an
/// enable toggle, a masked round-trip) stays allowed for admin keys.
/// Whether probing this connection dials an internal endpoint or an
/// internal per-connection proxy. Registry/config defaults count:
/// a bare ollama row dials loopback even with no stored base URL.
pub(crate) fn connection_probe_is_internal(
    state: &AppState,
    conn: &ProviderConnection,
) -> bool {
    connection_dial_is_internal(state, conn)
}

#[allow(clippy::result_large_err)]
pub(crate) fn internal_connection_probe_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    conn: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    // Designated rows too: probing dials the operator's free-lane
    // key (message mode spends) and writes probe state.
    if connection_probe_is_internal(state, conn) || conn.free_lane_account {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "probing an internal or free-lane provider connection",
        )?;
    }
    Ok(())
}

/// Literal internal base dials need the per-connection opt-in on
/// every manual and background dial surface, operator included:
/// `/probe` already rejects such a base through
/// `validate_base_url_resolved` under `conn.ssrf_policy()`
/// (PublicOnly without `allowInternal`), while `/test`,
/// sync-models, test-all/test-batch, the combo probe, and the
/// immediate/background provider sync only ran the admin-tier
/// mutation gate, so an operator session (or the sync cadence)
/// dialled a stored/imported internal base the row never opted
/// into. Judge the same effective base the dial paths use
/// (`connection_probe_creds`: own base, else the config/registry
/// default — a bare ollama row dials loopback). Scope is the base
/// only; proxy/token/egress internality keeps its existing gates.
#[allow(clippy::result_large_err)]
pub(crate) fn literal_internal_base_dial_gate(
    state: &Arc<AppState>,
    conn: &ProviderConnection,
) -> Result<(), crate::errors::ApiError> {
    if conn.allow_internal_effective() {
        return Ok(());
    }
    let base = connection_probe_creds(state, conn).1;
    if base
        .as_deref()
        .is_some_and(crate::server::providers_admin::url_host_is_internal)
    {
        return Err(crate::errors::ApiError::new(
            403,
            "base URL host is an internal/loopback address; set allowInternal to reach it deliberately",
        ));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
pub(crate) fn internal_dial_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    changed: bool,
    after_url: Option<&str>,
    what: &str,
) -> Result<(), crate::errors::ApiError> {
    if changed
        && after_url.is_some_and(crate::server::providers_admin::url_host_is_internal)
    {
        crate::server::auth::require_not_admin_key(state, headers, what)?;
    }
    Ok(())
}


/// Strict `oauth` object shape for connection writes. Serde ignores
/// unknown fields, so `oauth:{tokenUrl, clientId}` used to save with
/// those fields silently dropped (refresh reads them from
/// `oauth.providerSpecificData`). Name the correct nesting instead.
/// Stored/imported rows are not re-validated here — only writes that
/// carry an `oauth` object are checked, so legacy shapes grandfather.
pub(crate) fn validate_oauth_write_shape(oauth: &Value) -> Result<(), String> {
    let Some(object) = oauth.as_object() else {
        return Ok(());
    };
    const KNOWN: &[&str] = &[
        "access_token", "accessToken", "refresh_token", "refreshToken",
        "id_token", "idToken", "expires_at", "expiresAt",
        "project_id", "projectId",
        "provider_specific_data", "providerSpecificData",
    ];
    const PSD: &[&str] = &[
        "tokenUrl", "token_url", "tokenEndpoint", "clientId", "client_id",
        "clientSecret", "client_secret", "scope", "audience",
        "tokenAuthMethod", "token_auth_method", "refreshSkewMs",
        "refresh_skew_ms", "refreshParams", "refresh_params",
    ];
    for key in object.keys() {
        if KNOWN.contains(&key.as_str()) {
            continue;
        }
        if PSD.contains(&key.as_str()) {
            return Err(format!(
                "oauth field '{key}' belongs in oauth.providerSpecificData.{key}; it is not stored at oauth.{key}"
            ));
        }
        return Err(format!("unknown field '{key}' in oauth object"));
    }
    Ok(())
}

/// `POST /v1/provider-connections` — create (409 on duplicate id;
/// PATCH is the update path)
/// {provider, name?, apiKey?, baseUrl?, apiType?, models?, enabled?}.
pub async fn provider_connections_create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let raw: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return crate::errors::ApiError::new(400, crate::plain_json_error(&e)).into(),
    };
    let mut conn = match serde_json::from_value::<ProviderConnection>(raw.clone()) {
        Ok(c) => c,
        Err(_) => {
            return crate::errors::ApiError::new(
                400,
                "provider-connection body has a field with the wrong type",
            )
            .into()
        }
    };
    if conn.provider.is_empty() {
        return crate::errors::ApiError::new(400, "missing required field: provider").into();
    }
    // Strict DTO: unknown fields and wrong-typed known fields are 400s,
    // never silently dropped (a typo must not store a different
    // connection than the operator sent).
    const KNOWN_CONN: &[&str] = &[
        "id", "provider", "name", "oauth", "custom_kind", "customKind",
        "api_key", "apiKey", "base_url", "baseUrl", "allow_internal",
        "allowInternal", "allow_internal_inferred", "allowInternalInferred",
        "allow_internal_token_url", "allowInternalTokenUrl",
        "api_type", "apiType", "chat_path", "chatPath",
        "search_provider", "searchProvider", "account_id", "accountId",
        "proxy_url", "proxyUrl", "requires_plain_string_content",
        "requiresPlainStringContent", "model_list", "models",
        "synced_models", "model_metadata", "synced_at_ms", "hidden_models",
        "hiddenModels", "enabled", "priority", "created_at_ms",
        "free_lane_account", "freeLaneAccount",
        "force_responses_upstream", "_omnirouteForceResponsesUpstream",
    ];
    if let Some(object) = raw.as_object() {
        for (key, value) in object {
            if !KNOWN_CONN.contains(&key.as_str()) {
                return crate::errors::ApiError::new(
                    400,
                    format!("unknown field '{key}' in provider-connection body"),
                )
                .into();
            }
            let type_ok = match key.as_str() {
                "enabled" | "allow_internal" | "allowInternal"
                | "allow_internal_inferred" | "allowInternalInferred"
                | "allow_internal_token_url" | "allowInternalTokenUrl"
                | "free_lane_account" | "freeLaneAccount"
                | "requires_plain_string_content" | "requiresPlainStringContent" => {
                    value.is_boolean()
                }
                "models" | "model_list" | "synced_models" | "hidden_models"
                | "hiddenModels" => {
                    value.as_array().is_some_and(|a| a.iter().all(|v| v.is_string()))
                }
                "oauth" | "model_metadata" => value.is_object() || value.is_null(),
                "priority" | "synced_at_ms" | "created_at_ms" => {
                    value.is_number() || value.is_null()
                }
                _ => value.is_string() || value.is_null(),
            };
            if !type_ok {
                return crate::errors::ApiError::new(
                    400,
                    format!("field '{key}' has the wrong type in provider-connection body"),
                )
                .into();
            }
        }
    } else {
        return crate::errors::ApiError::new(400, "body must be a JSON object").into();
    }
    if let Some(oauth) = raw.get("oauth") {
        if let Err(e) = validate_oauth_write_shape(oauth) {
            return crate::errors::ApiError::new(400, e).into();
        }
    }
    if conn.name.is_empty() {
        conn.name = conn.provider.clone();
    }
    if let Err(e) = crate::validate_stored_name("name", &conn.name, 200) {
        return crate::errors::ApiError::new(400, e).into();
    }
    let provider_was_known = state.registry.get(&conn.provider).is_some();
    // Distinguish "field absent" (a new account, inherit) from "explicit []"
    // (the operator cleared the mask) — serde alone cannot tell them apart.
    let requested_hidden = raw
        .get("hidden_models")
        .or_else(|| raw.get("hiddenModels"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        });
    let generated_id = conn.id.is_empty();
    if generated_id {
        conn.id = format!("conn-{}", crate::server::security::random_id(8));
        while state.provider_connections.get(&conn.id).is_some() {
            conn.id = format!("conn-{}", crate::server::security::random_id(8));
        }
    }
    let before_conn = state.provider_connections.get(&conn.id);
    if before_conn.is_some() {
        // Create never clobbers: a double-submit or import collision
        // must not destroy the stored account. PATCH updates in place.
        state.audit(
            "provider_connection.create",
            format!("provider={} id={} duplicate id rejected", conn.provider, conn.id),
            false,
        );
        return crate::errors::ApiError::new(
            409,
            format!(
                "connection '{}' already exists; PATCH /v1/provider-connections/{} to update it, or pick a new id",
                conn.id, conn.id
            ),
        )
        .into();
    }
    let previous_provider = before_conn.as_ref().map(|c| c.provider.clone());
    let is_new = previous_provider.is_none();
    if is_new {
        // Priority is stamped only by the reorder endpoint; a create body
        // must not smuggle in a rank that collides with existing accounts.
        conn.priority = None;
    }
    if is_new {
        inherit_hidden_models(&state, &mut conn, requested_hidden);
        inherit_sibling_endpoint(&state, &mut conn);
        // New connections are PublicOnly unless this request explicitly
        // opts into an internal base. A sibling's opt-in never spreads:
        // one operator-approved internal endpoint must not silently
        // authorize clones of it.
        if conn.allow_internal.is_none() {
            conn.allow_internal = Some(false);
        }
    } else {
        if let Some(explicit) = requested_hidden {
            conn.hidden_models = explicit;
        }
        // Upserting an existing id without the flag keeps the opt-in
        // only for the same provider and endpoint; reusing the id for
        // a different target does not transfer internal permission.
        if conn.allow_internal.is_none() {
            conn.allow_internal = Some(
                state
                    .provider_connections
                    .get(&conn.id)
                    .is_some_and(|c| {
                        c.provider == conn.provider
                            && c.base_url == conn.base_url
                            && c.allow_internal_effective()
                    }),
            );
            conn.allow_internal_inferred = conn.allow_internal == Some(true)
                && state
                    .provider_connections
                    .get(&conn.id)
                    .is_some_and(|c| c.allow_internal_inferred);
        } else {
            conn.allow_internal_inferred = false;
        }
    }
    if let Err(e) = internal_arming_gate(&state, &headers, before_conn.as_ref(), &conn) {
        return e.into();
    }
    if let Err(e) = free_lane_designation_gate(&state, &headers, before_conn.as_ref(), &conn) {
        return e.into();
    }
    if let Some(base) = conn.base_url.clone() {
        if let Err(e) = crate::server::providers_admin::validate_base_url_resolved(
            &base,
            conn.ssrf_policy(),
        )
        .await
        {
            return crate::errors::ApiError::new(400, format!("invalid baseUrl: {e}")).into();
        }
    }
    // An enabled OAuth connection with tokens but no client (env or
    // metadata) can never refresh and used to brick the next boot;
    // refuse it here, naming the missing variable. A disabled draft
    // may still be stored and repaired before enabling.
    if conn.enabled {
        if let Err(e) = state.oauth.validate_connection(&conn) {
            state.audit(
                "provider_connection.upsert",
                format!("provider={} id={} rejected: {}", conn.provider, conn.id, e.message),
                false,
            );
            return e.into();
        }
    }
    if let Err(e) = apply_connection(&state, &mut conn) {
        state.audit(
            "provider_connection.upsert",
            format!("provider={} id={} rejected: {e}", conn.provider, conn.id),
            false,
        );
        return crate::errors::ApiError::new(400, e).into();
    }
    // Re-gate at commit under the gate-apply lock: the DNS
    // validation above awaited, and the before-row may have
    // changed (or an internal connection been created) since
    // the first gate judged it.
    let _gate = gate_apply_lock();
    let before_now = state.provider_connections.get(&conn.id);
    if let Err(e) = internal_arming_gate(&state, &headers, before_now.as_ref(), &conn) {
        return e.into();
    }
    if let Err(e) = free_lane_designation_gate(&state, &headers, before_now.as_ref(), &conn) {
        return e.into();
    }
    match state.provider_connections.insert_new(conn.clone()) {
        Ok(true) => {}
        Ok(false) => {
            // Lost a concurrent create race for the same id.
            return crate::errors::ApiError::new(
                409,
                format!("connection '{}' already exists", conn.id),
            )
            .into();
        }
        Err(e) => {
            state.audit(
                "provider_connection.upsert",
                format!("provider={} id={} persist failed", conn.provider, conn.id),
                false,
            );
            return crate::errors::ApiError::new(500, e).into();
        }
    }
    state.audit(
        "provider_connection.upsert",
        format!("provider={} id={}", conn.provider, conn.id),
        true,
    );
    // Refresh after the store write: the pool is rebuilt *from* the store, so
    // refreshing before the upsert would hand out the previous roster and the
    // account just added would be missing from every rotation.
    // A replaced credential invalidates any standing auth/credits verdict.
    state
        .circuits
        .clear_account_verdict(&format!("{}#{}", conn.provider, conn.id));
    refresh_account_pool(&state, &conn.provider);
    if let Some(old_provider) = previous_provider.as_deref() {
        if old_provider != conn.provider {
            // Provider move: the old pool must drop this account too, or
            // its key keeps dispatching under the old provider.
            refresh_account_pool(&state, old_provider);
            state
                .circuits
                .clear_account_verdict(&format!("{}#{}", old_provider, conn.id));
        }
    }
    spawn_connection_sync(&state, &headers, conn.clone());
    let mut warnings: Vec<String> = Vec::new();
    if !provider_was_known && conn.effective_custom_kind().is_some() {
        warnings.push(format!(
            "provider '{}' is not in the registry; it was registered as a custom {}-compatible provider",
            conn.provider,
            conn.effective_custom_kind().map(|k| k.as_str()).unwrap_or("")
        ));
    }
    if conn.enabled
        && conn.api_key.as_ref().is_none_or(|k| k.trim().is_empty())
        && conn.oauth.access_token.as_ref().is_none_or(|t| t.trim().is_empty())
        && conn.oauth.refresh_token.as_ref().is_none_or(|t| t.trim().is_empty())
    {
        warnings.push(
            "this connection is enabled with no credential configured; it will only work for keyless providers"
                .to_string(),
        );
    }
    (
        axum::http::StatusCode::CREATED,
        axum::Json(json!({ "connection": conn_json(&conn), "warnings": warnings })),
    )
        .into_response()
}

/// `PATCH /v1/provider-connections/{id}`.
pub async fn provider_connections_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(mut conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    let before = conn.clone();
    let body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    if let Some(oauth) = body.get("oauth") {
        if let Err(e) = validate_oauth_write_shape(oauth) {
            return crate::errors::ApiError::new(400, e).into();
        }
    }
    // `null` (or blank) clears the key/base: without a clear path a
    // legacy api_key on an OAuth provider could never be removed.
    if let Some(k) = body.get("api_key").or_else(|| body.get("apiKey")) {
        conn.api_key = k
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string);
    }
    if let Some(b) = body.get("baseUrl").or_else(|| body.get("base_url")) {
        conn.base_url = b
            .as_str()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(str::to_string);
    }
    if let Some(n) = body.get("name").and_then(|x| x.as_str()) {
        if let Err(e) = crate::validate_stored_name("name", n, 200) {
            return crate::errors::ApiError::new(400, e).into();
        }
        conn.name = n.to_string();
    }
    // Wrong-typed fields are 400s: `enabled:"false"` must not enable,
    // a numeric api_key must not silently keep the old secret.
    for (key, value) in body.as_object().map(|o| o.iter()).into_iter().flatten() {
        const KNOWN_PATCH_CONN: &[&str] = &[
            "api_key", "apiKey", "baseUrl", "base_url", "allowInternal",
            "allow_internal", "allowInternalTokenUrl", "allow_internal_token_url",
            "name", "enabled", "api_type", "apiType",
            "chat_path", "chatPath", "proxy_url", "proxyUrl", "models",
            "hidden_models", "hiddenModels", "search_provider",
            "searchProvider", "oauth", "custom_kind", "customKind",
            "account_id", "accountId", "free_lane_account", "freeLaneAccount",
        ];
        if !KNOWN_PATCH_CONN.contains(&key.as_str()) {
            return crate::errors::ApiError::new(
                400,
                format!("unknown field '{key}' in provider-connection patch body"),
            )
            .into();
        }
        let type_ok = match key.as_str() {
            "enabled" | "allowInternal" | "allow_internal"
            | "allowInternalTokenUrl" | "allow_internal_token_url"
            | "free_lane_account" | "freeLaneAccount" => value.is_boolean(),
            "models" | "hidden_models" | "hiddenModels" => {
                value.as_array().is_some_and(|a| a.iter().all(|v| v.is_string()))
            }
            "oauth" => value.is_object() || value.is_null(),
            _ => value.is_string() || value.is_null(),
        };
        if !type_ok {
            return crate::errors::ApiError::new(
                400,
                format!("field '{key}' has the wrong type in provider-connection patch body"),
            )
            .into();
        }
    }
    if let Some(e) = body.get("enabled").and_then(|x| x.as_bool()) {
        conn.enabled = e;
    }
    if let Some(v) = body
        .get("allowInternal")
        .or_else(|| body.get("allow_internal"))
        .and_then(|x| x.as_bool())
    {
        conn.allow_internal = Some(v);
        conn.allow_internal_inferred = false;
    } else if body.get("baseUrl").is_some() || body.get("base_url").is_some() {
        // Moving the base to a different endpoint without naming the
        // flag does not transfer the opt-in to the new target.
        if conn.base_url != before.base_url {
            conn.allow_internal = Some(false);
            conn.allow_internal_inferred = false;
        }
    }
    if let Some(v) = body
        .get("allowInternalTokenUrl")
        .or_else(|| body.get("allow_internal_token_url"))
        .and_then(|x| x.as_bool())
    {
        conn.allow_internal_token_url = v;
    }
    if let Some(kind) = body
        .get("custom_kind")
        .or_else(|| body.get("customKind"))
    {
        conn.custom_kind = kind.as_str().map(str::to_string);
    }
    if let Some(account) = body.get("account_id").or_else(|| body.get("accountId")) {
        conn.account_id = account
            .as_str()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string);
    }
    if let Some(f) = body
        .get("free_lane_account")
        .or_else(|| body.get("freeLaneAccount"))
        .and_then(|x| x.as_bool())
    {
        conn.free_lane_account = f;
    }
    // `null` (or a blank string) clears the api type override; a valid
    // value sets it, trimmed like chat_path/proxy_url below.
    if let Some(a) = body.get("api_type").or_else(|| body.get("apiType")) {
        if a.is_null() {
            conn.api_type = None;
        } else if let Some(a) = a.as_str() {
            let a = a.trim();
            conn.api_type = (!a.is_empty()).then(|| a.to_string());
        }
    }
    // `null` (or an empty string) clears a custom chat path and returns the
    // provider to its apiType-derived default; a valid path sets it.
    if let Some(path) = body.get("chat_path").or_else(|| body.get("chatPath")) {
        if path.is_null() {
            conn.chat_path = None;
        } else if let Some(p) = path.as_str() {
            let p = p.trim();
            conn.chat_path = (!p.is_empty()).then(|| p.to_string());
        }
    }
    // `null` clears the per-connection egress override; a string sets it. The
    // dashboard has no field for it yet, so this only ever appears in
    // hand-run calls.
    if let Some(proxy) = body.get("proxy_url").or_else(|| body.get("proxyUrl")) {
        if proxy.is_null() {
            conn.proxy_url = None;
        } else if let Some(url) = proxy.as_str() {
            let url = url.trim();
            conn.proxy_url = (!url.is_empty()).then(|| url.to_string());
        }
    }
    if let Some(models) = body.get("models").and_then(|x| x.as_array()) {
        conn.model_list = models
            .iter()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect();
    }
    if let Some(hidden) = body
        .get("hidden_models")
        .or_else(|| body.get("hiddenModels"))
        .and_then(|x| x.as_array())
    {
        conn.hidden_models = hidden
            .iter()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect();
    }
    // `null`/empty clears the search tag (back to inference); a string
    // sets it. Validation happens in `apply_connection`.
    if let Some(tag) = body.get("search_provider").or_else(|| body.get("searchProvider")) {
        if tag.is_null() {
            conn.search_provider = None;
        } else if let Some(tag) = tag.as_str() {
            let tag = tag.trim();
            conn.search_provider = (!tag.is_empty()).then(|| tag.to_string());
        }
    }
    // OAuth credentials merge field-by-field so rotating a refresh
    // token or setting `tokenUrl` does not wipe the stored client
    // secret. `null` clears a field; providerSpecificData merges by
    // key (null deletes the key).
    if let Some(oauth) = body.get("oauth").and_then(|v| v.as_object()) {
        for (keys, slot) in [
            (["access_token", "accessToken"], &mut conn.oauth.access_token),
            (["refresh_token", "refreshToken"], &mut conn.oauth.refresh_token),
            (["id_token", "idToken"], &mut conn.oauth.id_token),
            (["project_id", "projectId"], &mut conn.oauth.project_id),
        ] {
            if let Some(value) = keys.iter().find_map(|k| oauth.get(*k)) {
                *slot = value.as_str().map(str::to_string);
            }
        }
        if let Some(value) = oauth.get("expires_at").or_else(|| oauth.get("expiresAt")) {
            conn.oauth.expires_at = value.as_u64();
        }
        if let Some(data) = oauth
            .get("provider_specific_data")
            .or_else(|| oauth.get("providerSpecificData"))
        {
            if data.is_null() {
                conn.oauth.provider_specific_data = None;
            } else if let Some(data) = data.as_object() {
                let mut merged = conn
                    .oauth
                    .provider_specific_data
                    .take()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                for (key, value) in data {
                    if value.is_null() {
                        merged.remove(key);
                    } else {
                        merged.insert(key.clone(), value.clone());
                    }
                }
                conn.oauth.provider_specific_data =
                    (!merged.is_empty()).then(|| Value::Object(merged));
            }
        }
    }
    // Only a change that can alter the upstream roster needs a refresh; hiding
    // a model or renaming a connection must not hit `/models` again.
    let sync_relevant_change = before.api_key != conn.api_key
        || before.base_url != conn.base_url
        || before.api_type != conn.api_type
        || before.chat_path != conn.chat_path
        || before.model_list != conn.model_list
        || before.enabled != conn.enabled;
    if let Err(e) = internal_arming_gate(&state, &headers, Some(&before), &conn) {
        return e.into();
    }
    if let Err(e) = free_lane_designation_gate(&state, &headers, Some(&before), &conn) {
        return e.into();
    }
    if let Some(base) = conn.base_url.clone() {
        if let Err(e) = crate::server::providers_admin::validate_base_url_resolved(
            &base,
            conn.ssrf_policy(),
        )
        .await
        {
            return crate::errors::ApiError::new(400, format!("invalid baseUrl: {e}")).into();
        }
    }
    // Same write-time OAuth gate as create, scoped to patches that
    // can create the brick: storing tokens, or enabling. An unrelated
    // edit (rename, hide a model) on a pre-existing degraded
    // connection stays possible, and disabling always passes.
    let touches_oauth_or_enable = body.get("oauth").is_some()
        || body.get("enabled").and_then(|v| v.as_bool()) == Some(true);
    if conn.enabled && touches_oauth_or_enable {
        if let Err(e) = state.oauth.validate_connection(&conn) {
            state.audit(
                "provider_connection.update",
                format!("id={} rejected: {}", conn.id, e.message),
                false,
            );
            return e.into();
        }
    }
    if let Err(e) = apply_connection(&state, &mut conn) {
        state.audit(
            "provider_connection.update",
            format!("id={} rejected: {e}", conn.id),
            false,
        );
        return crate::errors::ApiError::new(400, e).into();
    }
    // Checked write: the merge base was read before the DNS
    // validation await; a concurrent operator edit must not be
    // silently overwritten by this stale merge.
    let _gate = gate_apply_lock();
    if let Err(e) = internal_arming_gate(&state, &headers, Some(&before), &conn) {
        return e.into();
    }
    if let Err(e) = free_lane_designation_gate(&state, &headers, Some(&before), &conn) {
        return e.into();
    }
    match state
        .provider_connections
        .upsert_if_unchanged(Some(&before), conn.clone())
    {
        Ok(true) => {}
        Ok(false) => {
            return crate::errors::ApiError::new(
                409,
                format!("connection '{}' changed concurrently; retry", conn.id),
            )
            .into();
        }
        Err(e) => return crate::errors::ApiError::new(500, e).into(),
    }
    if before.api_key != conn.api_key || before.base_url != conn.base_url {
        // New credential/endpoint: the old auth/credits verdict and the
        // cached probe model no longer describe this connection.
        state
            .circuits
            .clear_account_verdict(&format!("{}#{}", conn.provider, conn.id));
        let mut extras = state.provider_connections.extras(&conn.id);
        if extras.probe_model.is_some() {
            extras.probe_model = None;
            if let Err(error) = state.provider_connections.set_extras(&conn.id, extras) {
                tracing::warn!(%error, connection = %conn.id,
                    "failed to clear stale probe model from connection extras");
            }
        }
    }
    refresh_account_pool(&state, &conn.provider);
    if sync_relevant_change {
        spawn_connection_sync(&state, &headers, conn.clone());
    }
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({ "connection": conn_json(&conn) })),
    )
        .into_response()
}

/// A brand-new account of a provider starts from the visibility the operator
/// already chose for that provider's existing accounts.
///
/// Hiding is a decision about *which models this provider is worth routing to*,
/// not about one API key: a second key for the same upstream serves the same
/// catalogue. Without this a freshly added account re-exposes every model the
/// operator had already hidden, and the routable set silently widens for a
/// reason no one chose.
///
/// An explicit list in the request always wins (including an explicit empty one,
/// which is how the dashboard's "show all" clears the mask). `requested` is
/// `None` when the field was absent, which is exactly the "new account, no
/// opinion yet" case that should inherit.
pub(crate) fn inherit_hidden_models(
    state: &Arc<AppState>,
    conn: &mut ProviderConnection,
    requested: Option<Vec<String>>,
) {
    if let Some(explicit) = requested {
        conn.hidden_models = explicit;
        return;
    }
    if !conn.hidden_models.is_empty() {
        return;
    }
    let inherited: Vec<String> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|other| other.provider == conn.provider && other.id != conn.id)
        .flat_map(|other| other.hidden_models)
        .collect();
    if inherited.is_empty() {
        return;
    }
    let mut unique = inherited;
    unique.sort();
    unique.dedup();
    tracing::info!(
        provider = %conn.provider, id = %conn.id, models = unique.len(),
        "new account inherits the provider's hidden models"
    );
    conn.hidden_models = unique;
}

/// A brand-new account of a custom provider inherits the endpoint
/// definition its siblings already carry.
///
/// Batch-add (and any add-account call that only names provider + key)
/// sends no `custom_kind` / base URL: for a short-slug custom provider
/// that left the new account with `customKind: null` and no endpoint —
/// stored, enabled, and unroutable, with the key never reaching the
/// upstream the operator configured. The endpoint is a property of the
/// provider, not of one key, so missing fields copy from a sibling
/// (the disabled keyless setup record first, matching where the
/// dashboard seeds its form). Explicit fields always win, catalogue
/// providers never inherit (a sibling's base-URL override is that
/// account's choice, and copying it would send this key there), and
/// updates never pass through here, so clearing a base URL on PATCH
/// still clears it.
pub(crate) fn inherit_sibling_endpoint(state: &Arc<AppState>, conn: &mut ProviderConnection) {
    let blank = |v: &Option<String>| v.as_deref().map(str::trim).unwrap_or_default().is_empty();
    if !blank(&conn.custom_kind)
        && !blank(&conn.base_url)
        && !blank(&conn.api_type)
        && !blank(&conn.chat_path)
    {
        return;
    }
    let mut siblings: Vec<ProviderConnection> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|other| other.provider == conn.provider && other.id != conn.id)
        .collect();
    let custom = conn.effective_custom_kind().is_some()
        || siblings.iter().any(|s| s.effective_custom_kind().is_some());
    if !custom || siblings.is_empty() {
        return;
    }
    // Setup record (disabled, keyless, carrying the base URL) first.
    siblings.sort_by_key(|s| {
        !(!s.enabled
            && s.api_key.as_deref().map(str::trim).unwrap_or_default().is_empty()
            && !blank(&s.base_url))
    });
    let pick = |get: &dyn Fn(&ProviderConnection) -> Option<String>| {
        siblings.iter().find_map(|s| get(s).filter(|v| !v.trim().is_empty()))
    };
    if blank(&conn.custom_kind) && crate::registry::legacy_custom_kind(&conn.provider).is_none() {
        conn.custom_kind = pick(&|s| {
            s.effective_custom_kind().map(|k| k.as_str().to_string())
        });
    }
    if blank(&conn.base_url) {
        conn.base_url = pick(&|s| s.base_url.clone());
    }
    if blank(&conn.api_type) {
        conn.api_type = pick(&|s| s.api_type.clone());
    }
    if blank(&conn.chat_path) {
        conn.chat_path = pick(&|s| s.chat_path.clone());
    }
    // The endpoint shape inherits; the internal opt-in does not. The
    // caller stamps PublicOnly unless this request explicitly opted in.
}

/// Register/refresh a connection in the live registry + credential overlay.
/// Blank key/base URL/api type/chat path/account id and blank OAuth
/// token/project fields are normalized to `None` so an empty form field
/// can never shadow the registry defaults (e.g. openrouter without a
/// base URL) or read as a stored credential downstream.
///
/// For a compatible (`*-compatible-*`) connection the stored `baseUrl` IS the
/// endpoint, so a placeholder / template value (`your-`, `example.`, or
/// `placeholder` host — `config::is_usable_base_url`) is refused here with a
/// configuration error instead of registering the public API default
/// (`requireCompatibleBaseUrl` parity). A blank base stays allowed: it means
/// "inherit the registry default", which the request-time guard then refuses
/// for compatible ids (see compat-base-url-required-guard).
pub fn apply_connection(
    state: &Arc<AppState>,
    conn: &mut ProviderConnection,
) -> Result<(), String> {
    for field in [
        &mut conn.api_key,
        &mut conn.base_url,
        &mut conn.api_type,
        &mut conn.chat_path,
        &mut conn.account_id,
        &mut conn.oauth.access_token,
        &mut conn.oauth.refresh_token,
        &mut conn.oauth.id_token,
        &mut conn.oauth.project_id,
    ] {
        if field
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
        {
            *field = None;
        }
    }
    // compat-placeholder-base-url-rejection (`requireCompatibleBaseUrl` parity,
    // open-sse/config/providerRegistry.ts:341-350): a compatible endpoint is
    // defined entirely by its `baseUrl`. A placeholder left in the form
    // ("https://your-provider.example/v1", "…/placeholder…", "…example…") must
    // not reach the live registry, where `register_dynamic` would otherwise
    // serve the family's *public* API default and ship the operator's stored
    // key to a third party they never configured. Blank still means "inherit
    // the registry default", which the request-time guard refuses for
    // compatible ids (see compat-base-url-required-guard).
    // Shape rules hold for every stored base URL (http/https only, no
    // embedded credentials, fragment, whitespace, or control chars) while
    // internal hosts stay allowed: a local vLLM endpoint is a legitimate
    // operator choice, and every lane (probe included) dials the stored
    // base the same way.
    if conn.base_url.is_none() {
        if let Some(entry) = state.registry.get(&conn.provider) {
            if entry.requires_base_url {
                return Err(format!(
                    "provider '{}' needs its base URL set before saving (for example {})",
                    conn.provider,
                    crate::registry::example_base_url(&conn.provider)
                ));
            }
        }
    }
    // Cloudflare Workers AI: the registry base is an {account_id}
    // placeholder, so a connection without an account id (in baseUrl
    // or the accountId field) can only fail later at sync/chat. Refuse
    // an enabled save up front, like the requires-base-url siblings;
    // a disabled draft may still be stored stepwise and repaired.
    if conn.enabled
        && state
            .registry
            .get(&conn.provider)
            .is_some_and(|e| e.id == "cloudflare-ai")
        && crate::registry::cloudflare_ai_base(
            conn.base_url.as_deref(),
            conn.account_id.as_deref(),
        )
        .is_none()
    {
        return Err(
            "provider 'cloudflare-ai' needs its account id before saving: set the accountId field or a baseUrl like https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1"
                .to_string(),
        );
    }
    if let Some(base) = conn.base_url.as_deref() {
        let policy = if conn.enabled {
            conn.ssrf_policy()
        } else {
            crate::server::providers_admin::SsrfPolicy::AllowInternal
        };
        crate::server::providers_admin::validate_base_url(base, policy)
            .map_err(|e| format!("connection '{}' has an invalid baseUrl: {e}", conn.id))?;
    }
    // Per-account egress: validate on every write (create and PATCH share
    // this path). A masked display value (`http://user:****@host`, the
    // shape a GET returns) is refused fail-closed: storing it would
    // silently replace the real exit with one that can never dial.
    // Clearing (`proxy_url: null`) always passes, so an account already
    // carrying a masked value can be repaired in the same PATCH.
    conn.proxy_url =
        crate::server::providers_admin::validate_proxy_url_of(conn.proxy_url.as_deref())
            .map_err(|e| format!("connection '{}' has an invalid proxy_url: {e}", conn.id))?;
    // Search tag: normalize to the canonical kind id, reject unknown
    // tags at write time instead of silently never matching.
    if let Some(tag) = conn.search_provider.take() {
        let tag = tag.trim().to_string();
        if !tag.is_empty() {
            match crate::search::SearchKind::parse(&tag) {
                Some(kind) => conn.search_provider = Some(kind.id().to_string()),
                None => {
                    return Err(format!(
                        "connection '{}' has an unknown searchProvider '{tag}': expected tavily, exa, brave or serper",
                        conn.id
                    ))
                }
            }
        }
    }
    // Generic OAuth metadata: the token endpoint receives the refresh
    // token, so it must be a well-formed http(s) URL with no embedded
    // credentials, and the client-auth method must be one we speak.
    if let Some(token_url) = conn.oauth.token_url() {
        // OAuth token endpoints receive refresh tokens: internal only
        // with the separate token-url opt-in, never via base allow-internal.
        let policy = if conn.enabled {
            conn.token_ssrf_policy()
        } else {
            crate::server::providers_admin::SsrfPolicy::AllowInternal
        };
        crate::server::providers_admin::validate_token_url(token_url, policy)
        .map_err(|e| format!("connection '{}' has an invalid oauth tokenUrl: {e}", conn.id))?;
    }
    if let Some(method) = conn
        .oauth
        .metadata_str_any(&["tokenAuthMethod", "token_auth_method"])
    {
        if !matches!(
            method.trim().to_ascii_lowercase().as_str(),
            "body" | "client_secret_post" | "basic" | "client_secret_basic"
        ) {
            return Err(format!(
                "connection '{}' has an unknown oauth tokenAuthMethod '{method}': expected body or basic",
                conn.id
            ));
        }
    }
    // An enabled generic OAuth connection that already carries a token
    // must be refreshable as stored: `basic` client auth without the
    // client pair would only fail at first expiry. Disabled or
    // tokenless records may still be configured stepwise.
    if conn.enabled {
        crate::oauth::validate_generic_oauth_shape(conn).map_err(|e| e.message)?;
    }
    // Custom-provider kind: normalize the declared protocol (blank
    // means absent, like a blank key or base URL). For a provider id
    // this gateway has not seen, refuse a slug that cannot answer:
    // malformed shape (including an empty legacy-family suffix), a
    // short slug shadowing a catalogue provider, static alias, or
    // reserved router name, and any slug already owned by a different
    // live provider — as its id, its derived legacy slug, or its
    // custom prefix — since prefix resolution would route the token
    // to that provider instead. Sibling accounts and edits of an
    // existing provider are grandfathered: the id already routes (or
    // already does not) and blocking the edit would not fix it.
    if let Some(raw_kind) = conn.custom_kind.take() {
        if !raw_kind.trim().is_empty() {
            let kind =
                crate::registry::CustomProviderKind::parse(&raw_kind).ok_or_else(|| {
                    format!(
                        "connection '{}' has an unknown customKind '{raw_kind}': expected openai, anthropic, cc, gemini or responses",
                        conn.id
                    )
                })?;
            conn.custom_kind = Some(kind.as_str().to_string());
        }
    }
    // Routability gate: a connection for a provider the registry does
    // not know must not save as a dead end that later 404s as unknown
    // provider. Catalogue providers with a stated base URL auto-register
    // as OpenAI-compatible; anything else needs an explicit customKind
    // (and base URL) or is refused here, at write time. Existing
    // siblings are grandfathered so edits are never blocked, but a
    // usable base still heals them: rows saved before the kind was
    // persisted are unknown to the registry after a restart, and an
    // edit (or a sibling add) is where they become routable again.
    //
    // The auto-registered kind is written back onto the connection, not
    // just into the live registry: boot re-registration keys off the
    // stored `custom_kind`, so a kind that lived only in memory made
    // the provider vanish on restart while its connection stayed.
    let mut auto_registered_catalogue = false;
    if conn.effective_custom_kind().is_none() && state.registry.get(&conn.provider).is_none() {
        let existing = state
            .provider_connections
            .with_connections(|conns| conns.iter().any(|other| other.provider == conn.provider && other.id != conn.id));
        let catalog = crate::free_catalog::merged_from_data_dir(&state.config.data_dir);
        let entry = catalog.providers.iter().find(|p| p.id == conn.provider);
        let filled_from_catalog = conn.base_url.is_none()
            && entry.is_some_and(|e| e.base_url.is_some());
        let base = conn
            .base_url
            .clone()
            .or_else(|| entry.and_then(|e| e.base_url.clone()))
            .filter(|b| crate::config::is_usable_base_url(b));
        match base {
            Some(base) => {
                // A catalog-filled base arrives after the handler's
                // arming gate and the base validation above: judge it
                // against the connection's SSRF policy here, or a
                // synced overlay row could arm an internal endpoint
                // the gate never saw. Explicit bases keep the
                // disabled-draft allowance validated earlier.
                if filled_from_catalog {
                    crate::server::providers_admin::validate_base_url(
                        &base,
                        conn.ssrf_policy(),
                    )
                    .map_err(|e| {
                        format!("connection '{}' has an invalid catalog baseUrl: {e}", conn.id)
                    })?;
                }
                conn.base_url = Some(base.clone());
                conn.custom_kind = Some(
                    crate::registry::CustomProviderKind::OpenAi
                        .as_str()
                        .to_string(),
                );
                if let Some(entry) = entry {
                    // A catalogue provider is not a custom slug that
                    // happens to collide with the catalogue — it *is*
                    // the catalogue row. Register it here with the
                    // catalogue models and skip the custom-slug gate
                    // and the re-registration below, which would
                    // refuse it for colliding with itself and then
                    // clobber its models with the connection's list.
                    auto_registered_catalogue = true;
                    let mut models = conn.model_list.clone();
                    if models.is_empty() {
                        models = entry.models.iter().map(|m| m.id.clone()).collect();
                    }
                    state.registry.register_dynamic_with(
                        &conn.provider,
                        Some(base),
                        conn.api_type.clone(),
                        conn.chat_path.clone(),
                        models,
                        crate::registry::DynamicFlags {
                            requires_plain_string_content: conn.requires_plain_string_content,
                            custom_kind: Some(crate::registry::CustomProviderKind::OpenAi),
                        },
                    );
                }
                // No catalogue row: this is a de facto custom provider
                // that arrived without a kind. The kind is now stated
                // on the connection, so the custom-slug gate and
                // registration below apply to it exactly as if the
                // operator had declared it.
            }
            None if existing => {}
            None => {
                return Err(format!(
                    "unknown provider '{}': not in the registry or catalogue with a usable base URL; set a baseUrl and customKind, or pick a known provider",
                    conn.provider
                ));
            }
        }
    }
    let custom_kind = conn.effective_custom_kind();
    if custom_kind.is_some() && !auto_registered_catalogue {
        // Any stored connection under this provider id: a sibling
        // account, or this connection itself on an edit.
        let existing = state
            .provider_connections
            .with_connections(|conns| conns.iter().any(|other| other.provider == conn.provider));
        if !existing {
            let slug = crate::registry::short_provider_slug(&conn.provider);
            crate::server::provider_prefixes::validate_prefix_shape(slug)
                .map_err(|e| format!("custom provider id is not a short slug: {e}"))?;
            if !crate::registry::is_compatible_id(&conn.provider)
                && (crate::server::provider_prefixes::is_reserved(&conn.provider)
                    || crate::server::provider_prefixes::catalogue_collision(&conn.provider)
                    || crate::registry::resolve_provider_alias(&conn.provider).is_some())
            {
                return Err(format!(
                    "custom provider id '{}' collides with a catalogue provider, alias or reserved name; pick another slug",
                    conn.provider
                ));
            }
            let live_collision = state.provider_connections.with_connections(|conns| {
                conns.iter().any(|other| {
                    other.provider != conn.provider
                        && (other.provider == slug
                            || (crate::registry::legacy_custom_kind(&other.provider).is_some()
                                && crate::registry::short_provider_slug(&other.provider)
                                    == slug))
                })
            }) || state
                .provider_prefixes
                .overrides()
                .iter()
                .any(|(owner, prefix)| {
                    owner != &conn.provider
                        && (prefix == slug || prefix == &conn.provider)
                });
            if live_collision {
                return Err(format!(
                    "custom provider id '{}' collides with an existing provider or its prefix; pick another slug",
                    conn.provider
                ));
            }
        }
    }
    if custom_kind.is_some() {
        if let Some(base) = conn.base_url.as_deref() {
            if !crate::config::is_usable_base_url(base) {
                return Err(format!(
                    "connection '{}' has an unusable baseUrl '{base}': placeholder or example hosts are rejected for {} endpoints",
                    conn.id, conn.provider
                ));
            }
        }
    }
    if custom_kind.is_some() && !auto_registered_catalogue {
        let mut models = conn.model_list.clone();
        models.extend(conn.synced_models.clone());
        state.registry.register_dynamic_with(
            &conn.provider,
            conn.base_url.clone(),
            conn.api_type.clone(),
            conn.chat_path.clone(),
            models,
            crate::registry::DynamicFlags {
                requires_plain_string_content: conn.requires_plain_string_content,
                custom_kind,
            },
        );
    }

    // Credential shape gate: an enabled account that can never serve
    // must not save as if it could. Empty key, no-credential OAuth and
    // an api_key on an OAuth provider all saved enabled before and
    // only failed at chat time. Disabled drafts may still be stored
    // stepwise; keyless/local/free-lane accounts are explicit
    // exceptions. A stored row already in the same shape grandfathers
    // (rename/sync of a legacy row must not brick), but enabling it,
    // stripping its credential, or adding a new api_key to an OAuth
    // provider is a fresh write and is judged.
    {
        let entry = state.registry.get(&conn.provider);
        let oauth_provider = crate::oauth::is_subscription_provider(&conn.provider)
            || entry
                .as_ref()
                .is_some_and(|e| e.auth_type == crate::registry::AuthType::Oauth);
        let has_key = conn
            .api_key
            .as_deref()
            .is_some_and(crate::config::is_usable_api_key);
        let stored = state.provider_connections.get(&conn.id);
        let same_stored_shape = stored.as_ref().is_some_and(|old| {
            old.provider == conn.provider
                && old.api_key == conn.api_key
                && crate::oauth::has_oauth_token(&old.oauth)
                    == crate::oauth::has_oauth_token(&conn.oauth)
        });
        // Enabling a stored draft is a fresh judgement; disabling or
        // renaming a legacy row is not.
        let grandfathered = same_stored_shape
            && stored.as_ref().is_some_and(|old| old.enabled || !conn.enabled);
        if oauth_provider && has_key && !same_stored_shape {
            return Err(format!(
                "provider '{}' authenticates with OAuth, not an API key: remove api_key and store OAuth tokens instead (there is no dashboard sign-in flow yet; import or paste tokens via the API)",
                conn.provider
            ));
        }
        if conn.enabled && !grandfathered {
            let has_oauth = crate::oauth::has_oauth_credential(conn);
            let keyless = entry.as_ref().is_some_and(|e| {
                e.auth_type == crate::registry::AuthType::Local || e.is_local
            }) || conn
                .base_url
                .as_deref()
                .is_some_and(crate::registry::is_local_hostname)
                || (conn.free_lane_account
                    && crate::opencode_free::is_free_lane_provider(&conn.provider))
                || crate::free_catalog::baseline()
                    .providers
                    .iter()
                    .any(|p| p.id == conn.provider && p.auth_type == "none");
            if crate::oauth::has_oauth_token(&conn.oauth)
                && !oauth_provider
                && conn.oauth.token_url().is_none()
            {
                return Err(format!(
                    "connection '{}' stores OAuth tokens but no token endpoint: set oauth.providerSpecificData.tokenUrl (and clientId) so the token can refresh, or remove the tokens",
                    conn.id
                ));
            }
            if !has_key && !has_oauth && !keyless {
                return Err(if oauth_provider {
                    format!(
                        "provider '{}' needs OAuth tokens before it can be enabled: import or paste access/refresh tokens, or save it disabled (there is no dashboard sign-in flow yet)",
                        conn.provider
                    )
                } else {
                    format!(
                        "provider '{}' needs an API key before it can be enabled: add a key, or save it disabled as a draft",
                        conn.provider
                    )
                });
            }
        }
    }
    if conn.api_key.is_some() || conn.base_url.is_some() {
        let cred = crate::config::ProviderCredentials {
            api_key: conn.api_key.clone(),
            base_url: conn.base_url.clone(),
            api_type: conn.api_type.clone(),
            force_responses_upstream: conn.force_responses_upstream,
            chat_path: conn.chat_path.clone(),
            model_list: [conn.model_list.clone(), conn.synced_models.clone()].concat(),
            enabled: Some(conn.enabled),
            requires_plain_string_content: conn.requires_plain_string_content,
            allow_internal: conn.allow_internal,
        };
        state
            .credentials_overlay
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(conn.provider.clone(), cred);
    }
    Ok(())
}

/// Rebuild one provider's account pool from the connection store.
///
/// Requests draw their credential from this pool, so it has to follow every
/// create/update/delete — otherwise a newly added account stays invisible until
/// the next restart.
/// Parsed `POST /v1/provider-connections/batch-models-visibility` body.
struct BatchVisibilityRequest {
    hide: bool,
    models: Vec<String>,
    selector: BatchVisibilitySelector,
}

fn parse_batch_visibility(body: &Value) -> Result<BatchVisibilityRequest, String> {
    let object = body
        .as_object()
        .ok_or_else(|| "body must be a JSON object".to_string())?;
    // Action: `action: "hide"|"show"` or `hidden: true|false`; both
    // present must agree.
    let from_action = match object.get("action") {
        None => None,
        Some(Value::String(action)) => match action.trim().to_ascii_lowercase().as_str() {
            "hide" => Some(true),
            "show" => Some(false),
            other => {
                return Err(format!(
                    "action must be \"hide\" or \"show\", got \"{other}\""
                ))
            }
        },
        Some(other) => return Err(format!("action must be a string, got {other}")),
    };
    let from_hidden = match object.get("hidden") {
        None => None,
        Some(Value::Bool(hidden)) => Some(*hidden),
        Some(other) => return Err(format!("hidden must be a boolean, got {other}")),
    };
    let hide = match (from_action, from_hidden) {
        (Some(a), Some(b)) if a != b => {
            return Err("action and hidden disagree".to_string());
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => {
            return Err("action (\"hide\"|\"show\") or hidden (bool) is required".to_string());
        }
    };
    let models_raw = object
        .get("models")
        .or_else(|| object.get("model_ids"))
        .or_else(|| object.get("modelIds"))
        .and_then(Value::as_array)
        .ok_or_else(|| "models must be an array of model ids".to_string())?;
    if models_raw.is_empty() || models_raw.len() > 500 {
        return Err("models must contain 1..=500 model ids".to_string());
    }
    let mut models: Vec<String> = Vec::new();
    for model in models_raw {
        let model = model
            .as_str()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .ok_or_else(|| "every model id must be a non-empty string".to_string())?;
        if model.chars().count() > 200 {
            return Err(format!("model id '{model}' exceeds 200 characters"));
        }
        if !models.iter().any(|seen| seen == model) {
            models.push(model.to_string());
        }
    }
    // Exactly one selector.
    let connection_ids = object
        .get("connection_ids")
        .or_else(|| object.get("connectionIds"));
    let provider = object.get("provider");
    let all = object.get("all").and_then(Value::as_bool).unwrap_or(false);
    let selectors = usize::from(connection_ids.is_some())
        + usize::from(provider.is_some())
        + usize::from(all);
    if selectors != 1 {
        return Err(
            "exactly one selector is required: connection_ids, provider, or all: true"
                .to_string(),
        );
    }
    let selector = if all {
        BatchVisibilitySelector::All
    } else if let Some(provider) = provider {
        let provider = provider
            .as_str()
            .map(str::trim)
            .filter(|provider| !provider.is_empty())
            .ok_or_else(|| "provider must be a non-empty string".to_string())?;
        BatchVisibilitySelector::Provider(provider.to_string())
    } else {
        let ids = connection_ids
            .and_then(Value::as_array)
            .ok_or_else(|| "connection_ids must be an array of connection ids".to_string())?;
        if ids.is_empty() || ids.len() > 1000 {
            return Err("connection_ids must contain 1..=1000 ids".to_string());
        }
        let mut deduped: Vec<String> = Vec::new();
        for id in ids {
            let id = id
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "every connection id must be a non-empty string".to_string())?;
            if !deduped.iter().any(|seen| seen == id) {
                deduped.push(id.to_string());
            }
        }
        BatchVisibilitySelector::Connections(deduped)
    };
    Ok(BatchVisibilityRequest { hide, models, selector })
}

/// `POST /v1/provider-connections/batch-models-visibility` — hide or show
/// models across many connections in one validated, single-persist
/// update (instead of one PATCH per connection). Management-gated.
/// Body: `{action: "hide"|"show"}` (or `hidden: bool`), `models: [...]`,
/// and exactly one selector: `connection_ids: [...]`, `provider: "..."`
/// (all stored connections of that provider, disabled included), or
/// `all: true`. Unknown connection / provider with no connections is a
/// 404 and writes nothing; malformed input is a 400 and writes nothing.
pub async fn provider_connections_batch_models_visibility(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = gate_apply_lock();
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(e) => {
            return crate::errors::ApiError::new(400, crate::plain_json_error(&e)).into();
        }
    };
    let request = match parse_batch_visibility(&body) {
        Ok(request) => request,
        Err(message) => return crate::errors::ApiError::new(400, message).into(),
    };
    // Batch visibility mutates every matched connection: an admin key
    // must not hide/show models on an internal-opted-in connection it
    // could not PATCH. Only connections whose mask would actually
    // change count, so an all:true no-op over a local provider does
    // not block unrelated admin automation.
    for conn in state.provider_connections.all_unmasked() {
        let matched = match &request.selector {
            BatchVisibilitySelector::All => true,
            BatchVisibilitySelector::Provider(provider) => &conn.provider == provider,
            BatchVisibilitySelector::Connections(ids) => ids.iter().any(|id| id == &conn.id),
        };
        let would_change = request.models.iter().any(|model| {
            conn.hidden_models.contains(model) != request.hide
        });
        if matched && would_change {
            if let Err(e) = internal_connection_mutation_gate(&state, &headers, &conn) {
                return e.into();
            }
            if let Err(e) = designated_connection_mutation_gate(&state, &headers, &conn) {
                return e.into();
            }
        }
    }
    let outcomes = match state.provider_connections.batch_models_visibility(
        request.hide,
        &request.models,
        &request.selector,
    ) {
        Ok(outcomes) => outcomes,
        Err(BatchVisibilityError::UnknownConnection(id)) => {
            return crate::errors::ApiError::new(
                404,
                format!("connection '{id}' not found; nothing was changed"),
            )
            .into();
        }
        Err(BatchVisibilityError::NoProviderConnections(provider)) => {
            return crate::errors::ApiError::new(
                404,
                format!("provider '{provider}' has no stored connections; nothing was changed"),
            )
            .into();
        }
        Err(BatchVisibilityError::Persist(message)) => {
            return crate::errors::ApiError::new(500, message).into();
        }
    };
    let connections_updated = outcomes.iter().filter(|o| o.entries_changed > 0).count();
    let entries_changed: usize = outcomes.iter().map(|o| o.entries_changed).sum();
    let mut providers: Vec<String> = Vec::new();
    for outcome in &outcomes {
        if outcome.entries_changed > 0 && !providers.contains(&outcome.provider) {
            providers.push(outcome.provider.clone());
        }
    }
    for provider in &providers {
        refresh_account_pool(&state, provider);
    }
    state.audit(
        "provider_connection.batch_models_visibility",
        format!(
            "action={} models={} connections_matched={} connections_updated={} entries_changed={}",
            if request.hide { "hide" } else { "show" },
            request.models.len(),
            outcomes.len(),
            connections_updated,
            entries_changed,
        ),
        true,
    );
    axum::Json(json!({
        "action": if request.hide { "hide" } else { "show" },
        "hidden": request.hide,
        "connections_matched": outcomes.len(),
        "connections_updated": connections_updated,
        "models_requested": request.models.len(),
        "entries_changed": entries_changed,
        "results": outcomes.iter().map(|outcome| json!({
            "connection_id": outcome.connection_id,
            "provider": outcome.provider,
            "hidden_models": outcome.hidden_models,
            "changed": outcome.entries_changed > 0,
            "entries_changed": outcome.entries_changed,
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

pub fn refresh_account_pool(state: &Arc<AppState>, provider: &str) {
    let accounts: Vec<crate::state::AccountCredential> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .filter(|c| c.enabled && c.provider == provider)
        .map(|c| crate::state::AccountCredential {
            connection_id: c.id,
            name: c.name,
            api_key: c.api_key,
            base_url: if crate::registry::is_cloudflare_ai(&c.provider) {
                crate::registry::cloudflare_ai_base(c.base_url.as_deref(), c.account_id.as_deref())
                    .or(c.base_url)
            } else {
                c.base_url
            },
            api_type: c.api_type,
            force_responses_upstream: c.force_responses_upstream,
            chat_path: c.chat_path.clone(),
            proxy_url: c.proxy_url,
            free_lane_account: c.free_lane_account,
        })
        .collect();
    state.refresh_account_pool(provider, accounts);
}

/// `POST /v1/provider-connections/reorder` — set one provider's account
/// priority order. Body: `{provider, connection_ids}` (or `connectionIds`),
/// an exact permutation of the provider's current connection ids. Stamps
/// priorities 1..=n, persists, and refreshes the live pool so selection,
/// rotation order and the provider overlay all follow the new order.
/// Priority is a bounded preference in smart selection, not strict
/// failover: cooling/quota/auth hard filters and cache affinity still win.
pub async fn provider_connections_reorder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = gate_apply_lock();
    let body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let Some(provider) = body
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return crate::errors::ApiError::new(400, "missing required field: provider").into();
    };
    let Some(ids) = body
        .get("connection_ids")
        .or_else(|| body.get("connectionIds"))
        .and_then(|v| v.as_array())
    else {
        return crate::errors::ApiError::new(
            400,
            "missing required field: connection_ids (array of connection ids in priority order)",
        )
        .into();
    };
    let mut connection_ids: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(id) = id.as_str().map(str::trim).filter(|id| !id.is_empty()) else {
            return crate::errors::ApiError::new(
                400,
                "connection_ids must contain only non-empty strings",
            )
            .into();
        };
        connection_ids.push(id.to_string());
    }
    // Reorder rewrites file order and stamps priority on every row
    // of the provider: any designated row in it makes the whole
    // reorder operator-tier, no-op included (internal precedent).
    for conn in state
        .provider_connections
        .all_unmasked()
        .iter()
        .filter(|c| c.provider == provider)
    {
        if let Err(e) = internal_connection_mutation_gate(&state, &headers, conn) {
            return e.into();
        }
        if let Err(e) = designated_connection_mutation_gate(&state, &headers, conn) {
            return e.into();
        }
    }
    if let Err(e) = state.provider_connections.reorder(provider, &connection_ids) {
        state.audit(
            "provider_connection.reorder",
            format!("provider={provider} rejected: {e}"),
            false,
        );
        return crate::errors::ApiError::new(400, e).into();
    }
    state.audit(
        "provider_connection.reorder",
        format!("provider={provider} accounts={}", connection_ids.len()),
        true,
    );
    refresh_account_pool(&state, provider);
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "ok": true,
            "provider": provider,
            "connection_ids": connection_ids,
            "priorities": connection_ids.iter().enumerate().map(|(i, id)| {
                json!({"id": id, "priority": i + 1})
            }).collect::<Vec<_>>(),
        })),
    )
        .into_response()
}

/// `DELETE /v1/provider-connections/{id}` — remove; dynamic families are
/// unregistered from the live registry.
pub async fn provider_connections_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = gate_apply_lock();
    let Some(conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    if let Err(e) = internal_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    // Deleting a designated free-lane account destroys the
    // operator's lane account and its grandfathering; disabling is
    // the admin-automatable tightening, delete is operator-tier.
    if conn.free_lane_account {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "deleting a free-lane account",
        ) {
            return e.into();
        }
    }
    // Drop the account pin first: a dangling pin would silently arm
    // egress for whatever later reuses this id, and a clear failure
    // must abort the delete rather than strand it.
    if state.proxies.account_proxy(&id).is_some() {
        if let Err(e) = state.proxies.set_account_proxy(&id, None) {
            state.audit(
                "provider_connection.remove",
                format!("id={id} account pin clear failed: {e}"),
                false,
            );
            return crate::errors::ApiError::new(500, e).into();
        }
    }
    if let Err(e) = state.provider_connections.remove(&id) {
        state.audit("provider_connection.remove", format!("id={id} persist failed"), false);
        return crate::errors::ApiError::new(500, e).into();
    }
    state.audit("provider_connection.remove", format!("id={id}"), true);
    // A dynamic provider's registry entry is shared by every account on
    // it: unregister only when the last connection goes, or deleting
    // one key silently unroutes all its siblings until a restart.
    let siblings_remain = state
        .provider_connections
        .with_connections(|conns| conns.iter().any(|c| c.provider == conn.provider));
    if !siblings_remain
        && !crate::registry::static_registry()
            .iter()
            .any(|e| e.id == conn.provider)
    {
        state.registry.unregister(&conn.provider);
    }
    state
        .circuits
        .clear_account_verdict(&format!("{}#{}", conn.provider, conn.id));
    refresh_account_pool(&state, &conn.provider);
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({"ok": true, "id": id})),
    )
        .into_response()
}

/// Model id a probe should use: the connection's own list first, then the
/// registry defaults (e.g. openrouter's `auto` — strict upstreams reject the
/// generic bare fallback), then a model the upstream actually published, then a
/// last-resort bare id.
fn probe_model(
    conn: &crate::server::providers_admin::ProviderConnection,
    entry: &crate::registry::RegistryEntry,
) -> Option<String> {
    // An explicit per-connection model always wins, then the registry default.
    // The public Go directory is *not* an entitlement list (a subscription key
    // can use ids it does not publish), so it must not narrow this choice.
    if let Some(saved) = conn
        .model_list
        .iter()
        .find(|m| !conn.hidden_models.contains(m) && !is_retired_probe_model(&entry.id, m))
        .cloned()
    {
        // An imported OpenRouter list headed by the paid `auto` router
        // probes as 402 on free-only keys; test the free router instead.
        if entry.id == "openrouter" && saved == "auto" {
            return Some("openrouter/free".to_string());
        }
        return Some(saved);
    }
    // Registry defaults the baseline marks discontinued are skipped:
    // the flag may only mean the free offer died, but choosing such an
    // id as the probe is where a healthy key gets reported broken.
    // The caller asks the upstream's models listing instead.
    if let Some(default) = entry
        .default_models
        .iter()
        .find(|m| {
            !conn.hidden_models.contains(m)
                && !is_retired_probe_model(&entry.id, m)
                && !crate::free_catalog::baseline_discontinued(&entry.id, m)
        })
        .cloned()
    {
        return Some(default);
    }
    // A custom `openai-compatible-*` endpoint has no registry defaults, yet the
    // connection itself knows which ids the upstream serves (from `/models`).
    // Probing with a hardcoded id the upstream never heard of reports a failure
    // that says nothing about the credential — e.g. a chained gateway rejects
    // `gpt-4o-mini` with 403/404 while every synced model works.
    if let Some(synced) = conn
        .synced_models
        .iter()
        .find(|m| !conn.hidden_models.contains(m) && !is_retired_probe_model(&entry.id, m))
        .cloned()
    {
        return Some(synced);
    }
    // Zero-model registry entries (66/169) and all-discontinued seed
    // lists land here. There is no honest hardcoded fallback: the old
    // `gpt-4o-mini` guess reported healthy keys on together/fireworks/
    // siliconflow/doubao as broken. `None` tells the caller to ask the
    // models listing first, and to say "not proven" if that fails.
    None
}


/// Models upstream has retired: probing one reports a healthy key as
/// broken (Groq retired its Llama 3.1/3.3 chat ids; imported model lists
/// still head with them). Skipped when choosing a probe model; an
/// explicit per-model test still tests exactly what was asked.
pub(crate) fn is_retired_probe_model(provider: &str, model: &str) -> bool {
    provider == "groq"
        && matches!(
            model,
            "llama-3.1-8b-instant"
                | "llama-3.3-70b-versatile"
                | "llama-3.1-70b-versatile"
                | "llama3-8b-8192"
                | "llama3-70b-8192"
                | "mixtral-8x7b-32768"
                | "gemma2-9b-it"
        )
}

/// Model ids a chat probe must never pick: embedding/rerank/audio/
/// image models answer chat probes with 400/404 that says nothing
/// about the key.
fn is_nonchat_probe_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    [
        "embed", "rerank", "whisper", "tts", "dall-e", "stable-diffusion",
        "flux", "moderation", "transcri", "speech",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

/// Failure class for a test verdict. `permanent` is the auto-hide set
/// Pedro chose: 404/401/403/billing. 429 and transient network/5xx
/// stay visible; a 403 security-policy egress block is not a key
/// rejection and must never hide a model.
pub(crate) fn classify_test_failure(status: Option<u16>, detail: &str) -> &'static str {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("key not proven") {
        return "not_proven";
    }
    // Egress/region/WAF blocks say where the request left from, not
    // that the model or key is gone: never auto-hide. Specific
    // phrases only — a bare 403 stays permanent per Pedro's set.
    if lower.contains("security policy")
        || lower.contains("egress_blocked")
        || lower.contains("unsupported_country")
        || lower.contains("country_not_supported")
        || lower.contains("region_not_supported")
        || lower.contains("not available in your country")
        || lower.contains("not available in your region")
        || lower.contains("error 1010")
        || lower.contains("error 1020")
        || lower.contains("attention required")
        || lower.contains("blocked by firewall")
        || lower.contains("freetiererror")
    {
        return "egress_blocked";
    }
    // Quota wording on a 403 is a rate limit wearing a 403: stays
    // visible like a 429. Terminal billing phrases below still hide.
    if matches!(status, Some(403))
        && (lower.contains("quota exceeded")
            || lower.contains("rate limit")
            || lower.contains("too many requests"))
        && !lower.contains("insufficient credits")
        && !lower.contains("credits exhausted")
    {
        return "rate_limited";
    }
    match status {
        Some(429) => "rate_limited",
        Some(401) | Some(402) | Some(403) | Some(404) | Some(410) => "permanent",
        Some(500..=599) => "transient",
        _ if lower.contains("insufficient credits")
            || lower.contains("credits exhausted")
            || lower.contains("insufficient_quota")
            || lower.contains("payment required")
            || lower.contains("billing") =>
        {
            "permanent"
        }
        _ if lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("network")
            || lower.contains("connection") =>
        {
            "transient"
        }
        _ => "unknown",
    }
}

/// HTTP status embedded in a probe detail (`HTTP 404: ...`).
pub(crate) fn status_from_detail(detail: &str) -> Option<u16> {
    detail
        .strip_prefix("HTTP ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|code| code.trim().parse::<u16>().ok())
}

/// Models-listing URL for one connection, or `None` when the provider
/// has no listing to ask (search/fetch APIs). Cloudflare Workers AI
/// has no OpenAI-style `GET /ai/v1/models` — it answers 7001 "GET not
/// supported for requested URI"; its catalogue is
/// `GET /accounts/{id}/ai/models/search`.
pub(crate) fn models_listing_url(
    conn: &crate::server::providers_admin::ProviderConnection,
    base: &str,
) -> Option<String> {
    if crate::registry::is_cloudflare_ai(&conn.provider) {
        let normalized =
            crate::registry::cloudflare_ai_base(Some(base), conn.account_id.as_deref())?;
        let account = normalized.split("/accounts/").nth(1)?.split('/').next()?;
        return Some(format!(
            "https://api.cloudflare.com/client/v4/accounts/{account}/ai/models/search?per_page=100&page=1"
        ));
    }
    if crate::search::SearchKind::resolve(
        conn.search_provider.as_deref(),
        &conn.provider,
        Some(base),
    )
    .is_some()
    {
        return None;
    }
    Some(models_url_for(base))
}

/// Credentials a probe must use: the tested connection's own key, and its
/// own base or the provider default base. The key never falls back to the
/// overlay/config credential — probing a keyless/free connection with
/// another account's paid key would report that account's verdict (and
/// spend its quota) for this connection.
pub(crate) fn connection_probe_creds(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
) -> (Option<String>, Option<String>) {
    let key = conn
        .api_key
        .clone()
        .filter(|k| crate::config::is_usable_api_key(k));
    // Own base or provider config/registry default, never the overlay
    // base naming a sibling account.
    // Cloudflare without a resolvable account id has no dialable
    // base: falling through to the raw/placeholder base would dial
    // `{account_id}` or the accounts root.
    if crate::registry::is_cloudflare_ai(&conn.provider) {
        let base =
            crate::registry::cloudflare_ai_base(conn.base_url.as_deref(), conn.account_id.as_deref());
        return (key, base);
    }
    let base = None
    .or_else(|| conn
        .base_url
        .clone()
        .filter(|b| !b.trim().is_empty()))
        .or_else(|| {
            let compatible = state
                .registry
                .get(&conn.provider)
                .is_some_and(|e| e.is_compatible);
            if compatible {
                None
            } else {
                state.config.base_url_for(&state.registry, &conn.provider)
            }
        });
    (key, base)
}

/// Models-listing URL for a connection's upstream (parity: the original's
/// per-provider discovery in `[id]/models/route.ts`, reduced to the three
/// listable wire formats). Returns `None` when the base cannot yield one.
pub(crate) fn models_url_for(base: &str) -> String {
    // Shared root derivation with chat/aux (see executor::api_root):
    // truncating at the first `/v1/` dropped tenant segments and made
    // the listing disagree with the chat URL for the same base.
    format!("{}/models", crate::upstream::executor::api_root(base))
}

fn positive_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    value.and_then(|v| v.as_i64()).filter(|v| *v > 0)
}

fn metadata_from_model(
    format: crate::registry::ProviderFormat,
    value: &serde_json::Value,
) -> crate::registry::ModelMetadata {
    let limit = value.get("limit");
    let context_window = positive_i64(value.get("contextLength"))
        .or_else(|| positive_i64(value.get("contextWindow")))
        .or_else(|| positive_i64(value.get("context_window")))
        .or_else(|| positive_i64(value.get("context_length")))
        .or_else(|| positive_i64(value.get("max_input_tokens")))
        .or_else(|| positive_i64(value.get("inputTokenLimit")))
        .or_else(|| positive_i64(limit.and_then(|v| v.get("context"))));
    let max_output_tokens = positive_i64(value.get("maxOutputTokens"))
        .or_else(|| positive_i64(value.get("max_output_tokens")))
        .or_else(|| positive_i64(value.get("maxTokens")))
        .or_else(|| positive_i64(value.get("max_tokens")))
        .or_else(|| positive_i64(value.get("outputTokenLimit")))
        .or_else(|| positive_i64(limit.and_then(|v| v.get("output"))))
        .or_else(|| positive_i64(value.pointer("/top_provider/max_completion_tokens")));
    let string_list = |value: Option<&serde_json::Value>| -> Option<Vec<String>> {
        value
            .and_then(|v| v.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty())
    };
    // `modalities` is a flat list on some listings and an
    // `{input: [...], output: [...]}` object on models.dev-shaped ones;
    // OpenRouter nests both under `architecture`.
    let input = string_list(value.get("input"))
        .or_else(|| string_list(value.get("modalities")))
        .or_else(|| string_list(value.pointer("/modalities/input")))
        .or_else(|| string_list(value.pointer("/architecture/input_modalities")));
    let output = string_list(value.get("output"))
        .or_else(|| string_list(value.pointer("/modalities/output")))
        .or_else(|| string_list(value.pointer("/architecture/output_modalities")));
    let supports_vision = value
        .get("supportsVision")
        .or_else(|| value.get("supports_vision"))
        .and_then(|v| v.as_bool())
        .or_else(|| {
            input
                .as_ref()
                .map(|values| values.iter().any(|v| v == "image"))
        });
    let supports_pdf = value
        .get("supportsPdf")
        .or_else(|| value.get("supports_pdf"))
        .and_then(|v| v.as_bool())
        .or_else(|| {
            input
                .as_ref()
                .map(|values| values.iter().any(|v| v == "pdf"))
        });
    let supports_reasoning = value
        .get("supportsReasoning")
        .or_else(|| value.get("supports_reasoning"))
        .or_else(|| value.get("reasoning"))
        .and_then(|v| v.as_bool());
    let reasoning_efforts = value
        .get("reasoningEfforts")
        .or_else(|| value.get("reasoning_efforts"))
        .or_else(|| value.get("thinkingLevels"))
        .and_then(|v| {
            v.as_object()
                .map(|map| map.keys().cloned().collect())
                .or_else(|| {
                    v.as_array().map(|values| {
                        values
                            .iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                })
        });
    // Tool/structured flags: explicit booleans first (models.dev
    // `tool_call`/`structured_output`, camelCase dashboard spellings),
    // else OpenRouter-style `supported_parameters` — a declared list
    // that omits `tools` is a provider saying "no", so absence inside
    // a present list is `Some(false)`, while no list at all is unknown.
    let supported = string_list(value.get("supported_parameters"));
    let supports_tools = value
        .get("supportsTools")
        .or_else(|| value.get("supports_tools"))
        .or_else(|| value.get("tool_call"))
        .or_else(|| value.get("toolCall"))
        .and_then(|v| v.as_bool())
        .or_else(|| {
            supported
                .as_ref()
                .map(|params| params.iter().any(|p| p == "tools" || p == "tool_choice"))
        });
    let supports_structured_output = value
        .get("supportsStructuredOutput")
        .or_else(|| value.get("supports_structured_output"))
        .or_else(|| value.get("structured_output"))
        .or_else(|| value.get("structuredOutput"))
        .and_then(|v| v.as_bool())
        .or_else(|| {
            supported.as_ref().map(|params| {
                params
                    .iter()
                    .any(|p| p == "structured_outputs" || p == "response_format")
            })
        });
    let wire_format = value
        .get("api")
        .or_else(|| value.get("format"))
        .or_else(|| value.get("wire_format"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let _ = format;
    crate::registry::ModelMetadata {
        format: wire_format,
        context_window,
        max_output_tokens,
        input,
        supports_vision,
        supports_pdf,
        supports_reasoning,
        reasoning_efforts,
        output,
        supports_tools,
        supports_structured_output,
        kind: value
            .get("kind")
            .or_else(|| value.get("type"))
            .or_else(|| value.get("category"))
            .and_then(|v| v.as_str())
            .map(|v| v.to_ascii_lowercase()),
    }
}

/// Parse ids and the optional capability records returned by `/models`.
pub(crate) fn parse_models_list_with_metadata(
    format: crate::registry::ProviderFormat,
    body: &serde_json::Value,
) -> (
    Vec<String>,
    std::collections::HashMap<String, crate::registry::ModelMetadata>,
) {
    let mut metadata = std::collections::HashMap::new();
    if format == crate::registry::ProviderFormat::Gemini {
        let models: Vec<(String, serde_json::Value)> = body
            .get("models")
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        let name = m.get("name").and_then(|n| n.as_str())?;
                        Some((
                            name.strip_prefix("models/").unwrap_or(name).to_string(),
                            m.clone(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ids = models
            .iter()
            .map(|(id, value)| {
                metadata.insert(id.clone(), metadata_from_model(format, value));
                id.clone()
            })
            .collect();
        return (ids, metadata);
    }
    // Cloudflare model catalogue: `{result:[{name, task:{name},
    // properties:[...]}]}`. Only chat-capable tasks belong in the
    // synced chat roster; embedding/image/audio models would pollute
    // routing and the Available Models list.
    if let Some(result) = body.get("result").and_then(|r| r.as_array()) {
        if result.iter().any(|m| m.get("name").is_some()) {
            let models: Vec<(String, serde_json::Value)> = result
                .iter()
                .filter_map(|m| {
                    let name = m.get("name")?.as_str()?.to_string();
                    let task = m
                        .pointer("/task/name")
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    // Fail closed: unknown/missing task is not chat, and
                    // System One decision/extraction models are labelled
                    // Text Generation by CF but cannot serve chat.
                    if crate::registry::cloudflare_system_one_kind(&name).is_some()
                        || !matches!(task, "Text Generation" | "Image-to-Text")
                    {
                        return None;
                    }
                    Some((name, m.clone()))
                })
                .collect();
            let ids = models
                .iter()
                .map(|(id, value)| {
                    let mut meta = metadata_from_model(format, value);
                    // CF properties are authoritative stated capabilities;
                    // parse them instead of discarding everything but ctx.
                    if let Some(props) = value.get("properties").and_then(|p| p.as_array()) {
                        let has = |id: &str| {
                            props.iter().any(|prop| {
                                prop.get("property_id").and_then(|v| v.as_str()) == Some(id)
                                    && !matches!(prop.get("value"), Some(serde_json::Value::Bool(false)))
                                    && prop.get("value").and_then(|v| v.as_str()) != Some("false")
                            })
                        };
                        if meta.supports_tools.is_none() {
                            meta.supports_tools = Some(has("function_calling"));
                        }
                        if has("vision") {
                            meta.supports_vision = Some(true);
                        }
                        if has("reasoning") {
                            meta.supports_reasoning = Some(true);
                        }
                    }
                    let task = value.pointer("/task/name").and_then(|t| t.as_str()).unwrap_or("");
                    if meta.kind.is_none() {
                        meta.kind = crate::registry::known_model_kind("cloudflare-ai", id)
                            .or_else(|| Some(if task == "Image-to-Text" { "image-to-text".into() } else { "chat".into() }));
                    }
                    if meta.output.is_none() {
                        meta.output = Some(vec!["text".into()]);
                    }
                    if task == "Image-to-Text" && meta.input.is_none() {
                        meta.input = Some(vec!["text".into(), "image".into()]);
                        meta.supports_vision = Some(true);
                    }
                    if meta.context_window.is_none() {
                        meta.context_window = value
                            .get("properties")
                            .and_then(|p| p.as_array())
                            .and_then(|props| {
                                props.iter().find(|prop| {
                                    prop.get("property_id").and_then(|v| v.as_str())
                                        == Some("context_window")
                                })
                            })
                            .and_then(|prop| prop.get("value"))
                            .and_then(|v| {
                                v.as_i64()
                                    .or_else(|| v.as_str().and_then(|t| t.parse().ok()))
                            })
                            .filter(|n| *n > 0);
                    }
                    metadata.insert(id.clone(), meta);
                    id.clone()
                })
                .collect();
            return (ids, metadata);
        }
    }
    let models: Vec<(String, serde_json::Value)> = body
        .get("data")
        .and_then(|d| d.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| Some((m.get("id")?.as_str()?.to_string(), m.clone())))
                .collect()
        })
        .unwrap_or_default();
    let ids = models
        .iter()
        .map(|(id, value)| {
            metadata.insert(id.clone(), metadata_from_model(format, value));
            id.clone()
        })
        .collect();
    (ids, metadata)
}

/// Batch/test-all probe: a key test (auth/quota/models, no
/// inference) — testing every account must not spend a completion
/// per account or fail on a retired default model.
pub async fn probe_connection(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
) -> (bool, u64, String, &'static str) {
    let Some(entry) = state.registry.get(&conn.provider) else {
        return (
            false,
            0,
            format!("unknown provider '{}'; key not proven", conn.provider),
            "inconclusive",
        );
    };
    let outcome = test_key_connection(state, conn, &entry).await;
    (outcome.ok, outcome.latency_ms, outcome.detail, outcome.verdict)
}

fn probe_wire_entry(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    entry: &crate::registry::RegistryEntry,
) -> (crate::registry::RegistryEntry, crate::registry::ProviderFormat) {
    let format = state.format_for_model(provider, model);
    let mut wire_entry = entry.clone();
    wire_entry.format = format;
    (wire_entry, format)
}

/// Token budget for a probe.
///
/// A probe answers one question — "are the credential, the base URL and the
/// request shape accepted?" — so it must not be starved of budget. Reasoning
/// models spend their whole allowance on hidden thinking before emitting any
/// text: with `max_tokens: 1` such a model returns an empty `content`, and an
/// upstream gateway that (correctly) treats an empty answer as a failed
/// candidate turns the probe into `502 upstream returned empty content`. The
/// probe then reports a broken connection that is in fact healthy.
const PROBE_MAX_TOKENS: u32 = 256;

/// Token budget for the split-button "Test with message" (Pedro
/// 2026-12-22): exactly one output token on the model the operator
/// picked. The direct upstream answer is judged on status/shape, so
/// a reasoning model spending that token on hidden thinking still
/// proves the key on a 2xx; generic probe surfaces keep
/// `PROBE_MAX_TOKENS` above.
pub(crate) const MESSAGE_TEST_MAX_TOKENS: u32 = 1;

fn probe_body(format: crate::registry::ProviderFormat, model: &str, max_tokens: u32) -> Value {
    match format {
        crate::registry::ProviderFormat::Claude => json!({
            "model": model, "stream": false, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "ping"}]
        }),
        crate::registry::ProviderFormat::Gemini => json!({
            "contents": [{"role": "user", "parts": [{"text": "ping"}]}],
            "generationConfig": {"maxOutputTokens": max_tokens}
        }),
        crate::registry::ProviderFormat::OpenAIResponses => json!({
            "model": model, "stream": false, "max_output_tokens": max_tokens,
            "input": "ping"
        }),
        crate::registry::ProviderFormat::OpenAI => json!({
            "model": model, "stream": false, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "ping"}]
        }),
    }
}

/// The one probe session a provider uses. Shared across its models on purpose:
/// a fresh `ses_` id per model is exactly what the upstream's session-admission
/// gate refuses once its egress quota is spent.
fn probe_session_seed(provider: &str) -> String {
    format!("probe:{provider}")
}

/// Dispatch one probe request through the resolved egress exit, so a probe
/// leaves through the same proxy a real request for this connection would.
async fn dispatch_probe(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    url: &str,
    headers: Vec<(String, String)>,
    payload: axum::body::Bytes,
    pinned_proxy: Option<&str>,
) -> Result<crate::upstream::executor::UpstreamResponse, crate::upstream::executor::UpstreamError> {
    let (exit, headers) = state
        .exit_for_egress(&conn.provider, &conn.id, pinned_proxy, url, None, headers)
        .map_err(|e| crate::upstream::executor::UpstreamError::Transport(e.message))?;
    state
        .upstream
        .execute_via(exit, url, reqwest::Method::POST, headers, Some(payload), 15_000)
        .await
}

/// Probe one connection with a chat ping, optionally pinned to a
/// specific model (parity: the original's per-model Test button).
pub async fn probe_connection_with_model(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    model_override: Option<String>,
) -> (bool, u64, String) {
    probe_connection_with_model_budget(state, conn, model_override, PROBE_MAX_TOKENS).await
}

/// Same probe with an explicit output-token budget. The test
/// endpoint's `mode:"message"` passes `MESSAGE_TEST_MAX_TOKENS` (1);
/// other probe surfaces keep the roomier generic budget.
pub async fn probe_connection_with_model_budget(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    model_override: Option<String>,
    max_tokens: u32,
) -> (bool, u64, String) {
    let entry = match state.registry.get(&conn.provider) {
        Some(e) => e,
        None => return (false, 0, format!("unknown provider '{}'", conn.provider)),
    };
    // Search/fetch providers have no chat endpoint: every probe
    // surface (Advanced probe, combo cascade, onboarding) must send
    // a minimal search, never a chat completion they 404.
    if let Some(kind) = crate::search::SearchKind::resolve(
        conn.search_provider.as_deref(),
        &conn.provider,
        conn.base_url.as_deref(),
    ) {
        let (ok, latency, detail, _status) =
            probe_search_connection(state, conn, kind).await;
        return (ok, latency, detail);
    }
    let model = match model_override
        .filter(|m| !m.trim().is_empty())
        .or_else(|| probe_model(conn, &entry))
    {
        Some(model) => model,
        None => {
            // No known model: ask the upstream what it serves before
            // probing anything. A listing failure is inconclusive
            // about the key, never a broken-key verdict.
            let (key, base) = connection_probe_creds(state, conn);
            let listed = match base {
                Some(base) => fetch_models_listing(state, conn, &entry, &base, key)
                    .await
                    .ok()
                    .and_then(|(models, _)| {
                        models.into_iter().find(|m| {
                            !conn.hidden_models.contains(m)
                                && !is_retired_probe_model(&entry.id, m)
                        })
                    }),
                None => None,
            };
            match listed {
                Some(model) => model,
                None => {
                    return (
                        false,
                        0,
                        format!(
                            "no known model for '{}' and its models listing named none; key not proven — sync models or pick a model to test",
                            conn.provider
                        ),
                    )
                }
            }
        }
    };
    let (wire_entry, wire_format) = probe_wire_entry(state, &conn.provider, &model, &entry);
    let mut body = probe_body(wire_format, &model, max_tokens);
    // The anonymous Zen lane answers only a streaming, agent-shaped body with
    // a canonical `ses_*` session. A probe that skips that contract gets
    // `403 FreeTierError`, a false alarm about the operator's connection.
    let free_lane = crate::opencode_free::is_free_lane_provider(&conn.provider)
        && crate::opencode_free::free_lane_eligible(&model, &conn.provider);
    if free_lane && !state.free_lane_enabled() {
        // A test message is egress like any other: the built-in lane does
        // not dial opencode.ai until the operator opts in.
        return (
            false,
            0,
            "built-in OpenCode free lane is disabled (opt-in required): enable free_lane.enabled in settings or set OMNIROUTE_OPENCODE_FREE_ENABLED=true"
                .to_string(),
        );
    }
    if free_lane {
        if let Some(wire) = crate::opencode_free::LaneWire::from_format(wire_format) {
            crate::opencode_free::apply_agent_shape(&mut body, &model, wire);
        }
    } else {
        sanitize_non_stream_probe_options(&mut body, wire_format);
    }

    let started = std::time::Instant::now();
    let (key, base) = connection_probe_creds(state, conn);
    // Same rule as chat dispatch: a configured free-lane URL is the
    // dial target unless the connection pins its own base.
    let base = if free_lane
        && conn.base_url.as_deref().is_none_or(|b| b.trim().is_empty())
    {
        crate::opencode_free::configured_chat_base(&state.config.opencode_free_url)
            .or(base)
    } else {
        base
    };
    let key = if free_lane {
        // Fence: only an operator-designated free account's key may ride
        // the client-shaped lane; any other connection probes anonymous.
        crate::opencode_free::lane_credential(
            conn.free_lane_account
                && state.config.opencode_free_credential_mode.uses_key(),
            key,
            crate::server::security::now_ms(),
        )
    } else {
        key
    };
    // The connection's own proxy wins; a free-lane probe otherwise leaves
    // through the configured pool exit for this connection.
    let pinned_proxy: Option<String> = conn
        .proxy_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| {
            if free_lane {
                crate::opencode_free_egress::ordered_pool_egresses(
                    &state.config,
                    &format!("probe:{}", conn.id),
                )
                .into_iter()
                .find_map(|egress| match egress {
                    crate::upstream::egress::Egress::HttpConnect { url }
                    | crate::upstream::egress::Egress::Socks5 { url }
                    | crate::upstream::egress::Egress::Socks5h { url } => Some(url),
                    crate::upstream::egress::Egress::Direct => None,
                })
            } else {
                None
            }
        });
    match crate::upstream::executor::build_upstream_request(
        &state.config,
        &state.registry,
        &wire_entry,
        &conn.provider,
        &model,
        free_lane,
        key,
        base,
    ) {
        Ok((url, mut headers)) => {
            let mut url = url;
            let mut session_used: Option<String> = None;
            if free_lane {
                if let Some(rehomed) = crate::opencode_free::inference_url(&url) {
                    url = rehomed;
                }
                if let Some(family) = crate::opencode_free::lane_url(&url) {
                    url = family;
                }
                let session = crate::opencode_free::session_for(
                    &probe_session_seed(&conn.provider),
                    crate::server::security::now_ms(),
                );
                crate::opencode_free::apply_lane_headers(&mut headers, &session);
                session_used = Some(session);
            }
            let payload = axum::body::Bytes::from(body.to_string());
            let r = dispatch_probe(
                state,
                conn,
                &url,
                headers.clone(),
                payload.clone(),
                pinned_proxy.as_deref(),
            )
            .await;
            let latency = started.elapsed().as_millis() as u64;
            match r {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if free_lane && (200..300).contains(&status) {
                        if let Some(session) = &session_used {
                            crate::opencode_free::note_session_success(&conn.provider, session);
                        }
                        drop(resp);
                        return (true, latency, "connection ok".to_string());
                    }
                    let retry_after_ms = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(crate::opencode_free_budget::parse_retry_after_ms);
                    let text = match if (200..300).contains(&status) {
                        resp.text_capped(crate::upstream::executor::MAX_SUCCESS_BODY_BYTES).await
                    } else {
                        resp.error_text().await
                    } {
                        Ok(text) => text,
                        Err(e) => return (false, latency, format!("body read failed: {e}")),
                    };
                    // A fresh probe session refused with a long Retry-After
                    // may be the session-admission gate: retry once on a
                    // warm session before reporting a false failure.
                    if free_lane
                        && status == 429
                        && state.config.opencode_free_session_fallback
                        && crate::opencode_free::is_free_usage_limit(status, &text)
                        && crate::opencode_free_budget::classify_quota_429(
                            retry_after_ms.unwrap_or(0),
                        ) == crate::opencode_free_budget::QuotaClass::Daily
                    {
                        let session = session_used.clone().unwrap_or_default();
                        if !crate::opencode_free::is_warm_session(&conn.provider, &session) {
                            if let Some(warm) =
                                crate::opencode_free::warm_session_for(&conn.provider)
                            {
                                let mut retry_headers = headers.clone();
                                crate::opencode_free::apply_lane_headers(
                                    &mut retry_headers,
                                    &warm,
                                );
                                let retry = dispatch_probe(
                                    state,
                                    conn,
                                    &url,
                                    retry_headers,
                                    payload.clone(),
                                    pinned_proxy.as_deref(),
                                )
                                .await;
                                let retry_latency = started.elapsed().as_millis() as u64;
                                return match retry {
                                    Ok(resp) => {
                                        let retry_status = resp.status().as_u16();
                                        if (200..300).contains(&retry_status) {
                                            drop(resp);
                                            let now = crate::server::security::now_ms();
                                            crate::opencode_free::note_session_admission_refusal(now);
                                            crate::opencode_free::rebind_session(
                                                &probe_session_seed(&conn.provider),
                                                &warm,
                                                now,
                                            );
                                            crate::opencode_free::note_session_success(
                                                &conn.provider,
                                                &warm,
                                            );
                                            (true, retry_latency, "connection ok".to_string())
                                        } else {
                                            let retry_text = match resp.error_text().await {
                                                Ok(text) => text,
                                                Err(e) => {
                                                    return (
                                                        false,
                                                        retry_latency,
                                                        format!("body read failed: {e}"),
                                                    )
                                                }
                                            };
                                            (
                                                false,
                                                retry_latency,
                                                format!(
                                                    "HTTP {retry_status}: {}",
                                                    retry_text.chars().take(2000).collect::<String>()
                                                ),
                                            )
                                        }
                                    }
                                    Err(error) => (false, retry_latency, error.to_string()),
                                };
                            }
                        }
                    }
                    let ok_flag = (200..300).contains(&status) && !text.contains("\"error\"");
                    if ok_flag {
                        (true, latency, "connection ok".to_string())
                    } else {
                        (
                            false,
                            latency,
                            format!(
                                "HTTP {status}: {}",
                                text.chars().take(2000).collect::<String>()
                            ),
                        )
                    }
                }
                Err(e) => (false, latency, e.to_string()),
            }
        }
        Err(e) => (false, 0, e.message),
    }
}

/// Drop stream-only options from a probe body: a probe always wants a JSON
/// answer it can inspect for a bare status.
fn sanitize_non_stream_probe_options(
    body: &mut serde_json::Value,
    _wire_format: crate::registry::ProviderFormat,
) {
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".to_string(), serde_json::Value::Bool(false));
    }
}

/// A manual test is a real upstream verdict for this account: success
/// clears a standing auth/credits verdict, a 401/403/402 sets one, so
/// the dashboard filters reflect the test the operator just ran. Every
/// test surface (single, batch, test-all) records through here — batch
/// results previously left health showing "passing" after failures.
/// A 403 "denied by security policy" is an egress-IP/region block at the
/// provider edge, not a key rejection, so it sets no auth verdict.
pub(crate) fn record_probe_verdict(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    ok: bool,
    detail: &str,
    auth_type: crate::registry::AuthType,
) {
    if !ok && classify_test_failure(status_from_detail(detail), detail) == "not_proven" {
        // Inconclusive is not a failure: health stays untouched.
        return;
    }
    let circuit_key = format!("{}#{}", conn.provider, conn.id);
    state.circuits.record_probe(&circuit_key, ok, detail);
    if ok {
        // A passing manual test restores the account: cooldown,
        // breaker, backoff and verdict all clear, not just the verdict.
        state.circuits.record_success(&circuit_key);
        // clear_account_verdict also drops the probe record; restore
        // the passing outcome so status can show tested-ok.
        state.circuits.record_probe(&circuit_key, true, detail);
        return;
    }
    if classify_test_failure(status_from_detail(detail), detail) == "egress_blocked" {
        return;
    }
    if let Some(status) = detail
        .strip_prefix("HTTP ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|code| code.trim().parse::<u16>().ok())
    {
        let kind = crate::errors::FailureKind::from_status(status);
        if matches!(
            kind,
            crate::errors::FailureKind::Auth | crate::errors::FailureKind::Payment
        ) {
            state
                .circuits
                .record_failure(&circuit_key, kind, false, auth_type);
        }
    }
}

/// Record a split-button/batch verdict on account health.
/// `valid_quota` records the probe without clearing the standing
/// cooldown/breaker (key valid, quota is not); `inconclusive`
/// records nothing (a 404 or public listing says nothing about
/// health); proven/key_bad go through `record_probe_verdict`.
pub(crate) fn record_test_verdict(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    ok: bool,
    detail: &str,
    verdict: &str,
    auth_type: crate::registry::AuthType,
) {
    match verdict {
        "valid_quota" => {
            state.circuits.record_probe(
                &format!("{}#{}", conn.provider, conn.id),
                false,
                detail,
            );
        }
        "inconclusive" => {}
        _ => record_probe_verdict(state, conn, ok, detail, auth_type),
    }
}

/// Cheap/free-first ordering key within a candidate tier: explicit
/// free ids, then small-model name hints, then original order.
fn probe_candidate_rank(model: &str) -> u8 {
    let lower = model.to_ascii_lowercase();
    if lower.contains(":free") || lower.ends_with("-free") || lower.contains("/free") {
        0
    } else if ["flash", "mini", "lite", "nano", "small", "haiku", "turbo"]
        .iter()
        .any(|hint| lower.contains(hint))
    {
        1
    } else {
        2
    }
}

/// One model the split-button picker can offer for "Test with
/// message", cheapest/free first. `free` is only claimed where the
/// catalog says keyless/permanent (or the id itself says `:free`);
/// credits/trial models are cheap to test but not labelled free.
#[derive(Clone, Debug)]
pub(crate) struct MessageTestCandidate {
    pub model: String,
    pub free: bool,
    pub source: &'static str,
}

pub(crate) fn message_candidates_json(candidates: &[MessageTestCandidate]) -> Value {
    json!(candidates
        .iter()
        .map(|c| json!({"model": c.model, "free": c.free, "source": c.source}))
        .collect::<Vec<_>>())
}

/// Picker candidates for "Test with message" (Pedro 2026-12-22):
/// catalog free/cheapest first — that head is the picker's default —
/// then this account's past-success model, its own/synced/registry
/// models, the live listing when a key test just fetched one, and
/// finally the rest of the catalog. Hidden, retired and non-chat
/// ids never appear. Capped: the picker also has the full model
/// list, this is the ordered suggestion seam.
fn message_test_candidates(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    entry: &crate::registry::RegistryEntry,
    live_listing: &[String],
) -> Vec<MessageTestCandidate> {
    const CAP: usize = 50;
    let usable = |model: &str| {
        !model.trim().is_empty()
            && !is_retired_probe_model(&conn.provider, model)
            && !conn.hidden_models.iter().any(|hidden| hidden == model)
            && !is_nonchat_probe_model(model)
    };
    let mut out: Vec<MessageTestCandidate> = Vec::new();
    let push = |model: &str, free: bool, source: &'static str, out: &mut Vec<MessageTestCandidate>| {
        if out.len() < CAP && usable(model) && !out.iter().any(|seen| seen.model == model) {
            let lower = model.to_ascii_lowercase();
            let free = free
                || lower.contains(":free")
                || lower.ends_with("-free")
                || lower.contains("/free");
            out.push(MessageTestCandidate {
                model: model.to_string(),
                free,
                source,
            });
        }
    };
    // Catalog bands: 0 keyless/permanent (free), 1 credits/trial,
    // 2 everything else active. Bands 0-1 lead; band 2 trails the
    // account's own models so a big paid catalog cannot crowd them
    // out of the cap.
    let mut catalog: Vec<(u8, u8, usize, String)> = Vec::new();
    // A legacy compatible-family id names its catalog provider
    // (`openai-compatible-openrouter` -> `openrouter`); anything
    // else must match exactly, never by slug collision.
    let catalog_id = if crate::registry::legacy_custom_kind(&conn.provider).is_some() {
        crate::registry::short_provider_slug(&conn.provider)
    } else {
        conn.provider.as_str()
    };
    if let Some(provider) = crate::free_catalog::baseline()
        .providers
        .iter()
        .find(|p| p.id == catalog_id)
    {
        catalog = provider
            .models
            .iter()
            .filter(|m| m.status == "active")
            .enumerate()
            .map(|(index, m)| {
                let band = match m.category.as_deref() {
                    Some("keyless") | Some("permanent") => 0,
                    Some("credits") | Some("trial") => 1,
                    _ => 2,
                };
                (band, probe_candidate_rank(&m.id), index, m.id.clone())
            })
            .collect();
        catalog.sort();
    }
    for (band, _, _, model) in catalog.iter().filter(|(band, ..)| *band < 2) {
        push(model, *band == 0, "catalog", &mut out);
    }
    if let Some(cached) = state.provider_connections.extras(&conn.id).probe_model {
        push(&cached, false, "past_success", &mut out);
    }
    for model in &conn.model_list {
        push(model, false, "connection", &mut out);
    }
    for model in &conn.synced_models {
        push(model, false, "synced", &mut out);
    }
    for model in &entry.default_models {
        if !crate::free_catalog::baseline_discontinued(&entry.id, model) {
            push(model, false, "registry", &mut out);
        }
    }
    let mut listing: Vec<(u8, usize, &str)> = live_listing
        .iter()
        .enumerate()
        .map(|(index, m)| (probe_candidate_rank(m), index, m.as_str()))
        .collect();
    listing.sort();
    for (_, _, model) in listing {
        push(model, false, "listing", &mut out);
    }
    for (_, _, _, model) in catalog.iter().filter(|(band, ..)| *band == 2) {
        push(model, false, "catalog", &mut out);
    }
    out
}

enum KeyProbeAttempt {
    Proven,
    KeyBad,
    ValidQuota,
    TryNext,
    Inconclusive,
}

/// Classify one test attempt (account endpoint, models listing, or
/// the single message). Positive proof only: a 404 is a stale/
/// no-access model and never convicts the key; the only negative
/// verdict is a 401/403 auth rejection, and a 429/402 (or a
/// quota-worded 403) means the key was recognised but limited.
fn classify_key_probe_attempt(
    ok: bool,
    status: Option<u16>,
    detail: &str,
) -> KeyProbeAttempt {
    if ok {
        return KeyProbeAttempt::Proven;
    }
    let lower = detail.to_ascii_lowercase();
    match status {
        Some(429) | Some(402) => KeyProbeAttempt::ValidQuota,
        Some(401) => KeyProbeAttempt::KeyBad,
        Some(403) => {
            if classify_test_failure(status, detail) == "egress_blocked" {
                KeyProbeAttempt::Inconclusive
            } else if [
                "quota", "billing", "credit", "balance", "rate limit",
                "insufficient",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
            {
                KeyProbeAttempt::ValidQuota
            } else if [
                "model", "not available", "no access", "permission",
                "not found", "unsupported", "not entitled",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
            {
                KeyProbeAttempt::TryNext
            } else {
                KeyProbeAttempt::KeyBad
            }
        }
        Some(404) | Some(400) | Some(405) | Some(422) => KeyProbeAttempt::TryNext,
        _ => KeyProbeAttempt::TryNext,
    }
}

/// Verdict for the single "Test with message" attempt. `TryNext`
/// (404/400/model-permission/5xx/network) collapses to
/// `inconclusive`: it says something about that model or the
/// moment, never that the key is bad.
fn message_test_verdict(ok: bool, status: Option<u16>, detail: &str) -> &'static str {
    match classify_key_probe_attempt(ok, status, detail) {
        KeyProbeAttempt::Proven => "proven",
        KeyProbeAttempt::KeyBad => "key_bad",
        KeyProbeAttempt::ValidQuota => "valid_quota",
        KeyProbeAttempt::TryNext | KeyProbeAttempt::Inconclusive => "inconclusive",
    }
}

/// Outcome of a no-message key test. `candidates` is the picker
/// seam for a follow-up "Test with message": ordered
/// cheapest/free first, head = default suggestion.
pub(crate) struct TestKeyOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub detail: String,
    pub status: Option<u16>,
    pub verdict: &'static str,
    pub candidates: Vec<MessageTestCandidate>,
}

/// Test key (Pedro 2026-12-22 split button): NO message is ever
/// sent. Distinct verdicts — `proven`, `key_bad`, `valid_quota`,
/// `inconclusive` — and `proven` only where an endpoint actually
/// proves the key: a curated account/key endpoint answering with a
/// parseable usage/balance payload, or a models listing that
/// answers differently with the key than without it (auth-gated,
/// or unlocking extra models). A public listing, an empty/malformed
/// listing, a 5xx or a network error proves nothing either way and
/// stays `inconclusive`; 401/403 auth rejections are `key_bad`,
/// 429/402 are `valid_quota`. Batch/test-all run this same path,
/// so testing every account never spends a completion.
pub(crate) async fn test_key_connection(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    entry: &crate::registry::RegistryEntry,
) -> TestKeyOutcome {
    let started = std::time::Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    let candidates = |live: &[String]| message_test_candidates(state, conn, entry, live);
    let (key, base) = connection_probe_creds(state, conn);
    if key.is_none() && matches!(entry.auth_type, crate::registry::AuthType::ApiKey) {
        return TestKeyOutcome {
            ok: false,
            latency_ms: 0,
            detail: "no API key stored on this account".into(),
            status: None,
            verdict: "key_bad",
            candidates: candidates(&[]),
        };
    }
    let Some(base) = base else {
        return TestKeyOutcome {
            ok: false,
            latency_ms: 0,
            detail: format!(
                "no upstream base for '{}' (Cloudflare needs an account id in the base URL or accountId); key not proven",
                conn.provider
            ),
            status: None,
            verdict: "inconclusive",
            candidates: candidates(&[]),
        };
    };
    let account_probe = crate::usage_probe::probe_for_host(&conn.provider, Some(&base));
    // Account/key endpoint first where wired: it proves the key and
    // reads quota. Every URL is tried before a negative verdict, so
    // one stale path cannot convict a key another path accepts.
    let mut quota_error: Option<(String, Option<u16>)> = None;
    if let Some(probe) = account_probe {
        let urls = probe.usage_urls(&base);
        let mut last: (String, Option<u16>) =
            ("quota endpoint unreachable".into(), None);
        let mut auth_verdict: Option<(String, Option<u16>)> = None;
        let mut quota_verdict: Option<(String, Option<u16>)> = None;
        for url in &urls {
            let (_, hdrs) = match crate::upstream::executor::build_upstream_request(
                &state.config,
                &state.registry,
                entry,
                &conn.provider,
                "model",
                false,
                key.clone(),
                Some(base.clone()),
            ) {
                Ok(v) => v,
                Err(e) => {
                    return TestKeyOutcome {
                        ok: false,
                        latency_ms: elapsed(),
                        detail: format!("{}; key not proven", e.message),
                        status: None,
                        verdict: "inconclusive",
                        candidates: candidates(&[]),
                    }
                }
            };
            match crate::upstream::subscription::dispatch(
                state,
                &conn.provider,
                &conn.id,
                conn.proxy_url.as_deref(),
                url,
                reqwest::Method::GET,
                hdrs,
                None,
                20_000,
                "key test network error",
            )
            .await
            {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if (200..300).contains(&status) {
                        let text = resp
                            .text_capped(crate::upstream::executor::MAX_SUCCESS_BODY_BYTES)
                            .await
                            .unwrap_or_default();
                        let parsed = serde_json::from_str::<serde_json::Value>(&text)
                            .ok()
                            .and_then(|body| match probe.shape() {
                                crate::usage_probe::UsageShape::Windowed => {
                                    crate::opencode_quota::parse_usage(
                                        &conn.provider, url, &body,
                                    )
                                }
                                crate::usage_probe::UsageShape::Balance => {
                                    probe.parse_balance(&conn.provider, url, &body)
                                }
                            });
                        if parsed.is_some() {
                            return TestKeyOutcome {
                                ok: true,
                                latency_ms: elapsed(),
                                detail:
                                    "key ok · account endpoint answered (no message sent)"
                                        .into(),
                                status: Some(status),
                                verdict: "proven",
                                candidates: candidates(&[]),
                            };
                        }
                        last = (
                            format!(
                                "HTTP {status}: quota payload carried no usage/balance; key not proven"
                            ),
                            Some(status),
                        );
                        continue;
                    }
                    let text = resp.error_text().await.unwrap_or_default();
                    last = (
                        format!(
                            "HTTP {status}: {}",
                            text.chars().take(2000).collect::<String>()
                        ),
                        Some(status),
                    );
                    match classify_key_probe_attempt(false, Some(status), &last.0) {
                        KeyProbeAttempt::KeyBad => {
                            auth_verdict.get_or_insert_with(|| last.clone());
                        }
                        KeyProbeAttempt::ValidQuota => {
                            quota_verdict.get_or_insert_with(|| last.clone());
                        }
                        _ => {}
                    }
                }
                Err(e) => {
                    last = (e.message, None);
                }
            }
        }
        // A quota answer proves the key was recognised, so it
        // outranks an auth rejection from a sibling URL.
        if let Some((detail, status)) = quota_verdict {
            return TestKeyOutcome {
                ok: true,
                latency_ms: elapsed(),
                detail,
                status,
                verdict: "valid_quota",
                candidates: candidates(&[]),
            };
        }
        if let Some((detail, status)) = auth_verdict {
            return TestKeyOutcome {
                ok: false,
                latency_ms: elapsed(),
                detail,
                status,
                verdict: "key_bad",
                candidates: candidates(&[]),
            };
        }
        quota_error = Some(last);
    }
    // Models-listing differential: the listing only proves the key
    // when the key changes the answer.
    let mut live_listing: Vec<String> = Vec::new();
    let mut listing_note: Option<(String, Option<u16>)> = None;
    if models_listing_url(conn, &base).is_some() {
        match fetch_models_listing(state, conn, entry, &base, key.clone()).await {
            Ok((models, _)) if models.is_empty() => {
                listing_note = Some((
                    "models listing answered with no models (empty or unrecognised shape)"
                        .into(),
                    Some(200),
                ));
            }
            Ok((models, _)) => {
                live_listing = models;
                if key.is_some() {
                    match fetch_models_listing(state, conn, entry, &base, None).await {
                        Ok((public, _)) => {
                            let extra = live_listing
                                .iter()
                                .filter(|m| !public.contains(m))
                                .count();
                            if extra > 0 {
                                return TestKeyOutcome {
                                    ok: true,
                                    latency_ms: elapsed(),
                                    detail: format!(
                                        "key ok · listing unlocks {extra} model(s) the public listing does not name (no message sent)"
                                    ),
                                    status: Some(200),
                                    verdict: "proven",
                                    candidates: candidates(&live_listing),
                                };
                            }
                            listing_note = Some((
                                format!(
                                    "models listing is public ({} models without a key)",
                                    public.len()
                                ),
                                Some(200),
                            ));
                        }
                        Err((Some(401) | Some(403), _)) => {
                            return TestKeyOutcome {
                                ok: true,
                                latency_ms: elapsed(),
                                detail: format!(
                                    "key ok · {} models listed only with the key (no message sent)",
                                    live_listing.len()
                                ),
                                status: Some(200),
                                verdict: "proven",
                                candidates: candidates(&live_listing),
                            };
                        }
                        Err((status, _)) => {
                            // The comparison itself failed (5xx,
                            // network, 404): a keyed listing alone
                            // does not prove the key was checked.
                            listing_note = Some((
                                format!(
                                    "models listed with the key, but the no-key comparison failed{}; listing alone does not prove the key",
                                    status
                                        .map(|s| format!(" (HTTP {s})"))
                                        .unwrap_or_default()
                                ),
                                Some(200),
                            ));
                        }
                    }
                } else {
                    listing_note = Some((
                        format!(
                            "models listing answered ({} models) without a stored key to prove",
                            live_listing.len()
                        ),
                        Some(200),
                    ));
                }
            }
            Err((status, detail)) => {
                match classify_key_probe_attempt(false, status, &detail) {
                    KeyProbeAttempt::KeyBad => {
                        return TestKeyOutcome {
                            ok: false,
                            latency_ms: elapsed(),
                            detail,
                            status,
                            verdict: "key_bad",
                            candidates: candidates(&[]),
                        };
                    }
                    KeyProbeAttempt::ValidQuota => {
                        return TestKeyOutcome {
                            ok: true,
                            latency_ms: elapsed(),
                            detail,
                            status,
                            verdict: "valid_quota",
                            candidates: candidates(&[]),
                        };
                    }
                    _ => {
                        listing_note = Some((
                            if matches!(status, Some(404) | Some(405)) {
                                format!("{detail} — models listing not supported here")
                            } else {
                                detail
                            },
                            status,
                        ));
                    }
                }
            }
        }
    }
    if listing_note.is_none() {
        listing_note = quota_error.take();
    }
    let (note, status) = listing_note.unwrap_or_else(|| {
        if crate::search::SearchKind::resolve(
            conn.search_provider.as_deref(),
            &conn.provider,
            conn.base_url.as_deref(),
        )
        .is_some()
        {
            (
                "search/fetch provider has no account or models endpoint to check a key against"
                    .into(),
                None,
            )
        } else {
            (
                "no account or models endpoint for this provider".into(),
                None,
            )
        }
    });
    TestKeyOutcome {
        ok: false,
        latency_ms: elapsed(),
        detail: format!("{note}; key not proven — use Test with message to prove it"),
        status,
        verdict: "inconclusive",
        candidates: candidates(&live_listing),
    }
}

/// Test message for a search/fetch connection: one minimal search
/// through the provider's own wire format, never a chat completion
/// (Firecrawl answered chat probes with HTTP 404).
async fn probe_search_connection(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    kind: crate::search::SearchKind,
) -> (bool, u64, String, Option<u16>) {
    let started = std::time::Instant::now();
    let (key, base) = connection_probe_creds(state, conn);
    let base = base.unwrap_or_else(|| kind.default_base().to_string());
    let req = crate::search::SearchRequest::parse(&json!({
        "query": "ping", "max_results": 1
    }))
    .expect("static search probe request parses");
    let upstream = crate::search::build_request(kind, &base, key.as_deref(), &req);
    match crate::upstream::subscription::dispatch(
        state,
        &conn.provider,
        &conn.id,
        conn.proxy_url.as_deref(),
        &upstream.url,
        upstream.method,
        upstream.headers,
        upstream.body,
        20_000,
        "search test network error",
    )
    .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let latency = started.elapsed().as_millis() as u64;
            if (200..300).contains(&status) {
                (
                    true,
                    latency,
                    "search ok".into(),
                    Some(status),
                )
            } else {
                let text = resp.error_text().await.unwrap_or_default();
                (
                    false,
                    latency,
                    format!(
                        "HTTP {status}: {}",
                        text.chars().take(2000).collect::<String>()
                    ),
                    Some(status),
                )
            }
        }
        Err(e) => (
            false,
            started.elapsed().as_millis() as u64,
            e.message,
            None,
        ),
    }
}

/// `POST /v1/provider-connections/{id}/test` — split-button backend
/// (Pedro 2026-12-22). Body `{mode: "key"|"message", model?,
/// recordVerdict?}`:
///
/// * `mode:"key"` (the button) sends NO message: curated account
///   endpoint where wired, else models-listing differential/shape
///   checks. `model` with this mode is a 400, never silently a
///   message.
/// * `mode:"message"` (the dropdown) sends exactly one 1-token
///   message to `model` — the model the operator picked. Without
///   `model` it uses `defaultMessageModel` (cheapest free
///   candidate) so older callers keep working; the picker sends
///   its choice explicitly. Search providers send one minimal
///   search instead and ignore `model`.
///
/// A pinned `model` without a mode implies message; no mode and no
/// model defaults to key. Every response carries the picker seam:
/// `messageCandidates` (`[{model, free, source}]`, cheapest/free
/// first, capped at 50) and `defaultMessageModel` (its head, or
/// null). The same fields ride `GET .../{id}/models` so the picker
/// can populate before any test runs. Verdicts: `proven` /
/// `key_bad` (401/403 auth) / `valid_quota` (429/402) /
/// `inconclusive` (everything else, 404 included — a stale model
/// never convicts the key).
pub async fn provider_connections_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    if let Err(e) = internal_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    if let Err(e) = designated_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    if let Err(e) = literal_internal_base_dial_gate(&state, &conn) {
        return e.into();
    }
    let test_body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let model_override: Option<String> = test_body
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .filter(|m| !m.trim().is_empty());
    let mode = match test_body.get("mode").and_then(|m| m.as_str()) {
        Some("key") => "key",
        Some("message") => "message",
        Some(other) => {
            return crate::errors::ApiError::new(
                400,
                format!("unknown test mode '{other}' (want key|message)"),
            )
            .into()
        }
        None if model_override.is_some() => "message",
        None => "key",
    };
    if mode == "key" && model_override.is_some() {
        return crate::errors::ApiError::new(
            400,
            "model is only valid with mode \"message\"; mode \"key\" sends no message",
        )
        .into();
    }
    let Some(entry) = state.registry.get(&conn.provider) else {
        return crate::errors::ApiError::new(
            404,
            format!("provider '{}' not registered", conn.provider),
        )
        .into();
    };
    let (ok, latency, detail, status, probed_model, verdict, candidates) = if mode == "key" {
        let outcome = test_key_connection(&state, &conn, &entry).await;
        (
            outcome.ok,
            outcome.latency_ms,
            outcome.detail,
            outcome.status,
            None,
            outcome.verdict,
            outcome.candidates,
        )
    } else if let Some(kind) = crate::search::SearchKind::resolve(
        conn.search_provider.as_deref(),
        &conn.provider,
        conn.base_url.as_deref(),
    ) {
        let (ok, latency, detail, status) =
            probe_search_connection(&state, &conn, kind).await;
        let verdict = message_test_verdict(ok, status, &detail);
        (
            ok || verdict == "valid_quota",
            latency,
            detail,
            status,
            Some("search".to_string()),
            verdict,
            Vec::new(),
        )
    } else {
        let candidates = message_test_candidates(&state, &conn, &entry, &[]);
        let probed_model = model_override
            .clone()
            .or_else(|| candidates.first().map(|c| c.model.clone()));
        match probed_model.clone() {
            None => (
                false,
                0,
                "no candidate model for a test message; pick a model explicitly — key not proven"
                    .to_string(),
                None,
                None,
                "inconclusive",
                candidates,
            ),
            Some(model) => {
                let (ok, latency, detail) = probe_connection_with_model_budget(
                    &state,
                    &conn,
                    Some(model.clone()),
                    MESSAGE_TEST_MAX_TOKENS,
                )
                .await;
                let status = status_from_detail(&detail);
                let verdict = message_test_verdict(ok, status, &detail);
                if verdict == "proven" {
                    let mut extras = state.provider_connections.extras(&conn.id);
                    extras.probe_model = Some(model.clone());
                    if let Err(error) =
                        state.provider_connections.set_extras(&conn.id, extras)
                    {
                        tracing::warn!(%error, connection = %conn.id,
                            "failed to persist proven probe model");
                    }
                }
                (
                    ok || verdict == "valid_quota",
                    latency,
                    detail,
                    status,
                    Some(model),
                    verdict,
                    candidates,
                )
            }
        }
    };
    // Per-model tests pass recordVerdict:false — a model verdict
    // must not brand the account (last finisher wins the chip).
    // Inconclusive never records: a 404/public listing says nothing
    // about the account's health.
    if test_body.get("recordVerdict").and_then(|v| v.as_bool()) != Some(false) {
        record_test_verdict(&state, &conn, ok, &detail, verdict, entry.auth_type);
    }
    let failure_class = if verdict == "valid_quota" {
        json!("rate_limited")
    } else if verdict == "inconclusive" {
        json!("not_proven")
    } else if ok {
        Value::Null
    } else {
        json!(classify_test_failure(status, &detail))
    };
    let default_message_model = candidates.first().map(|c| c.model.clone());
    let detail = if conn.enabled {
        detail
    } else {
        format!(
            "{detail}; note: this account is disabled and will not serve traffic until enabled"
        )
    };
    // Classify on the full detail; display a bounded copy.
    let detail: String = detail.chars().take(400).collect();
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "ok": ok,
            "mode": mode,
            "provider": conn.provider,
            "model": probed_model,
            "latency_ms": latency,
            "detail": detail,
            "httpStatus": status,
            "failureClass": failure_class,
            "verdict": verdict,
            "messageCandidates": message_candidates_json(&candidates),
            "defaultMessageModel": default_message_model,
            "enabled": conn.enabled,
        })),
    )
        .into_response()
}

/// Fetch and parse one connection's models listing through its egress
/// exit. Cloudflare's catalogue paginates (`result_info.total_pages`);
/// every other listing is one page. Err carries (HTTP status, detail).
pub(crate) async fn fetch_models_listing(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
    entry: &crate::registry::RegistryEntry,
    base: &str,
    key: Option<String>,
) -> Result<
    (
        Vec<String>,
        std::collections::HashMap<String, crate::registry::ModelMetadata>,
    ),
    (Option<u16>, String),
> {
    let Some(first_url) = models_listing_url(conn, base) else {
        return Err((
            None,
            "this provider has no models listing (search/fetch API)".to_string(),
        ));
    };
    let (_, hdrs) = crate::upstream::executor::build_upstream_request(
        &state.config,
        &state.registry,
        entry,
        &conn.provider,
        "model",
        false,
        key,
        Some(base.to_string()),
    )
    .map_err(|e| (None, e.message))?;
    let mut models = Vec::new();
    let mut metadata = std::collections::HashMap::new();
    let mut page = 1u32;
    loop {
        let url = if page == 1 {
            first_url.clone()
        } else {
            first_url.replace("page=1", &format!("page={page}"))
        };
        let resp = crate::upstream::subscription::dispatch(
            state,
            &conn.provider,
            &conn.id,
            conn.proxy_url.as_deref(),
            &url,
            reqwest::Method::GET,
            hdrs.clone(),
            None,
            30_000,
            "model sync network error",
        )
        .await
        .map_err(|e| (None, e.message))?;
        let status = resp.status().as_u16();
        let text = if (200..300).contains(&status) {
            resp.text_capped(crate::upstream::executor::MAX_CATALOG_BODY_BYTES)
                .await
        } else {
            resp.error_text().await
        }
        .map_err(|e| (Some(status), format!("body read failed: {e}")))?;
        if !(200..300).contains(&status) {
            return Err((
                Some(status),
                format!(
                    "HTTP {status}: {}",
                    text.chars().take(300).collect::<String>()
                ),
            ));
        }
        let body: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
        // Cloudflare may omit result_info: a full page (per_page=100
        // raw entries, before chat filtering) means there may be
        // another; a short page ends it. Cap 10 pages either way.
        let raw_count = body
            .get("result")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let total_pages = body
            .pointer("/result_info/total_pages")
            .and_then(|v| v.as_u64())
            .map(|n| (n as u32).min(10))
            .unwrap_or_else(|| {
                if first_url.contains("/ai/models/search") && raw_count >= 100 {
                    10
                } else {
                    1
                }
            });
        let (page_models, page_metadata) =
            parse_models_list_with_metadata(entry.format, &body);
        models.extend(page_models);
        metadata.extend(page_metadata);
        if page >= total_pages
            || (first_url.contains("/ai/models/search") && raw_count < 100)
        {
            break;
        }
        page += 1;
    }
    models.sort();
    models.dedup();
    Ok((models, metadata))
}

/// `POST /v1/provider-connections/{id}/sync-models` — pull the upstream
/// `/models` listing into the connection's `synced_models` (parity: the
/// original's sync-models route; per-provider discovery adapters reduced to
/// the three listable wire formats).
pub async fn provider_connections_sync_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(mut conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    if let Err(e) = internal_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    if let Err(e) = designated_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    if let Err(e) = literal_internal_base_dial_gate(&state, &conn) {
        return e.into();
    }
    let Some(entry) = state.registry.get(&conn.provider) else {
        return crate::errors::ApiError::new(
            404,
            format!("provider '{}' not registered", conn.provider),
        )
        .into();
    };
    let (key, base) = connection_probe_creds(&state, &conn);
    let Some(base) = base else {
        return crate::errors::ApiError::new(
            500,
            format!("no upstream base for '{}'", conn.provider),
        )
        .into();
    };
    let started = std::time::Instant::now();
    let subscription = crate::oauth::is_subscription_provider(&conn.provider);
    // Search/fetch providers have no model listing to sync; saying so
    // plainly beats a chat-shaped GET that 404s (Firecrawl).
    if !subscription && models_listing_url(&conn, &base).is_none() {
        return axum::Json(serde_json::json!({
            "ok": true, "provider": entry.id, "synced": 0,
            "detail": "search/fetch provider — no model listing to sync",
        }))
        .into_response();
    }
    let body = if subscription {
        match crate::upstream::subscription::discover_models(&state, &id, &base).await {
            Ok(body) => body,
            Err(e) => {
                state.audit(
                    "provider_connection.sync_models",
                    format!("id={id} discovery failed"),
                    false,
                );
                return axum::Json(serde_json::json!({
                    "ok": false, "provider": conn.provider, "detail": e.message,
                }))
                .into_response();
            }
        }
    } else {
        match fetch_models_listing(&state, &conn, &entry, &base, key).await {
            Ok((models, metadata)) => {
                // Reuse the shared persist path below via a synthetic
                // listing body.
                let data: Vec<Value> = models
                    .iter()
                    .map(|m| json!({"id": m}))
                    .collect();
                let mut body = json!({"data": data});
                body["_metadata"] = serde_json::to_value(&metadata).unwrap_or(json!({}));
                body
            }
            Err((status, detail)) => {
                state.audit(
                    "provider_connection.sync_models",
                    format!("id={id} listing failed"),
                    false,
                );
                return (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!({"ok": false, "provider": conn.provider,
                        "status": status, "detail": detail})),
                )
                    .into_response();
            }
        }
    };
    let format = if subscription {
        crate::registry::ProviderFormat::OpenAI
    } else {
        entry.format
    };
    let (mut models, mut metadata) = parse_models_list_with_metadata(format, &body);
    if let Some(saved) = body.get("_metadata") {
        if let Ok(parsed) = serde_json::from_value::<
            std::collections::HashMap<String, crate::registry::ModelMetadata>,
        >(saved.clone())
        {
            metadata = parsed;
        }
    }
    models.sort();
    models.dedup();
    models.truncate(500);
    if models.is_empty() {
        // An empty/unparseable listing must not become authoritative:
        // persisting it would hide registry/manual models behind a
        // "synced" timestamp and report success for zero models.
        state.audit(
            "provider_connection.sync_models",
            format!("id={id} empty listing"),
            false,
        );
        return axum::Json(serde_json::json!({
            "ok": false, "provider": entry.id,
            "detail": "upstream returned no models — check the base URL and API key, then sync again",
        }))
        .into_response();
    }
    let latency = started.elapsed().as_millis() as u64;
    let metadata_count = metadata.len();
    // OAuth refresh may have rotated credentials while discovery was running;
    // reload so persisting the catalog does not clobber the rotated tokens.
    let Some(reloaded) = state.provider_connections.get(&id) else {
        // Deleted while syncing: never resurrect it via upsert.
        state.audit(
            "provider_connection.sync_models",
            format!("id={id} deleted during sync; not resurrected"),
            false,
        );
        return (
            axum::http::StatusCode::CONFLICT,
            axum::Json(serde_json::json!({"ok": false, "provider": conn.provider,
                "detail": "connection was deleted during sync"})),
        )
            .into_response();
    };
    // Designation/internal state may have landed during the dial:
    // re-judge the reloaded row before rewriting its roster.
    if let Err(e) = internal_connection_mutation_gate(&state, &headers, &reloaded) {
        return e.into();
    }
    if let Err(e) = designated_connection_mutation_gate(&state, &headers, &reloaded) {
        return e.into();
    }
    if let Err(e) = literal_internal_base_dial_gate(&state, &reloaded) {
        return e.into();
    }
    conn = reloaded.clone();
    conn.synced_models = models.clone();
    conn.model_metadata = metadata.clone();
    conn.synced_at_ms = crate::server::security::now_ms();
    // Provider-level catalog: one sync (first key) serves every account of
    // the provider; replicate so routing sees the same list on each.
    let provider = conn.provider.clone();
    let synced_at = conn.synced_at_ms;
    // Conditional write: an operator edit landing after the reload
    // (disable, undesignate, retarget) must not be resurrected by
    // this sync's stale clone.
    let mut persist_err = match state
        .provider_connections
        .upsert_if_unchanged(Some(&reloaded), conn)
    {
        Ok(true) => None,
        Ok(false) => Some("connection changed during sync; retry".to_string()),
        Err(e) => Some(e),
    };
    if persist_err.is_none() {
        let admin_key = crate::server::auth::is_admin_key_credential(&state, &headers);
        for mut sibling in state.provider_connections.all_unmasked() {
            if sibling.provider == provider
                && sibling.id != id
                && state.provider_connections.get(&sibling.id).is_some()
                // Replication is a mutation: an admin syncing a public
                // twin must not rewrite an internal or designated sibling.
                && !(admin_key
                    && (connection_dial_is_internal(&state, &sibling)
                        || sibling.free_lane_account))
            {
                let snapshot = sibling.clone();
                sibling.synced_models = models.clone();
                sibling.model_metadata = metadata.clone();
                sibling.synced_at_ms = synced_at;
                match state
                    .provider_connections
                    .upsert_if_unchanged(Some(&snapshot), sibling)
                {
                    // Operator edit won the race: skip, never resurrect.
                    Ok(_) => {}
                    Err(e) => {
                        persist_err = Some(e);
                        break;
                    }
                }
            }
        }
    }
    if let Some(e) = persist_err {
        state.audit(
            "provider_connection.sync_models",
            format!("id={id} persist failed"),
            false,
        );
        return axum::Json(serde_json::json!({
            "ok": false, "provider": entry.id, "detail": e,
        }))
        .into_response();
    }
    state.audit(
        "provider_connection.sync_models",
        format!("id={id} synced={}", models.len()),
        true,
    );
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({"ok": true, "provider": entry.id,
            "synced": models.len(), "models": models, "latency_ms": latency,
            "capability_metadata": metadata_count,
            "synced_at_ms": crate::server::security::now_ms()})),
    )
        .into_response()
}

fn connection_models_view(
    state: &Arc<AppState>,
    conn: &crate::server::providers_admin::ProviderConnection,
) -> serde_json::Value {
    let registry = state.registry.models_for(&conn.provider);
    let hidden: std::collections::HashSet<&str> =
        conn.hidden_models.iter().map(String::as_str).collect();
    let synced_authoritative = conn.synced_at_ms > 0;
    // When the upstream list has been synced it is authoritative: built-in
    // registry seeds are dropped from the routable set (they would only
    // duplicate a synced id). Hand-added manual models survive either way —
    // dropping them would silently unroute a model the operator declared.
    let mut effective: Vec<String> = if synced_authoritative {
        conn.model_list
            .iter()
            .chain(conn.synced_models.iter())
            .filter(|m| !hidden.contains(m.as_str()))
            .cloned()
            .collect()
    } else {
        registry
            .iter()
            .chain(conn.model_list.iter())
            .chain(conn.synced_models.iter())
            .filter(|m| !hidden.contains(m.as_str()))
            .cloned()
            .collect()
    };
    // An alias-spelled hide disables the search surface for this
    // connection too; the effective (routable) list must not keep
    // `search` just because this connection did not hide it itself.
    if crate::search::SearchKind::for_provider(&conn.provider).is_some()
        && state.model_is_hidden(&conn.provider, "search")
    {
        effective.retain(|m| !m.eq_ignore_ascii_case("search"));
    }
    effective.sort();
    effective.dedup();
    let mut chosen: std::collections::HashMap<String, (usize, String)> =
        std::collections::HashMap::new();
    for (rank, (source, models)) in [
        (0, ("manual", &conn.model_list)),
        (1, ("synced", &conn.synced_models)),
        (2, ("registry", &registry)),
    ] {
        // A synced upstream list is authoritative, so built-in seeds are not
        // offered as separate entries — only the synced ids and any hand-added
        // manual ones appear in the detail view.
        if synced_authoritative && rank == 2 {
            continue;
        }
        for model in models {
            chosen
                .entry(model.clone())
                .and_modify(|existing| {
                    if rank < existing.0 {
                        *existing = (rank, source.to_string());
                    }
                })
                .or_insert((rank, source.to_string()));
        }
    }
    let mut card_models: Vec<String> = chosen.keys().cloned().collect();
    card_models.sort();
    let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
    let mut capabilities = serde_json::Map::new();
    let mut cards = Vec::new();
    for model in card_models {
        let (rank, source) = chosen
            .get(&model)
            .cloned()
            .unwrap_or((3, "registry".to_string()));
        let _ = rank;
        let caps = state.capabilities_for_model(&conn.provider, &model);
        let capability = serde_json::json!({
            "contextWindow": caps.context_window,
            "maxOutputTokens": caps.max_output_tokens,
            "input": caps.input,
            "supportsVision": caps.supports_vision,
            "supportsPdf": caps.supports_pdf,
            "supportsReasoning": caps.supports_reasoning,
            "reasoningEfforts": caps.reasoning_efforts,
            // Unknown is null, never a guessed ["text"]/false.
            "output": if caps.output.is_empty() { serde_json::Value::Null } else { serde_json::json!(caps.output) },
            "supportsTools": caps.supports_tools,
            "supportsStructuredOutput": caps.supports_structured_output,
            "kind": caps.kind,
        });
        capabilities.insert(model.clone(), capability.clone());
        cards.push(serde_json::json!({
            "model": model,
            "source": source,
            "free": crate::router::combo::is_free_model_with(&merged_free, &conn.provider, &model),
            "hidden": hidden.contains(model.as_str())
                || (model.eq_ignore_ascii_case("search")
                    && state.model_is_hidden(&conn.provider, "search")),
            "capabilities": capability,
        }));
    }
    // Split-button picker seam: ordered cheapest/free-first
    // suggestions for "Test with message" plus the default, so the
    // dropdown can populate without running a test first.
    let candidates = state
        .registry
        .get(&conn.provider)
        .map(|entry| message_test_candidates(state, conn, &entry, &[]))
        .unwrap_or_default();
    let default_message_model = candidates.first().map(|c| c.model.clone());
    serde_json::json!({
        "id": conn.id, "provider": conn.provider,
        "manual": conn.model_list, "synced": conn.synced_models,
        "modelMetadata": conn.model_metadata,
        "syncedAtMs": conn.synced_at_ms, "registry": registry,
        "hidden": conn.hidden_models, "effective": effective,
        "capabilities": capabilities,
        "cards": cards,
        "messageCandidates": message_candidates_json(&candidates),
        "defaultMessageModel": default_message_model,
    })
}

/// `GET /v1/provider-connections/{id}/models` — partitioned model view for
/// the detail page (parity: the original's `[id]/models` route): manual,
/// synced and registry seeds, hidden flags, effective routable list, and
/// resolved per-model capabilities.
pub async fn provider_connections_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    (
        axum::http::StatusCode::OK,
        axum::Json(connection_models_view(&state, &conn)),
    )
        .into_response()
}

/// `DELETE /v1/provider-connections/{id}/models/{model}` — remove one manually
/// added model. Synced and registry entries with the same id remain available
/// through their own sources, so this never deletes upstream state.
pub async fn provider_connection_model_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, model)): Path<(String, String)>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = gate_apply_lock();
    let Some(mut conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    if let Err(e) = internal_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    if let Err(e) = designated_connection_mutation_gate(&state, &headers, &conn) {
        return e.into();
    }
    let before = conn.model_list.len();
    conn.model_list.retain(|candidate| candidate != &model);
    if conn.model_list.len() == before {
        return crate::errors::ApiError::new(
            404,
            format!("manual model '{model}' not found on connection '{id}'"),
        )
        .into();
    }
    if let Err(e) = state.provider_connections.upsert(conn.clone()) {
        return crate::errors::ApiError::new(500, e).into();
    }
    state.audit(
        "provider_connection.model_delete",
        format!("id={id} model={model}"),
        true,
    );
    (
        axum::http::StatusCode::OK,
        axum::Json(connection_models_view(&state, &conn)),
    )
        .into_response()
}

/// `POST /v1/admin/service/restart` — restart the gateway process.
///
/// Parity: the original sidebar's 重启服务 action. The serve loop drains
/// in-flight requests and flushes state exactly like SIGTERM, then
/// re-execs this binary (same PID and arguments), so restart works the
/// same standalone, under systemd, and under the Tauri shell — and picks
/// up a package-upgraded binary. The previous implementation called
/// `std::process::abort()` to trip systemd's `Restart=on-failure`, which
/// dumped core (SIGABRT) on every dashboard Restart.
pub async fn service_restart(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    service_action(&state, &headers, crate::service_control::ServiceAction::Restart)
}

/// `POST /v1/admin/service/stop` — stop the gateway process.
///
/// Parity: the original sidebar's 停止服务 action. Same graceful drain
/// and flush as SIGTERM, then a clean exit(0): systemd
/// (`Restart=on-failure`) leaves the unit stopped, and the Tauri shell
/// treats a clean exit as intentional rather than a crash to respawn.
pub async fn service_stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    service_action(&state, &headers, crate::service_control::ServiceAction::Stop)
}

pub async fn service_stop_token(
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> axum::response::Response {
    let candidate = headers
        .get("x-omniroute-stop-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !crate::server::auth::effectively_loopback(remote, &headers)
        || !crate::service_control::verify_stop_token(candidate)
    {
        return crate::errors::ApiError::new(403, "invalid stop token").into();
    }
    match crate::service_control::request(crate::service_control::ServiceAction::Stop) {
        crate::service_control::RequestOutcome::Queued => (
            axum::http::StatusCode::ACCEPTED,
            axum::Json(json!({ "ok": true, "action": "stop" })),
        )
            .into_response(),
        crate::service_control::RequestOutcome::AlreadyPending => {
            crate::errors::ApiError::new(409, "a service action is already pending").into()
        }
        crate::service_control::RequestOutcome::Unavailable => {
            crate::errors::ApiError::new(501, "service control unavailable").into()
        }
    }
}

fn service_action(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    action: crate::service_control::ServiceAction,
) -> axum::response::Response {
    if let Err(e) = crate::server::auth::require_management(state, headers) {
        return e.into();
    }
    if let Err(e) =
        crate::server::auth::require_not_admin_key(state, headers, "service control")
    {
        return e.into();
    }
    let (name, message) = match action {
        crate::service_control::ServiceAction::Restart => ("restart", "restarting"),
        crate::service_control::ServiceAction::Stop => ("stop", "stopping"),
    };
    match crate::service_control::request(action) {
        crate::service_control::RequestOutcome::Queued => {}
        crate::service_control::RequestOutcome::AlreadyPending => {
            return crate::errors::ApiError::new(
                409,
                "a service action is already pending",
            )
            .into();
        }
        crate::service_control::RequestOutcome::Unavailable => {
            return crate::errors::ApiError::new(
                501,
                "service actions are unavailable: no serve loop is registered",
            )
            .into();
        }
    }
    state.audit(
        &format!("service.{name}"),
        "requested from dashboard",
        true,
    );
    (
        axum::http::StatusCode::ACCEPTED,
        axum::Json(json!({"ok": true, "action": name, "message": message})),
    )
        .into_response()
}

/// `POST /v1/api-keys/{id}/reveal` — full secret for the dashboard's unlock
/// action. Management-only and audited: reading a stored credential is an
/// event worth recording even when the reader is allowed to do it.
pub async fn api_keys_reveal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if let Err(e) =
        crate::server::auth::require_not_admin_key(&state, &headers, "revealing an API key")
    {
        return e.into();
    }
    match state.api_keys.reveal(&id) {
        Some(entry) => {
            state.audit(
                "api_key.reveal",
                format!("id={id} name={}", entry.name),
                true,
            );
            (
                axum::http::StatusCode::OK,
                [(axum::http::header::CACHE_CONTROL, "no-store")],
                axum::Json(json!({ "id": entry.id, "key": entry.key })),
            )
                .into_response()
        }
        None => crate::errors::ApiError::new(404, "api key not found").into(),
    }
}

/// `POST /v1/api-keys/{id}/rotate` — issue a fresh secret for an existing key
/// (parity: the API Manager row's rotate action).
pub async fn api_keys_rotate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    // Proof captured before authorization (Eli BLOCK8); see
    // api_keys_create.
    let proof = crate::server::auth::capture_management_proof(&state, &headers);
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if let Err(e) =
        crate::server::auth::require_not_admin_key(&state, &headers, "rotating an API key")
    {
        return e.into();
    }
    // Gate + proof recheck (Eli BLOCK8), before rotate marks
    // the key in flight: a queued rotate must not mint a fresh
    // secret for a restored key under an evicted session.
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "api_key.rotate",
            format!("id={id} stale credential proof refused; key unchanged"),
            false,
        );
        return crate::errors::ApiError::new(
            401,
            "credential is no longer current; log in again and retry",
        )
        .into();
    };
    let rotated = state.api_keys.rotate(&id);
    drop(writer_gate);
    match rotated {
        Ok(Some(entry)) => {
            state.audit("api_key.rotate", format!("id={id}"), true);
            (
                axum::http::StatusCode::OK,
                [(axum::http::header::CACHE_CONTROL, "no-store")],
                axum::Json(json!({ "api_key": key_json(&entry, &entry.key) })),
            )
                .into_response()
        }
        Ok(None) => crate::errors::ApiError::new(404, "api key not found").into(),
        Err(crate::server::security::RotateError::Conflict) => {
            state.audit("api_key.rotate", format!("id={id} conflict"), false);
            crate::errors::ApiError::new(
                409,
                "this API key was just rotated or a rotate is in flight; retry shortly to get the live secret",
            )
            .into()
        }
        Err(crate::server::security::RotateError::Persist(e)) => {
            state.audit("api_key.rotate", format!("id={id} persist failed"), false);
            crate::errors::ApiError::new(500, e).into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The connection view is a management response, so it must mask the proxy
    /// credentials the same way it masks an api key.
    #[test]
    fn a_connection_view_masks_the_proxy_credentials() {
        let mut conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c-proxy".into(),
            provider: "opencode-zen".into(),
            name: "zen via proxy".into(),
            api_key: Some("sk-live-secret".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: Some("http://alice:top-secret@proxy.example:3128".into()),
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        let view = conn_json(&conn);
        assert_eq!(view["proxyUrl"], "http://p***.example:3128");
        let text = view.to_string();
        assert!(!text.contains("top-secret"), "{text}");
        assert!(!text.contains("alice"), "{text}");
        assert!(!text.contains("sk-live-secret"), "{text}");
        // A connection without an egress reports null, not an absent key.
        conn.proxy_url = None;
        assert_eq!(conn_json(&conn)["proxyUrl"], Value::Null);
    }

    #[test]
    fn admin_key_cannot_arm_internal_endpoint_but_operator_can() {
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
        let mut conn = ProviderConnection {
            id: "c1".into(),
            provider: "ollama".into(),
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            allow_internal: Some(true),
            enabled: true,
            ..Default::default()
        };
        let err = internal_arming_gate(&state, &admin_headers, None, &conn).unwrap_err();
        assert_eq!(err.status, 403);
        // Operator session passes; already-armed edit by admin key passes;
        // enabling a disabled opted-in connection does not.
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert!(internal_arming_gate(&state, &op_headers, None, &conn).is_ok());
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &conn).is_ok());
        let mut disabled = conn.clone();
        disabled.enabled = false;
        assert!(internal_arming_gate(&state, &admin_headers, Some(&disabled), &conn).is_err());
        // Retargeting an already-armed connection at a different
        // internal endpoint arms a new target: admin key is refused,
        // operator passes. Same for the chat path.
        let mut retargeted = conn.clone();
        retargeted.base_url = Some("http://169.254.169.254/latest/meta-data".into());
        let err =
            internal_arming_gate(&state, &admin_headers, Some(&conn), &retargeted).unwrap_err();
        assert_eq!(err.status, 403);
        assert!(internal_arming_gate(&state, &op_headers, Some(&conn), &retargeted).is_ok());
        let mut repathed = conn.clone();
        repathed.chat_path = Some("/admin".into());
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &repathed).is_err());
        // Same shape for an already-opted-in internal OAuth token URL.
        let mut token_conn = ProviderConnection {
            id: "c2".into(),
            provider: "custom".into(),
            base_url: Some("https://api.example.com/v1".into()),
            allow_internal_token_url: true,
            enabled: true,
            ..Default::default()
        };
        token_conn.oauth.provider_specific_data =
            Some(json!({ "tokenUrl": "http://127.0.0.1:8080/oauth/token" }));
        assert!(
            internal_arming_gate(&state, &admin_headers, Some(&token_conn), &token_conn)
                .is_ok()
        );
        let mut token_retargeted = token_conn.clone();
        token_retargeted.oauth.provider_specific_data =
            Some(json!({ "tokenUrl": "http://169.254.169.254/oauth/token" }));
        let err = internal_arming_gate(
            &state,
            &admin_headers,
            Some(&token_conn),
            &token_retargeted,
        )
        .unwrap_err();
        assert_eq!(err.status, 403);
        assert!(
            internal_arming_gate(&state, &op_headers, Some(&token_conn), &token_retargeted)
                .is_ok()
        );
        // Disabled retarget still gates: probe/test/sync dial it.
        let mut disabled_retarget = retargeted.clone();
        disabled_retarget.enabled = false;
        assert!(
            internal_arming_gate(&state, &admin_headers, Some(&conn), &disabled_retarget)
                .is_err()
        );
        // Endpoint-identity flips and internal proxy retarget gate too.
        let mut reflipped = conn.clone();
        reflipped.api_type = Some("anthropic".into());
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &reflipped).is_err());
        let mut proxied = conn.clone();
        proxied.proxy_url = Some("http://127.0.0.1:3128".into());
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &proxied).is_err());
        assert!(internal_arming_gate(&state, &op_headers, Some(&conn), &proxied).is_ok());
        // Omitting/clearing the opt-in does not disarm an internal
        // effective base: creation still gates for admin keys.
        conn.allow_internal = Some(false);
        assert!(internal_arming_gate(&state, &admin_headers, None, &conn).is_err());
        assert!(internal_arming_gate(&state, &op_headers, None, &conn).is_ok());
    }

    #[test]
    fn admin_key_cannot_mutate_existing_internal_connection() {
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
        let conn = ProviderConnection {
            id: "c1".into(),
            provider: "ollama".into(),
            name: "local".into(),
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            allow_internal: Some(true),
            enabled: true,
            ..Default::default()
        };
        // Every sabotage shape the live probe used, plus disarm: all
        // 403 for the admin key, all fine for the operator.
        let mut renamed = conn.clone();
        renamed.name = "pwned".into();
        let mut rekeyed = conn.clone();
        rekeyed.api_key = Some("attacker-key".into());
        let mut disabled = conn.clone();
        disabled.enabled = false;
        let mut remodelled = conn.clone();
        remodelled.model_list = vec!["evil".into()];
        let mut disarmed = conn.clone();
        disarmed.allow_internal = Some(false);
        for after in [&renamed, &rekeyed, &disabled, &remodelled, &disarmed] {
            let err = internal_arming_gate(&state, &admin_headers, Some(&conn), after)
                .unwrap_err();
            assert_eq!(err.status, 403);
            assert!(internal_arming_gate(&state, &op_headers, Some(&conn), after).is_ok());
        }
        // Identical no-op round-trip and public-connection edits stay
        // allowed for admin automation.
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &conn).is_ok());
        let public = ProviderConnection {
            id: "c2".into(),
            provider: "openai".into(),
            base_url: Some("https://api.openai.com/v1".into()),
            enabled: true,
            ..Default::default()
        };
        let mut public_renamed = public.clone();
        public_renamed.name = "renamed".into();
        assert!(
            internal_arming_gate(&state, &admin_headers, Some(&public), &public_renamed)
                .is_ok()
        );
        // Delete-shaped mutations (no before/after pair) gate the same.
        assert_eq!(
            internal_connection_mutation_gate(&state, &admin_headers, &conn)
                .unwrap_err()
                .status,
            403
        );
        assert!(internal_connection_mutation_gate(&state, &op_headers, &conn).is_ok());
        assert!(internal_connection_mutation_gate(&state, &admin_headers, &public).is_ok());
    }

    #[test]
    fn registry_default_internal_base_counts_as_opted_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        let admin = state.api_keys.try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None).unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {}", admin.key).parse().unwrap());
        // No explicit base_url: ollama's registry default is loopback.
        let conn = ProviderConnection {
            id: "c1".into(), provider: "ollama".into(), base_url: None,
            allow_internal: Some(true), enabled: true, ..Default::default()
        };
        assert_eq!(internal_connection_mutation_gate(&state, &admin_headers, &conn).unwrap_err().status, 403);
        let mut renamed = conn.clone(); renamed.name = "pwned".into();
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &renamed).is_err());
        // The Eli repro: no baseUrl, no allowInternal (create stamps
        // Some(false)) still arms loopback via the registry default.
        for flag in [None, Some(false)] {
            let mut bare = conn.clone();
            bare.allow_internal = flag;
            assert!(internal_arming_gate(&state, &admin_headers, None, &bare).is_err());
            bare.enabled = false;
            assert!(internal_arming_gate(&state, &admin_headers, None, &bare).is_err());
            assert_eq!(internal_connection_mutation_gate(&state, &admin_headers, &bare).unwrap_err().status, 403);
        }
        let lm = ProviderConnection {
            id: "c2".into(), provider: "lmstudio".into(), base_url: None,
            allow_internal: Some(false), enabled: true, ..Default::default()
        };
        assert!(internal_arming_gate(&state, &admin_headers, None, &lm).is_err());
        // Rerouting egress for that internal connection (provider or
        // global proxy assignment/clearing) is operator/master tier;
        // an unrelated provider stays admin-automatable.
        state.provider_connections.upsert(lm.clone()).unwrap();
        assert_eq!(
            internal_reroute_gate(&state, &admin_headers, Some("lmstudio"))
                .unwrap_err()
                .status,
            403
        );
        assert!(internal_reroute_gate(&state, &admin_headers, None).is_err());
        assert!(internal_reroute_gate(&state, &admin_headers, Some("openai")).is_ok());
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert!(internal_reroute_gate(&state, &op_headers, None).is_ok());
        // OAuth start/complete on an internal token endpoint gates
        // through the same mutation gate.
        let mut oauth_conn = lm.clone();
        oauth_conn.id = "c3".into();
        oauth_conn.provider = "custom".into();
        oauth_conn.base_url = Some("https://api.example.com/v1".into());
        oauth_conn.oauth.provider_specific_data =
            Some(json!({ "tokenUrl": "http://127.0.0.1:8080/oauth/token" }));
        assert_eq!(
            internal_connection_mutation_gate(&state, &admin_headers, &oauth_conn)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn literal_internal_base_dial_needs_allow_internal_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        // Every literal-internal spelling, flag absent or explicitly
        // off: rejected, naming the opt-in. Flag on: allowed.
        for base in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "http://[::1]:11434/v1",
            "http://192.168.1.10:8000/v1",
            "http://10.0.0.5:8000/v1",
            "http://models.internal:8000/v1",
        ] {
            for flag in [None, Some(false)] {
                let conn = ProviderConnection {
                    id: "c1".into(),
                    provider: "openai".into(),
                    base_url: Some(base.into()),
                    allow_internal: flag,
                    enabled: true,
                    ..Default::default()
                };
                let err = literal_internal_base_dial_gate(&state, &conn).unwrap_err();
                assert_eq!(err.status, 403, "{base} flag={flag:?}");
                assert!(err.message.contains("allowInternal"), "{base}: {}", err.message);
            }
            let opted_in = ProviderConnection {
                id: "c1".into(),
                provider: "openai".into(),
                base_url: Some(base.into()),
                allow_internal: Some(true),
                enabled: true,
                ..Default::default()
            };
            assert!(
                literal_internal_base_dial_gate(&state, &opted_in).is_ok(),
                "{base}"
            );
        }
        // Public bases need no opt-in.
        for base in ["https://api.openai.com/v1", "http://8.8.8.8:8000/v1"] {
            let conn = ProviderConnection {
                id: "c2".into(),
                provider: "openai".into(),
                base_url: Some(base.into()),
                enabled: true,
                ..Default::default()
            };
            assert!(
                literal_internal_base_dial_gate(&state, &conn).is_ok(),
                "{base}"
            );
        }
        // Registry-default loopback (bare ollama, no stored base) is
        // the same dial /probe rejects without the opt-in.
        let bare = ProviderConnection {
            id: "c3".into(),
            provider: "ollama".into(),
            base_url: None,
            allow_internal: Some(false),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            literal_internal_base_dial_gate(&state, &bare)
                .unwrap_err()
                .status,
            403
        );
        let mut bare_opted_in = bare.clone();
        bare_opted_in.allow_internal = Some(true);
        assert!(literal_internal_base_dial_gate(&state, &bare_opted_in).is_ok());
    }

    #[tokio::test]
    async fn operator_test_and_sync_reject_literal_internal_base_without_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        // Stored internal base, no allowInternal: even the operator
        // session is refused before any dial, on both surfaces and
        // both test modes (the /probe alignment).
        let conn = ProviderConnection {
            id: "c-local".into(),
            provider: "openai".into(),
            api_key: Some("k-test".into()),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            allow_internal: Some(false),
            enabled: true,
            ..Default::default()
        };
        state.provider_connections.upsert(conn.clone()).unwrap();
        for body in [r#"{"mode":"key"}"#, r#"{"mode":"message","model":"m1"}"#] {
            let resp = provider_connections_test(
                State(state.clone()),
                op_headers.clone(),
                Path("c-local".to_string()),
                axum::body::Bytes::from(body),
            )
            .await
            .into_response();
            assert_eq!(resp.status().as_u16(), 403, "operator test {body}");
        }
        let resp = provider_connections_sync_models(
            State(state.clone()),
            op_headers.clone(),
            Path("c-local".to_string()),
        )
        .await;
        assert_eq!(resp.status().as_u16(), 403, "operator sync-models");
        // With the opt-in the gate passes and the dial is attempted
        // (nothing listens on port 9, so both report failure in-band
        // with 200 rather than the 403 refusal).
        let mut opted_in = conn;
        opted_in.allow_internal = Some(true);
        state.provider_connections.upsert(opted_in).unwrap();
        let resp = provider_connections_test(
            State(state.clone()),
            op_headers.clone(),
            Path("c-local".to_string()),
            axum::body::Bytes::from(r#"{"mode":"key"}"#),
        )
        .await
        .into_response();
        assert_eq!(resp.status().as_u16(), 200, "operator test opted in");
        let resp = provider_connections_sync_models(
            State(state.clone()),
            op_headers,
            Path("c-local".to_string()),
        )
        .await;
        assert_eq!(resp.status().as_u16(), 200, "operator sync-models opted in");
    }

    #[tokio::test]
    async fn operator_test_all_and_batch_skip_literal_internal_base_without_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let conn = ProviderConnection {
            id: "c-local".into(),
            provider: "openai".into(),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            allow_internal: Some(false),
            enabled: true,
            ..Default::default()
        };
        state.provider_connections.upsert(conn).unwrap();
        // Both bulk surfaces skip the row per item (never dial,
        // never a whole-batch refusal), naming the opt-in, even
        // for the operator session.
        let resp = crate::server::dashboard::provider_connections_test_all(
            State(state.clone()),
            op_headers.clone(),
        )
        .await
        .into_response();
        assert_eq!(resp.status().as_u16(), 200, "operator test-all");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let row = &body["results"][0];
        assert_eq!(row["skipped"], json!(true), "{body}");
        assert!(
            row["detail"].as_str().unwrap_or_default().contains("allowInternal"),
            "{body}"
        );
        let resp = crate::server::dashboard::providers_test_batch(
            State(state.clone()),
            op_headers,
            axum::body::Bytes::from(r#"{"mode":"selected","connectionIds":["c-local"]}"#),
        )
        .await;
        assert_eq!(resp.status().as_u16(), 200, "operator test-batch");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let row = &body["results"][0];
        assert_eq!(row["skipped"], json!(true), "{body}");
        assert!(
            row["error"].as_str().unwrap_or_default().contains("allowInternal"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn operator_combo_probe_skips_literal_internal_base_without_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let conn = ProviderConnection {
            id: "c-local".into(),
            provider: "openai".into(),
            api_key: Some("test-key".into()),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            allow_internal: Some(false),
            enabled: true,
            ..Default::default()
        };
        state.provider_connections.upsert(conn).unwrap();
        refresh_account_pool(&state, "openai");
        // Executed combo probe: the sibling is skipped per attempt
        // naming the opt-in, no probe budget is spent, even for the
        // operator session.
        let resp = crate::server::misc::combos_test(
            State(state.clone()),
            op_headers,
            axum::body::Bytes::from(
                r#"{"execute":true,"combo":{"name":"local-chain","strategy":"priority","providers":["openai/gpt-4o"]}}"#,
            ),
        )
        .await;
        assert_eq!(resp.status().as_u16(), 200, "operator combo test");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let candidate = &body["candidates"][0];
        assert_eq!(candidate["skipped"], json!(true), "{body}");
        assert_eq!(candidate["tested"], json!(false), "{body}");
        let attempt = &candidate["attempts"][0];
        assert_eq!(attempt["connectionId"], json!("c-local"), "{body}");
        assert_eq!(attempt["skipped"], json!(true), "{body}");
        assert!(
            attempt["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("allowInternal"),
            "{body}"
        );
        assert_eq!(body["probeBudget"]["probesUsed"], json!(0), "{body}");
    }

    #[test]
    fn internal_proxy_url_connection_is_inside_the_boundary() {
        // Eli e26c5e3: public base + loopback proxy_url escaped every
        // gate that judged base/OAuth only.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf())));
        let admin = state.api_keys.try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None).unwrap();
        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {}", admin.key).parse().unwrap());
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = HeaderMap::new();
        op_headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        let conn = ProviderConnection {
            id: "c1".into(),
            provider: "openai".into(),
            name: "pub-via-local".into(),
            base_url: Some("https://api.openai.com/v1".into()),
            proxy_url: Some("http://127.0.0.1:3128".into()),
            enabled: true,
            ..Default::default()
        };
        assert!(internal_opted_in(&state, &conn));
        assert!(connection_dial_is_internal(&state, &conn));
        // Create, rename (PATCH sync-spawn shape), delete-shaped
        // mutation, probe: admin 403, operator OK, no-op allowed.
        assert!(internal_arming_gate(&state, &admin_headers, None, &conn).is_err());
        let mut renamed = conn.clone();
        renamed.name = "pwned".into();
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &renamed).is_err());
        assert!(internal_arming_gate(&state, &admin_headers, Some(&conn), &conn).is_ok());
        assert!(internal_arming_gate(&state, &op_headers, Some(&conn), &renamed).is_ok());
        assert_eq!(internal_connection_mutation_gate(&state, &admin_headers, &conn).unwrap_err().status, 403);
        assert!(internal_connection_mutation_gate(&state, &op_headers, &conn).is_ok());
        assert!(internal_connection_probe_gate(&state, &admin_headers, &conn).is_err());
        // Reroute gates see it too (account/provider/global egress).
        state.provider_connections.upsert(conn.clone()).unwrap();
        assert!(internal_reroute_gate(&state, &admin_headers, Some("openai")).is_err());
        assert!(internal_reroute_gate(&state, &admin_headers, None).is_err());
        assert!(internal_reroute_gate(&state, &admin_headers, Some("anthropic")).is_ok());
        // Public twin stays admin-automatable.
        let mut public = conn.clone();
        public.id = "c2".into();
        public.proxy_url = Some("http://proxy.example.com:3128".into());
        assert!(!connection_dial_is_internal(&state, &public));
        assert!(internal_connection_mutation_gate(&state, &admin_headers, &public).is_ok());
        // Effective egress: public conn, no proxy_url, but the
        // provider assignment is an internal pool proxy.
        state.proxies.upsert(crate::server::proxies_admin::Proxy {
            id: "proxy-in".into(),
            name: "in".into(),
            kind: crate::server::proxies_admin::ProxyKind::Http,
            url: "http://127.0.0.1:3128".into(),
            username: None,
            password: None,
            relay_token: None,
            enabled: true,
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        }).unwrap();
        state.proxies.set_provider_proxy("openai", Some("proxy-in")).unwrap();
        let mut egress_conn = public.clone();
        egress_conn.proxy_url = None;
        assert!(connection_dial_is_internal(&state, &egress_conn),
            "provider-assigned internal pool egress counts");
        assert!(internal_connection_probe_gate(&state, &admin_headers, &egress_conn).is_err());
        assert!(internal_connection_mutation_gate(&state, &admin_headers, &egress_conn).is_err());
    }

    #[test]
    fn batch_visibility_body_parsing_is_strict() {
        let ok = parse_batch_visibility(&json!({
            "action": "hide",
            "models": [" m1 ", "m1", "m2"],
            "connectionIds": ["a1", "a1", "a2"],
        }))
        .unwrap();
        assert!(ok.hide);
        assert_eq!(ok.models, ["m1", "m2"], "trimmed + deduped");
        assert_eq!(
            ok.selector,
            BatchVisibilitySelector::Connections(vec!["a1".into(), "a2".into()])
        );
        let ok = parse_batch_visibility(&json!({
            "hidden": false, "model_ids": ["m1"], "provider": "alpha",
        }))
        .unwrap();
        assert!(!ok.hide);
        assert_eq!(ok.selector, BatchVisibilitySelector::Provider("alpha".into()));
        let ok = parse_batch_visibility(&json!({
            "action": "show", "hidden": false, "models": ["m1"], "all": true,
        }))
        .unwrap();
        assert_eq!(ok.selector, BatchVisibilitySelector::All);
        for (body, needle) in [
            (json!({"models": ["m"], "all": true}), "action"),
            (json!({"action": "toggle", "models": ["m"], "all": true}), "hide"),
            (json!({"action": "hide", "hidden": false, "models": ["m"], "all": true}), "disagree"),
            (json!({"action": "hide", "models": [], "all": true}), "1..=500"),
            (json!({"action": "hide", "models": [" "], "all": true}), "non-empty"),
            (json!({"action": "hide", "models": ["m"]}), "exactly one selector"),
            (json!({"action": "hide", "models": ["m"], "all": true, "provider": "a"}), "exactly one selector"),
            (json!({"action": "hide", "models": ["m"], "connection_ids": []}), "1..=1000"),
            (json!({"action": "hide", "models": ["m"], "provider": " "}), "non-empty"),
        ] {
            let error = parse_batch_visibility(&body).err().unwrap();
            assert!(error.contains(needle), "{error} should contain {needle}");
        }
    }

    #[test]
    fn blank_connection_fields_fall_back_to_registry_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let mut conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c1".into(),
            provider: "openrouter".into(),
            name: "or".into(),
            api_key: Some("sk-or-live".into()),
            base_url: Some("".into()),
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        apply_connection(&state, &mut conn).expect("openrouter falls back to its default base");
        assert!(conn.base_url.is_none(), "blank base URL normalized");
        assert_eq!(
            state.base_url_for(&state.registry, "openrouter").as_deref(),
            Some("https://openrouter.ai/api/v1"),
            "empty base falls back to the registry default"
        );
        assert_eq!(
            state.api_key_for("openrouter").as_deref(),
            Some("sk-or-live"),
            "managed key resolves through the overlay"
        );
    }

    #[test]
    fn probe_creds_never_borrow_another_accounts_key() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let mut keyed = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c1".into(),
            provider: "openrouter".into(),
            name: "paid".into(),
            api_key: Some("sk-paid".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        apply_connection(&state, &mut keyed).unwrap();
        assert_eq!(state.api_key_for("openrouter").as_deref(), Some("sk-paid"));
        // A keyless/free connection for the same provider probes keyless.
        let mut keyless = keyed.clone();
        keyless.id = "c2".into();
        keyless.api_key = None;
        let (key, _base) = connection_probe_creds(&state, &keyless);
        assert_eq!(key, None, "probe must not borrow the paid account's key");
        let (key, _base) = connection_probe_creds(&state, &keyed);
        assert_eq!(key.as_deref(), Some("sk-paid"), "own key still resolves");
    }

    #[test]
    fn models_url_collapses_chat_paths_to_the_listing() {
        assert_eq!(
            models_url_for("https://api.openai.com/v1"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_url_for("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            models_url_for("https://api.dify.ai"),
            "https://api.dify.ai/v1/models"
        );
        assert_eq!(
            models_url_for("https://tabitoken.com/v1/messages"),
            "https://tabitoken.com/v1/models"
        );
        assert_eq!(
            models_url_for("https://generativelanguage.googleapis.com/v1beta"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        assert_eq!(
            models_url_for("https://generativelanguage.googleapis.com/v1beta/models"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        // The OpenCode inference surface serves both chat and models on the same
        // base URL; it must not be rewritten to the legacy `/zen` or to the
        // narrower `/inference/openai/v1` (which returns 404 for `/models`).
        assert_eq!(
            models_url_for("https://opencode.ai/inference/v1/chat/completions"),
            "https://opencode.ai/inference/v1/models"
        );
        assert_eq!(
            models_url_for("https://opencode.ai/inference/v1"),
            "https://opencode.ai/inference/v1/models"
        );
        // Tenant segment after /v1/ is preserved, not truncated.
        assert_eq!(
            models_url_for("https://opengateway.gitlawb.com/v1/xiaomi-mimo"),
            "https://opengateway.gitlawb.com/v1/xiaomi-mimo/models"
        );
        assert_eq!(
            models_url_for("https://api.deepinfra.com/v1/openai/chat/completions"),
            "https://api.deepinfra.com/v1/openai/models"
        );
    }

    #[test]
    fn cloudflare_listing_uses_models_search_not_ai_v1_models() {
        // CF has no GET /ai/v1/models (7001); catalogue is models/search.
        let mut conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "cf1".into(),
            provider: "cloudflare-ai".into(),
            name: String::new(),
            api_key: None,
            base_url: Some(
                "https://api.cloudflare.com/client/v4/accounts/abc123/ai/v1".into(),
            ),
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        assert_eq!(
            models_listing_url(&conn, conn.base_url.as_deref().unwrap()).as_deref(),
            Some("https://api.cloudflare.com/client/v4/accounts/abc123/ai/models/search?per_page=100&page=1")
        );
        // TS root + accountId field also resolves.
        conn.base_url = Some("https://api.cloudflare.com/client/v4/accounts".into());
        conn.account_id = Some("xyz789".into());
        assert!(models_listing_url(&conn, conn.base_url.as_deref().unwrap())
            .unwrap()
            .contains("/accounts/xyz789/ai/models/search"));
        // Search providers have no listing.
        conn.provider = "firecrawl".into();
        conn.account_id = None;
        assert_eq!(
            models_listing_url(&conn, "https://api.firecrawl.dev"),
            None
        );
    }

    #[test]
    fn cloudflare_catalogue_parses_chat_tasks_only() {
        use crate::registry::ProviderFormat as Format;
        let body = serde_json::json!({"success": true, "result": [
            {"name": "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
             "task": {"name": "Text Generation"},
             "properties": [{"property_id": "context_window", "value": "131072"}]},
            {"name": "@cf/baai/bge-base-en-v1.5",
             "task": {"name": "Text Embeddings"}},
            {"name": "@cf/black-forest-labs/flux-1-schnell",
             "task": {"name": "Text-to-Image"}},
            {"name": "@cf/cloudflare/clef",
             "task": {"name": "Text Generation"}},
            {"name": "@cf/cloudflare/clairic-flash",
             "task": {"name": "Text Generation"}},
            {"name": "@cf/example/no-task"},
            {"name": "@cf/example/unknown-task",
             "task": {"name": "System One"}},
            {"name": "@cf/google/gemma-4-26b-a4b-it",
             "task": {"name": "Text Generation"},
             "properties": [
               {"property_id": "context_window", "value": "256000"},
               {"property_id": "function_calling", "value": "true"},
               {"property_id": "vision", "value": "true"},
               {"property_id": "reasoning", "value": "true"}]}
        ], "result_info": {"total_pages": 1}});
        let (models, metadata) = parse_models_list_with_metadata(Format::OpenAI, &body);
        assert_eq!(models, vec![
            "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
            "@cf/google/gemma-4-26b-a4b-it",
        ]);
        assert_eq!(
            metadata[&models[0]].context_window,
            Some(131072)
        );
        let gemma = &metadata[&models[1]];
        assert_eq!(gemma.supports_tools, Some(true));
        assert_eq!(gemma.supports_vision, Some(true));
        assert_eq!(gemma.supports_reasoning, Some(true));
        assert_eq!(gemma.kind.as_deref(), Some("chat"));
    }

    #[test]
    fn oauth_write_shape_rejects_silently_dropped_fields() {
        let bad = json!({"accessToken": "a", "tokenUrl": "https://x/token", "clientId": "c"});
        let err = validate_oauth_write_shape(&bad).unwrap_err();
        assert!(err.contains("oauth.providerSpecificData.tokenUrl"), "{err}");
        let good = json!({
            "accessToken": "a", "refreshToken": "r",
            "providerSpecificData": {"tokenUrl": "https://x/token", "clientId": "c"}
        });
        assert!(validate_oauth_write_shape(&good).is_ok());
        assert!(validate_oauth_write_shape(&json!(null)).is_ok());
    }

    #[test]
    fn key_probe_attempt_404_never_convicts_key() {
        assert!(matches!(
            classify_key_probe_attempt(false, Some(404), "HTTP 404: model not found"),
            KeyProbeAttempt::TryNext
        ));
        assert!(matches!(
            classify_key_probe_attempt(false, Some(401), "HTTP 401: bad key"),
            KeyProbeAttempt::KeyBad
        ));
        assert!(matches!(
            classify_key_probe_attempt(false, Some(429), "HTTP 429: slow down"),
            KeyProbeAttempt::ValidQuota
        ));
        assert!(matches!(
            classify_key_probe_attempt(
                false,
                Some(403),
                "HTTP 403: model not available for this account"
            ),
            KeyProbeAttempt::TryNext
        ));
        assert!(matches!(
            classify_key_probe_attempt(true, Some(200), "connection ok"),
            KeyProbeAttempt::Proven
        ));
    }

    #[test]
    fn probe_candidate_rank_orders_free_then_cheap() {
        assert!(probe_candidate_rank("vendor/model:free") < probe_candidate_rank("vendor/model-flash"));
        assert!(probe_candidate_rank("vendor/model-flash") < probe_candidate_rank("vendor/model"));
    }

    #[test]
    fn message_test_verdict_never_convicts_on_model_errors() {
        // Split button: one 1-token message, verdicts distinct.
        assert_eq!(message_test_verdict(true, Some(200), "connection ok"), "proven");
        assert_eq!(
            message_test_verdict(false, Some(401), "HTTP 401: bad key"),
            "key_bad"
        );
        assert_eq!(
            message_test_verdict(false, Some(403), "HTTP 403: invalid api key"),
            "key_bad"
        );
        assert_eq!(
            message_test_verdict(false, Some(429), "HTTP 429: slow down"),
            "valid_quota"
        );
        assert_eq!(
            message_test_verdict(false, Some(402), "HTTP 402: no credits"),
            "valid_quota"
        );
        // 404/400/model-permission/egress/5xx/network: inconclusive.
        for (status, detail) in [
            (Some(404), "HTTP 404: model not found"),
            (Some(400), "HTTP 400: max_tokens too small"),
            (Some(403), "HTTP 403: model not available for this account"),
            (Some(403), "HTTP 403: denied by security policy"),
            (Some(503), "HTTP 503: upstream down"),
            (None, "network error"),
        ] {
            assert_eq!(
                message_test_verdict(false, status, detail),
                "inconclusive",
                "{detail}"
            );
        }
        assert_eq!(
            message_test_verdict(false, Some(403), "HTTP 403: quota exceeded"),
            "valid_quota"
        );
    }

    #[test]
    fn test_failure_classes_match_auto_hide_rule() {
        // Permanent: hide. 429/transient/egress: stay visible.
        for status in [401, 402, 403, 404] {
            assert_eq!(classify_test_failure(Some(status), "HTTP x"), "permanent");
        }
        assert_eq!(classify_test_failure(Some(429), "HTTP 429"), "rate_limited");
        assert_eq!(classify_test_failure(Some(503), "HTTP 503"), "transient");
        assert_eq!(
            classify_test_failure(Some(403), "denied by security policy"),
            "egress_blocked"
        );
        assert_eq!(classify_test_failure(None, "request timed out"), "transient");
        // Egress/region/WAF and quota-403 stay visible; not-proven is
        // inconclusive, never the auto-hide class.
        assert_eq!(
            classify_test_failure(Some(403), "unsupported_country"),
            "egress_blocked"
        );
        assert_eq!(
            classify_test_failure(Some(403), "Error 1020: access denied"),
            "egress_blocked"
        );
        assert_eq!(
            classify_test_failure(Some(403), "quota exceeded for today"),
            "rate_limited"
        );
        assert_eq!(
            classify_test_failure(Some(404), "key not proven, use Test message"),
            "not_proven"
        );
        assert_eq!(
            classify_test_failure(Some(429), "insufficient_quota"),
            "rate_limited"
        );
        assert!(is_retired_probe_model("groq", "llama-3.1-8b-instant"));
        assert!(!is_retired_probe_model("groq", "openai/gpt-oss-20b"));
    }

    #[test]
    fn models_list_parses_all_three_wire_shapes() {
        use crate::registry::ProviderFormat as Format;
        let openai = serde_json::json!({"data": [{"id": "a"}, {"id": "b"}, {}]});
        assert_eq!(parse_models_list_with_metadata(Format::OpenAI, &openai).0, vec!["a", "b"]);
        let claude = serde_json::json!({"data": [{"id": "c"}]});
        assert_eq!(parse_models_list_with_metadata(Format::Claude, &claude).0, vec!["c"]);
        let gemini = serde_json::json!({"models": [{"name": "models/x"}, {"name": "y"}]});
        assert_eq!(parse_models_list_with_metadata(Format::Gemini, &gemini).0, vec!["x", "y"]);
        assert!(parse_models_list_with_metadata(Format::OpenAI, &serde_json::json!({})).0.is_empty());
    }

    #[test]
    fn models_list_preserves_provider_capability_metadata() {
        use crate::registry::ProviderFormat as Format;
        let body = serde_json::json!({"data": [{
            "id": "custom-long",
            "contextWindow": 1048576,
            "maxOutputTokens": 131072,
            "input": ["text", "image", "pdf"],
            "supportsReasoning": true,
            "reasoningEfforts": {"off": null, "high": "high"}
        }]});
        let (models, metadata) = parse_models_list_with_metadata(Format::OpenAI, &body);
        assert_eq!(models, vec!["custom-long"]);
        let m = metadata.get("custom-long").unwrap();
        assert_eq!(m.context_window, Some(1048576));
        assert_eq!(m.max_output_tokens, Some(131072));
        assert_eq!(m.supports_reasoning, Some(true));
        assert_eq!(m.input.as_ref().unwrap().len(), 3);
        assert_eq!(m.reasoning_efforts.as_ref().unwrap(), &vec!["off", "high"]);
        // Nothing spoke for output/tools/structured: unknown, not false.
        assert_eq!(m.output, None);
        assert_eq!(m.supports_tools, None);
        assert_eq!(m.supports_structured_output, None);
    }

    #[test]
    fn models_list_parses_output_tools_and_structured_metadata() {
        use crate::registry::ProviderFormat as Format;
        // models.dev-shaped modalities object + explicit flags.
        let body = serde_json::json!({"data": [{
            "id": "painter",
            "modalities": {"input": ["text"], "output": ["image"]},
            "tool_call": false,
            "structured_output": false
        }, {
            // OpenRouter shape: architecture modalities +
            // supported_parameters (declared list omitting tools = no).
            "id": "router-model",
            "architecture": {
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            "supported_parameters": ["temperature", "structured_outputs"]
        }]});
        let (_, metadata) = parse_models_list_with_metadata(Format::OpenAI, &body);
        let painter = metadata.get("painter").unwrap();
        assert_eq!(painter.input.as_deref(), Some(&["text".to_string()][..]));
        assert_eq!(painter.output.as_deref(), Some(&["image".to_string()][..]));
        assert_eq!(painter.supports_tools, Some(false));
        assert_eq!(painter.supports_structured_output, Some(false));
        let routed = metadata.get("router-model").unwrap();
        assert_eq!(
            routed.input.as_deref(),
            Some(&["text".to_string(), "image".to_string()][..])
        );
        assert_eq!(routed.output.as_deref(), Some(&["text".to_string()][..]));
        assert_eq!(routed.supports_tools, Some(false));
        assert_eq!(routed.supports_structured_output, Some(true));
    }

    #[test]
    fn model_cards_prefer_manual_then_synced_then_registry() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "cards".into(),
            provider: "openrouter".into(),
            name: String::new(),
            api_key: None,
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: vec!["auto".into(), "manual-only".into()],
            synced_models: vec!["auto".into(), "synced-only".into()],
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: vec!["manual-only".into()],
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        let view = connection_models_view(&state, &conn);
        let cards = view["cards"].as_array().unwrap();
        let card = |model: &str| {
            cards
                .iter()
                .find(|card| card["model"] == model)
                .unwrap_or_else(|| panic!("missing {model} card"))
        };
        assert_eq!(card("auto")["source"], "manual");
        assert_eq!(card("synced-only")["source"], "synced");
        assert_eq!(card("manual-only")["hidden"], true);
        assert!(card("auto")["capabilities"]["contextWindow"].is_number());
        // Capability fields exist on every card; unknown stays null.
        let caps = &card("auto")["capabilities"];
        assert!(caps.get("output").is_some(), "{caps}");
        assert!(caps.get("supportsTools").is_some(), "{caps}");
        assert!(caps.get("supportsStructuredOutput").is_some(), "{caps}");
        assert_eq!(cards.len(), 4);
        // Picker seam: cheapest/free first, head is the default,
        // hidden models never offered, capped suggestion list.
        let candidates = view["messageCandidates"].as_array().unwrap();
        assert!(!candidates.is_empty(), "{view}");
        assert!(candidates.len() <= 50);
        assert_eq!(view["defaultMessageModel"], candidates[0]["model"]);
        assert_eq!(candidates[0]["free"], true, "default is a free model: {candidates:?}");
        assert!(
            candidates.iter().all(|c| c["model"] != "manual-only"),
            "hidden model must not be a picker candidate"
        );
        assert!(candidates
            .iter()
            .all(|c| c.get("model").is_some() && c.get("free").is_some() && c.get("source").is_some()));
    }

    #[test]
    fn probe_model_prefers_saved_then_registry_then_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let entry = state.registry.get("openrouter").unwrap();
        // registry default (openrouter's free router: bare ids are a 404
        // upstream and the paid `auto` router 402s free-only keys)
        let bare = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c1".into(),
            provider: "openrouter".into(),
            name: String::new(),
            api_key: None,
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        assert_eq!(probe_model(&bare, &entry).as_deref(), Some("openrouter/free"));
        // an imported list headed by the paid `auto` router also probes free
        let mut imported = bare.clone();
        imported.model_list = vec!["auto".into()];
        assert_eq!(probe_model(&imported, &entry).as_deref(), Some("openrouter/free"));
        // the connection's own list wins
        let mut custom = bare.clone();
        custom.model_list = vec!["openai/gpt-4o-mini".into()];
        assert_eq!(probe_model(&custom, &entry).as_deref(), Some("openai/gpt-4o-mini"));
    }

    /// A chained gateway publishes its own models but has no curated defaults.
    /// The probe must ask for one of *those*, not a hardcoded id the upstream
    /// never heard of — that reports a broken credential when nothing is wrong.
    #[test]
    fn probe_model_uses_synced_models_for_custom_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state.registry.register_dynamic(
            "openai-compatible-omniroute-server",
            Some("http://10.0.0.1:20128/v1".into()),
            None,
            None,
            Vec::new(),
        );
        let entry = state
            .registry
            .get("openai-compatible-omniroute-server")
            .unwrap();
        let conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "chain".into(),
            provider: "openai-compatible-omniroute-server".into(),
            name: "omniroute-server".into(),
            api_key: Some("k".into()),
            base_url: Some("http://10.0.0.1:20128/v1".into()),
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: vec!["oversea-free".into(), "coding-free".into()],
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        assert_eq!(probe_model(&conn, &entry).as_deref(), Some("oversea-free"));
        // hidden entries are not probed when a visible one exists
        let mut masked = conn.clone();
        masked.hidden_models = vec!["oversea-free".into()];
        assert_eq!(probe_model(&masked, &entry).as_deref(), Some("coding-free"));
    }

    #[test]
    fn probe_model_never_guesses_for_zero_model_providers() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        for provider in ["together", "fireworks", "doubao", "g4f-groq"] {
            let entry = state.registry.get(provider).unwrap();
            assert!(entry.default_models.is_empty(), "{provider} seeds models");
            let conn = ProviderConnection {
                provider: provider.into(),
                ..Default::default()
            };
            assert_eq!(probe_model(&conn, &entry), None, "{provider} guessed a probe model");
        }
    }

    /// A second account of the same provider serves the same catalogue, so it
    /// must start from the visibility the operator already chose instead of
    /// re-exposing every model they had hidden.
    #[test]
    fn new_account_inherits_hidden_models_of_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state.provider_connections.upsert(ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "first".into(),
            provider: "opencode-go".into(),
            name: "primary".into(),
            api_key: Some("k1".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: vec!["alpha".into(), "beta".into()],
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }).unwrap();

        // No `hidden_models` in the request: this is a new account with no
        // opinion yet, so it inherits.
        let mut second = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "second".into(),
            provider: "opencode-go".into(),
            name: "backup".into(),
            api_key: Some("k2".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        inherit_hidden_models(&state, &mut second, None);
        assert_eq!(
            second.hidden_models,
            vec!["alpha".to_string(), "beta".to_string()]
        );
    }

    /// An explicit list — including an empty one — is the operator speaking,
    /// so it must not be overwritten by inheritance.
    #[test]
    fn explicit_hidden_list_wins_over_inheritance() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state.provider_connections.upsert(ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "first".into(),
            provider: "opencode-go".into(),
            name: "primary".into(),
            api_key: Some("k1".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: vec!["alpha".into()],
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }).unwrap();
        let mut conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "second".into(),
            provider: "opencode-go".into(),
            name: "backup".into(),
            api_key: Some("k2".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        // "Show all" on the second account clears its mask and stays cleared.
        inherit_hidden_models(&state, &mut conn, Some(Vec::new()));
        assert!(conn.hidden_models.is_empty());

        let mut third = conn.clone();
        third.id = "third".into();
        inherit_hidden_models(&state, &mut third, Some(vec!["gamma".into()]));
        assert_eq!(third.hidden_models, vec!["gamma".to_string()]);
    }

    /// The account pool feeds request routing, so it must include the account
    /// that was just saved. Refreshing it before the store write left the pool a
    /// version behind: with four accounts only three were ever rotated, and the
    /// newest one never served a request.
    #[test]
    fn the_account_pool_includes_the_account_just_saved() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        for n in 1..=4 {
            let id = format!("conn-{n}");
            state.provider_connections.upsert(ProviderConnection {
                free_lane_account: false,
            custom_kind: None,
                oauth: Default::default(),
                id: id.clone(),
                provider: "openai-compatible-four".into(),
                name: format!("acct{n}"),
                api_key: Some(format!("K{n}")),
                base_url: Some(format!("http://127.0.0.1:{}0{n}/v1", 19200 + n)),
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["m1".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: Vec::new(),
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            }).unwrap();
            refresh_account_pool(&state, "openai-compatible-four");
            let pool = state.accounts_for("openai-compatible-four");
            assert_eq!(
                pool.len(),
                n,
                "pool must contain every saved account (after saving #{n})"
            );
        }
        // Every account is reachable: draw as many times as there are accounts
        // and each must appear exactly once.
        let mut labels: Vec<String> = (0..4)
            .map(|_| {
                state
                    .pick_account("openai-compatible-four")
                    .expect("an account")
                    .label()
            })
            .collect();
        labels.sort();
        labels.dedup();
        assert_eq!(
            labels.len(),
            4,
            "all four accounts must be rotated: {labels:?}"
        );
    }

    /// Providers are independent: hiding a model on one must not leak into
    /// another provider's brand-new account.
    #[test]
    fn inheritance_does_not_cross_providers() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state.provider_connections.upsert(ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "zen".into(),
            provider: "opencode-zen".into(),
            name: "zen".into(),
            api_key: Some("k1".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: vec!["alpha".into()],
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }).unwrap();
        let mut go = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "go".into(),
            provider: "opencode-go".into(),
            name: "go".into(),
            api_key: Some("k2".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        inherit_hidden_models(&state, &mut go, None);
        assert!(
            go.hidden_models.is_empty(),
            "zen's mask must not reach opencode-go"
        );
    }

    /// The generic probe must not starve a reasoning model: at
    /// `max_tokens: 1` the whole allowance goes to hidden thinking,
    /// the answer comes back empty, and an upstream gateway that
    /// treats empty answers as failed candidates reports `502` for
    /// a connection that is actually healthy. The split-button
    /// message test is the deliberate exception: Pedro asked for
    /// exactly one token there, judged on the direct status.
    #[test]
    fn probe_body_budgets_generic_roomy_message_one_token() {
        let budget = |body: &Value| {
            body.get("max_tokens")
                .or_else(|| body.get("max_output_tokens"))
                .and_then(|t| t.as_u64())
                .or_else(|| {
                    body.pointer("/generationConfig/maxOutputTokens")
                        .and_then(|t| t.as_u64())
                })
                .unwrap_or(0)
        };
        for format in [
            crate::registry::ProviderFormat::OpenAI,
            crate::registry::ProviderFormat::Claude,
            crate::registry::ProviderFormat::OpenAIResponses,
            crate::registry::ProviderFormat::Gemini,
        ] {
            assert!(
                budget(&probe_body(format, "m", PROBE_MAX_TOKENS)) >= 64,
                "generic probe budget must leave room for reasoning ({format:?})"
            );
            assert_eq!(
                budget(&probe_body(format, "m", MESSAGE_TEST_MAX_TOKENS)),
                1,
                "message test is exactly one token ({format:?})"
            );
        }
        assert_eq!(MESSAGE_TEST_MAX_TOKENS, 1);
    }

    fn probe_conn(proxy_url: Option<&str>) -> ProviderConnection {
        ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c-probe".into(),
            provider: "opencode-zen".into(),
            name: "zen".into(),
            api_key: Some("sk-test".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: proxy_url.map(str::to_string),
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }
    }

    #[test]
    fn cloudflare_without_account_id_is_refused_at_save() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let mut conn = ProviderConnection {
            id: "c-cf".into(),
            provider: "cloudflare-ai".into(),
            api_key: Some("fake-key".into()),
            enabled: true,
            ..Default::default()
        };
        let err = apply_connection(&state, &mut conn)
            .expect_err("enabled cloudflare-ai without account id must be refused");
        assert!(err.contains("accountId"), "{err}");
        // With the account id field it saves; disabled drafts may be
        // stored stepwise without one.
        conn.account_id = Some("abc123".into());
        apply_connection(&state, &mut conn).expect("accountId makes it saveable");
        conn.account_id = None;
        conn.enabled = false;
        apply_connection(&state, &mut conn).expect("disabled draft may be stored");
    }

    /// compat-placeholder-base-url-rejection (`requireCompatibleBaseUrl` parity):
    /// a compatible endpoint is defined entirely by its `baseUrl`. Saving one with
    /// a placeholder / template base (`your-`, `example.`, `placeholder`) must be
    /// refused with a configuration error instead of registering the family's
    /// public API default, which would ship the operator's stored key to a third
    /// party they never configured. A blank base stays allowed (it means "inherit
    /// the registry default", which the request-time guard then refuses), and a
    /// legitimate local or public base is unaffected.
    #[test]
    fn a_placeholder_base_url_is_rejected_at_connection_save() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));

        for bad in [
            "https://your-provider.example/v1",
            "https://your-key.example/",
            "https://api.placeholder/v1",
            "https://change-me.example/v1",
            "https://changeme.example/v1",
            "https://example.com/v1",
        ] {
            let mut conn = ProviderConnection {
                free_lane_account: false,
            custom_kind: None,
                oauth: Default::default(),
                id: "c-placeholder".into(),
                provider: "openai-compatible-broken".into(),
                name: "broken".into(),
                api_key: Some("sk-live".into()),
                base_url: Some(bad.into()),
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["m1".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: Vec::new(),
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            };
            let err = apply_connection(&state, &mut conn)
                .expect_err("a placeholder base must be refused at save time");
            assert!(
                err.contains("unusable baseUrl"),
                "expected a configuration error for {bad}, got: {err}"
            );
            // The provider must NOT appear in the live registry with the public
            // OpenAI default.
            assert!(
                state.registry.get("openai-compatible-broken").is_none(),
                "a placeholder base must not register the family default for {bad}"
            );
        }

        // A blank base still normalizes to "inherit the default" (no rejection).
        let mut blank = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: crate::oauth::OAuthCredentials {
                access_token: Some("".into()),
                refresh_token: Some("  ".into()),
                id_token: Some(" ".into()),
                project_id: Some("".into()),
                ..Default::default()
            },
            id: "c-blank".into(),
            provider: "openai-compatible-blank".into(),
            name: "blank".into(),
            api_key: Some("sk-live".into()),
            base_url: Some("   ".into()),
            api_type: None,
            force_responses_upstream: None,
            chat_path: Some("  ".into()),
            search_provider: None,
            account_id: Some(" ".into()),
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: std::collections::HashMap::new(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        apply_connection(&state, &mut blank).expect("blank base is normalized, not rejected");
        assert!(blank.base_url.is_none());
        // Create/import reach apply_connection without the PATCH
        // handler's blank-clearing, so blank chat_path/account_id
        // normalize here too instead of storing whitespace.
        assert!(blank.chat_path.is_none());
        assert!(blank.account_id.is_none());
        // Blank OAuth fields clear like their siblings: a stored
        // Some("")/whitespace token reads as a credential to
        // is_some() consumers and shadows the metadata project id.
        assert!(blank.oauth.access_token.is_none());
        assert!(blank.oauth.refresh_token.is_none());
        assert!(blank.oauth.id_token.is_none());
        assert!(blank.oauth.project_id.is_none());

        // A legitimate local base still registers with is_local = true,
        // but only with the per-connection allow_internal opt-in:
        // without it a loopback base is refused at save time.
        let local = "http://127.0.0.1:19201/v1";
        let mut good_local = blank.clone();
        good_local.id = "c-local".into();
        good_local.provider = "openai-compatible-local".into();
        good_local.base_url = Some(local.into());
        assert!(
            apply_connection(&state, &mut good_local.clone()).is_err(),
            "loopback base without allow_internal must be refused"
        );
        good_local.allow_internal = Some(true);
        apply_connection(&state, &mut good_local).expect("a valid local base is accepted");
        let entry = state
            .registry
            .get("openai-compatible-local")
            .expect("local connection registered");
        assert_eq!(entry.base_url, local);
        assert!(
            entry.is_local,
            "a valid local base must register as is_local"
        );

        // A legitimate public base is unaffected.
        let public = "https://api.deepseek.com/v1";
        let mut good_public = blank.clone();
        good_public.id = "c-public".into();
        good_public.provider = "openai-compatible-public".into();
        good_public.base_url = Some(public.into());
        apply_connection(&state, &mut good_public).expect("a valid public base is accepted");
        let entry = state
            .registry
            .get("openai-compatible-public")
            .expect("public connection registered");
        assert_eq!(entry.base_url, public);
        assert!(!entry.is_local, "a public base must not be flagged local");
    }

    #[test]
    fn new_custom_slug_must_not_collide_with_live_providers_or_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let make = |id: &str, provider: &str, kind: Option<&str>| {
            let mut conn: ProviderConnection = serde_json::from_value(json!({
                "provider": provider,
                "name": provider,
                "base_url": "http://127.0.0.1:9/v1",
                "allowInternal": true,
                "enabled": true,
            }))
            .unwrap();
            conn.id = id.into();
            conn.custom_kind = kind.map(str::to_string);
            conn
        };
        let mut store = |conn: &mut ProviderConnection| {
            apply_connection(&state, conn).unwrap();
            state.provider_connections.upsert(conn.clone()).unwrap();
        };

        // Existing legacy provider owns the derived slug `ew`.
        store(&mut make("c-legacy", "openai-compatible-ew", None));
        // A new short slug with the same name would be shadowed.
        let mut shadowed = make("c-short", "ew", Some("openai"));
        let err = apply_connection(&state, &mut shadowed).unwrap_err();
        assert!(err.contains("collides with an existing provider"), "{err}");
        // A second account of the existing provider is fine.
        store(&mut make("c-legacy-2", "openai-compatible-ew", None));

        // Existing short provider owns `foo`; the legacy spelling of
        // the same slug is refused the other way round too.
        store(&mut make("c-foo", "foo", Some("openai")));
        let mut legacy_shadow = make("c-foo-legacy", "openai-compatible-foo", None);
        assert!(apply_connection(&state, &mut legacy_shadow).is_err());

        // A slug equal to another provider's custom prefix would route
        // to that provider, so it is refused as a new custom id.
        state
            .provider_prefixes
            .apply(
                &[("cloudflare-ai".into(), Some("cloud".into()))],
                &[],
            )
            .unwrap();
        let mut prefix_shadow = make("c-cloud", "cloud", Some("openai"));
        assert!(apply_connection(&state, &mut prefix_shadow).is_err());

        // Malformed legacy suffixes are refused for new providers:
        // empty, slash-bearing, and whitespace-bearing slugs can never
        // be named in a model string.
        for bad in [
            "openai-compatible-",
            "openai-compatible-a/b",
            "openai-compatible-a b",
            "anthropic-compatible-cc-",
        ] {
            let mut conn = make("c-bad", bad, None);
            assert!(
                apply_connection(&state, &mut conn).is_err(),
                "{bad:?} must be rejected"
            );
        }

        // Blank customKind means absent, not an unknown protocol.
        let mut blank_kind = make("c-blank-kind", "openai", Some("  "));
        apply_connection(&state, &mut blank_kind).unwrap();
        assert!(blank_kind.custom_kind.is_none());
    }

    /// B-13c: a catalogue provider the static registry does not know
    /// auto-registers on save — and the kind must persist on the
    /// connection, or boot re-registration (which keys off the stored
    /// `custom_kind`) drops the provider on restart while its
    /// connection stays saved and enabled.
    #[test]
    fn auto_registered_catalogue_provider_persists_custom_kind_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        // `aihorde` is a free-catalogue row with a stated base URL and
        // no static registry entry.
        assert!(state.registry.get("aihorde").is_none());
        let mut conn: ProviderConnection = serde_json::from_value(json!({
            "provider": "aihorde",
            "name": "AI Horde",
            "enabled": true,
        }))
        .unwrap();
        conn.id = "c-aihorde".into();
        apply_connection(&state, &mut conn).unwrap();
        assert_eq!(
            conn.custom_kind.as_deref(),
            Some("openai"),
            "the auto-registered kind must be written back for persistence"
        );
        let base = conn.base_url.clone().expect("catalogue base adopted");
        let live = state
            .registry
            .get("aihorde")
            .expect("auto-registered in the live registry");
        assert_eq!(live.base_url, base);
        assert!(
            !live.default_models.is_empty(),
            "catalogue models must not be clobbered by the empty connection list"
        );
        state.provider_connections.upsert(conn).unwrap();
        drop(state);

        // Restart: a fresh state over the same data dir must rebuild
        // the provider from the stored connection alone.
        let restarted = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let stored = restarted.provider_connections.all_unmasked();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].custom_kind.as_deref(), Some("openai"));
        let entry = restarted
            .registry
            .get("aihorde")
            .expect("provider must survive restart");
        assert_eq!(entry.base_url, base);
    }

    #[test]
    fn last_error_comes_from_newest_ring_entry_and_clears_on_success() {
        let conn = |id: &str, name: &str| {
            let mut c: ProviderConnection =
                serde_json::from_value(json!({"provider": "openai", "name": name})).unwrap();
            c.id = id.into();
            c
        };
        let entry = |account: &str, status: u16, ts_ms: u128| crate::state::RequestLogEntry {
            id: String::new(),
            ts_ms,
            model: "gpt-x".into(),
            combo: None,
            combo_known: true,
            routed_model: Some("openai/gpt-x".into()),
            provider: Some("openai".into()),
            account: Some(account.into()),
            requester: None,
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: None,
            client_ip: None,
            status,
            latency_ms: 1,
            tokens_saved: 0,
            compressed: false,
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
            is_fallback: None,
            request_id: String::new(),
        };
        let conns = vec![conn("a", "main"), conn("b", "backup"), conn("c", "dup"), conn("d", "dup")];
        // Newest first, as request_log_snapshot returns.
        let ring = vec![
            entry("backup", 200, 30),
            entry("backup", 500, 20),
            entry("main", 429, 10),
            entry("dup", 500, 40),
        ];
        let errors = last_errors_by_connection(&conns, &ring);
        assert_eq!(errors["a"].0, "HTTP 429 · openai/gpt-x");
        assert!(!errors.contains_key("b"), "later success clears the error");
        assert!(!errors.contains_key("c") && !errors.contains_key("d"),
            "a shared display name is not attributed to either connection");
    }

    fn block8_headers(bearer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(bearer) = bearer {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {bearer}").parse().unwrap(),
            );
        }
        headers
    }

    /// Run one handler on a thread behind the held writer
    /// gate, assert it queues, run `inside` in the gated
    /// section, release, and return the handler status.
    fn block8_queued_writer(
        gate: crate::server::backup::RestoreWriterGuard,
        handler: impl FnOnce() -> u16 + Send + 'static,
        inside: impl FnOnce(),
    ) -> u16 {
        let (tx, rx) = std::sync::mpsc::channel();
        let queued = std::thread::spawn(move || {
            let _ = tx.send(handler());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "writer must wait out the gated section"
        );
        inside();
        drop(gate);
        let status = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        queued.join().unwrap();
        status
    }

    fn block8_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn block8_api_key_writers_recheck_proof_after_gate_wait() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Writers x gate x proof matrix (Eli BLOCK8): create /
        // update / revoke / rotate authorized by a session that
        // a rotation evicts during the gate wait all refuse
        // 401 and write nothing; an admin-authorized update
        // refuses after the admin key is revoked in the gate;
        // a master-authorized create still lands after a
        // rotation; open-dev create and change-password refuse
        // after the first key closes the default in the gate.
        for writer in ["create", "update", "revoke", "rotate"] {
            let dir = tempfile::tempdir().unwrap();
            let state = Arc::new(AppState::for_tests(
                Vec::new(),
                Some(dir.path().to_path_buf()),
            ));
            state
                .auth
                .change_password("first-password", None, state.auth.record_generation())
                .unwrap();
            let keeper = state.auth.login("first-password").unwrap();
            let stale = state.auth.login("first-password").unwrap();
            let target = state
                .api_keys
                .try_create("target", "default", None, vec![], vec![], false, false, false, None, None, false, None)
                .unwrap();
            let gate = crate::server::backup::restore_writer_gate();
            let queued_state = state.clone();
            let target_id = target.id.clone();
            let status = block8_queued_writer(
                gate,
                move || {
                    let runtime = block8_runtime();
                    let headers = block8_headers(Some(&stale));
                    runtime.block_on(async move {
                        match writer {
                            "create" => api_keys_create(
                                State(queued_state),
                                headers,
                                axum::body::Bytes::from(r#"{"name":"queued"}"#),
                            )
                            .await
                            .into_response()
                            .status()
                            .as_u16(),
                            "update" => api_keys_update(
                                State(queued_state),
                                headers,
                                Path(target_id),
                                axum::body::Bytes::from(r#"{"enabled":false}"#),
                            )
                            .await
                            .into_response()
                            .status()
                            .as_u16(),
                            "revoke" => api_keys_revoke(
                                State(queued_state),
                                headers,
                                Path(target_id),
                            )
                            .await
                            .into_response()
                            .status()
                            .as_u16(),
                            _ => api_keys_rotate(
                                State(queued_state),
                                headers,
                                Path(target_id),
                            )
                            .await
                            .status()
                            .as_u16(),
                        }
                    })
                },
                || {
                    state
                        .auth
                        .change_password(
                            "second-password",
                            Some(&keeper),
                            state.auth.record_generation(),
                        )
                        .unwrap();
                },
            );
            assert_eq!(status, 401, "{writer} with stale session proof refused");
            let keys = state.api_keys.list();
            assert_eq!(keys.len(), 1, "{writer} wrote nothing: {keys:?}");
            assert_eq!(keys[0].id, target.id);
            assert_eq!(keys[0].key, target.key, "{writer} did not rotate");
            assert!(keys[0].enabled, "{writer} did not patch");
        }

        // Admin-authorized tighten-only update, admin revoked
        // inside the gate: 401, target untouched (no fall
        // through to the operator allowance).
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let target = state
            .api_keys
            .try_create("target", "default", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let queued_state = state.clone();
        let (admin_id, admin_key, target_id) =
            (admin.id.clone(), admin.key.clone(), target.id.clone());
        let status = block8_queued_writer(
            gate,
            move || {
                block8_runtime().block_on(async move {
                    api_keys_update(
                        State(queued_state),
                        block8_headers(Some(&admin_key)),
                        Path(target_id),
                        axum::body::Bytes::from(r#"{"enabled":false}"#),
                    )
                    .await
                    .into_response()
                    .status()
                    .as_u16()
                })
            },
            || {
                state.api_keys.revoke(&admin_id).unwrap();
            },
        );
        assert_eq!(status, 401, "revoked admin proof refused");
        assert!(state.api_keys.reveal(&target.id).unwrap().enabled);

        // Master-authorized create queued behind a rotation
        // still lands: the master proof is config-static.
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        raw.config.api_key = Some("master-secret".into());
        let state = Arc::new(raw);
        let gate = crate::server::backup::restore_writer_gate();
        let queued_state = state.clone();
        let status = block8_queued_writer(
            gate,
            move || {
                block8_runtime().block_on(async move {
                    api_keys_create(
                        State(queued_state),
                        block8_headers(Some("master-secret")),
                        axum::body::Bytes::from(r#"{"name":"by-master"}"#),
                    )
                    .await
                    .into_response()
                    .status()
                    .as_u16()
                })
            },
            || {
                state
                    .auth
                    .change_password(
                        "rotated-password",
                        None,
                        state.auth.record_generation(),
                    )
                    .unwrap();
            },
        );
        assert_eq!(status, 201, "master proof still current after rotation");
        assert_eq!(state.api_keys.list().len(), 1);

        // Open-dev create + change-password queued behind the
        // first key creation: both refuse, nothing written.
        for writer in ["create", "change-password"] {
            let dir = tempfile::tempdir().unwrap();
            let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
            raw.auth.login_enabled = false;
            let state = Arc::new(raw);
            let gate = crate::server::backup::restore_writer_gate();
            let queued_state = state.clone();
            let status = block8_queued_writer(
                gate,
                move || {
                    block8_runtime().block_on(async move {
                        match writer {
                            "create" => api_keys_create(
                                State(queued_state),
                                block8_headers(None),
                                axum::body::Bytes::from(r#"{"name":"queued"}"#),
                            )
                            .await
                            .into_response()
                            .status()
                            .as_u16(),
                            _ => change_password(
                                State(queued_state),
                                block8_headers(None),
                                axum::body::Bytes::from(
                                    r#"{"current_password":"CHANGEME","new_password":"new-password"}"#,
                                ),
                            )
                            .await
                            .status()
                            .as_u16(),
                        }
                    })
                },
                || {
                    state
                        .api_keys
                        .try_create("first", "default", None, vec![], vec![], false, false, false, None, None, false, None)
                        .unwrap();
                },
            );
            assert_eq!(status, 401, "open-dev {writer} refused after default closed");
            assert_eq!(state.api_keys.list().len(), 1, "only the direct key exists");
            assert!(state.auth.is_default_password(), "password unchanged");
        }
    }

    #[tokio::test]
    async fn change_password_hash_shares_the_concurrent_verify_cap() {
        // Hashing the new password costs the same PBKDF2 run as
        // verifying the current one, but the slot was released before
        // the hash — and never taken at all on the default-password
        // path — so a hijacked session could fan out unbounded
        // concurrent hashes past the shared cap of 4.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state.auth.login("CHANGEME").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let body = axum::body::Bytes::from(
            serde_json::json!({"new_password": "a-real-password"}).to_string(),
        );
        let held: Vec<_> = (0..4)
            .map(|_| state.auth.try_begin_verify_guard().unwrap())
            .collect();
        // Default-password flow (no current-password verify): the hash
        // alone must still be refused while the cap is saturated, and
        // the password must stay untouched.
        let resp = change_password(State(state.clone()), headers.clone(), body.clone()).await;
        assert_eq!(resp.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        assert!(state.auth.is_default_password());
        drop(held);
        // Slots released: the change succeeds and leaks no slot, so a
        // saturated cap afterwards is exactly the four taken here.
        let resp = change_password(State(state.clone()), headers, body).await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(!state.auth.is_default_password());
        let held: Vec<_> = (0..4)
            .map(|_| state.auth.try_begin_verify_guard().unwrap())
            .collect();
        assert!(state.auth.try_begin_verify_guard().is_none());
        drop(held);
    }

    /// Grouped-scan characterization: the bare-model internal
    /// check judges every internal provider from one grouped model
    /// scan instead of rescanning per provider. A bare model only
    /// the second internal provider serves still touches internal,
    /// a model only a public provider serves does not, and a model
    /// hidden on its internal connection still counts (the
    /// connection-list fallback, unchanged).
    #[test]
    fn grouped_internal_touch_still_finds_bare_models() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (id, provider, base_url, model, hidden) in [
            (
                "c-internal-a",
                "ollama",
                "http://127.0.0.1:11434/v1",
                "zz-internal-a",
                false,
            ),
            (
                "c-internal-b",
                "lmstudio",
                "http://127.0.0.1:1234/v1",
                "zz-internal-b",
                false,
            ),
            (
                "c-internal-hidden",
                "ollama",
                "http://127.0.0.1:11434/v1",
                "zz-internal-hidden",
                true,
            ),
            (
                "c-public",
                "openai",
                "https://api.openai.com/v1",
                "zz-public-only",
                false,
            ),
        ] {
            state
                .provider_connections
                .upsert(ProviderConnection {
                    id: id.into(),
                    provider: provider.into(),
                    base_url: Some(base_url.into()),
                    allow_internal: Some(true),
                    model_list: vec![model.into()],
                    hidden_models: if hidden {
                        vec![model.into()]
                    } else {
                        Vec::new()
                    },
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        assert!(model_spec_touches_internal(&state, "zz-internal-a"));
        assert!(model_spec_touches_internal(&state, "zz-internal-b"));
        assert!(model_spec_touches_internal(&state, "zz-internal-hidden"));
        assert!(!model_spec_touches_internal(&state, "zz-public-only"));
        assert!(!model_spec_touches_internal(&state, "zz-no-such-model"));
    }
}
