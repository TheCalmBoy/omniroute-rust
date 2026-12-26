//! OAuth sign-in endpoints (authorization-code + PKCE, loopback
//! redirect). Start/complete/status are management-gated; the
//! callback is a top-level browser navigation from the provider and
//! is gated by the single-use `state` minted at start instead — see
//! `crate::oauth` for the flow itself.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

use crate::errors::ApiError;
use crate::state::AppState;

#[allow(clippy::result_large_err)]
fn connection_id_of(body: &Value) -> Result<String, ApiError> {
    body.get("connectionId")
        .or_else(|| body.get("connection_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ApiError::new(400, "missing required field: connectionId"))
}

/// OAuth start/complete dial the token endpoint and replace stored
/// tokens: on an operator-tier connection (designated, internal
/// dial, or internal OAuth endpoint — a public base in front of a
/// loopback `tokenUrl` included) that is operator/master tier, same
/// as any other internal mutation. An admin key must not drive
/// sign-in against a loopback token endpoint, and replacing a
/// designated account's tokens is the identity swap PATCH refuses.
#[allow(clippy::result_large_err)]
fn internal_oauth_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    connection_id: &str,
) -> Result<(), ApiError> {
    if let Some(conn) = state.provider_connections.get(connection_id) {
        if crate::oauth::connection_is_operator_tier(state, &conn) {
            crate::server::auth::require_not_admin_key(
                state,
                headers,
                "driving OAuth sign-in for an operator-tier connection",
            )?;
        }
    }
    Ok(())
}

/// `POST /v1/oauth/start` `{connectionId}` → `{authorizeUrl,
/// redirectUri, expiresAt}`. The dashboard opens `authorizeUrl` in
/// the operator's browser and polls `/v1/oauth/status`.
pub async fn oauth_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return ApiError::new(400, e).into(),
    };
    let connection_id = match connection_id_of(&body) {
        Ok(id) => id,
        Err(e) => return e.into(),
    };
    // Gate + mint atomically: a designation landing between the
    // check and the pending-flow snapshot would otherwise let an
    // admin-started flow complete against a designated row.
    let _gate = crate::server::admin::gate_apply_lock();
    if let Err(e) = internal_oauth_gate(&state, &headers, &connection_id) {
        return e.into();
    }
    match state.oauth.start_sign_in(&state, &connection_id) {
        Ok(start) => {
            state.audit(
                "oauth.sign_in_start",
                format!("connection={connection_id}"),
                true,
            );
            // The authorize URL carries the single-use `state`
            // capability that gates the callback; as a POST it falls
            // outside the guard's credentialed-GET no-store stamping,
            // so stamp it here like the key reveal/rotate/create
            // secret responses.
            (
                [("cache-control", "no-store")],
                Json(json!({
                    "authorizeUrl": start.authorize_url,
                    "redirectUri": start.redirect_uri,
                    "expiresAt": start.expires_at_ms,
                })),
            )
                .into_response()
        }
        Err(e) => {
            state.audit(
                "oauth.sign_in_start",
                format!("connection={connection_id} rejected"),
                false,
            );
            e.into()
        }
    }
}

/// `POST /v1/oauth/complete` `{connectionId, code}` — manual paste
/// fallback when the browser cannot reach the loopback callback.
pub async fn oauth_complete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: Value = match crate::parse_json_object_body(&bytes) {
        Ok(body) => body,
        Err(e) => return ApiError::new(400, e).into(),
    };
    let connection_id = match connection_id_of(&body) {
        Ok(id) => id,
        Err(e) => return e.into(),
    };
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Err(e) = internal_oauth_gate(&state, &headers, &connection_id) {
        return e.into();
    }
    match state
        .oauth
        .complete_sign_in_by_connection(
            &state,
            &connection_id,
            &code,
            !crate::server::auth::is_admin_key_credential(&state, &headers),
        )
        .await
    {
        Ok(done) => {
            finish_sign_in(&state, &done);
            Json(json!({
                "ok": true,
                "connectionId": done.connection_id,
                "provider": done.provider,
            }))
            .into_response()
        }
        Err(e) => {
            if e.consumed_live {
                state.audit(
                    "oauth.sign_in",
                    format!("connection={connection_id} failed"),
                    false,
                );
            }
            e.error.into()
        }
    }
}

/// `GET /v1/oauth/status?connectionId=` — dashboard poll target while
/// the authorize tab is open. Token presence only, never values.
pub async fn oauth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(connection_id) = params
        .get("connectionId")
        .or_else(|| params.get("connection_id"))
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
    else {
        return ApiError::new(400, "missing required query parameter: connectionId").into();
    };
    let Some(conn) = state.provider_connections.get(connection_id) else {
        return ApiError::new(404, format!("connection '{connection_id}' not found")).into();
    };
    let pending_expires_at = state.oauth.pending_sign_in(connection_id);
    Json(json!({
        "connectionId": conn.id,
        "provider": conn.provider,
        "pending": pending_expires_at.is_some(),
        "pendingExpiresAt": pending_expires_at,
        "hasAccessToken": conn.oauth.access_token.as_deref().is_some_and(|t| !t.trim().is_empty()),
        "hasRefreshToken": conn.oauth.refresh_token.as_deref().is_some_and(|t| !t.trim().is_empty()),
        "tokenExpiresAt": conn.oauth.expires_at,
    }))
    .into_response()
}

/// `GET /v1/oauth/callback?code&state` (or `?error&state`) — the
/// provider's redirect target. No management auth: the single-use
/// state is the capability, and the code is bound to the PKCE
/// verifier that never left this process. Answers a static page;
/// provider error text is never reflected.
///
/// Truth table (audit row iff a live flow was removed):
/// - non-GET (HEAD prefetch/link-checkers): 405, consumes nothing,
///   audits nothing — the real GET that follows still completes.
/// - non-empty `error` + live `state`: consume the flow (with or
///   without a `code`; the error wins), audit the failure.
/// - non-empty `error` + missing/unknown/expired `state`: nothing
///   to consume, no audit (unauthenticated audit spam otherwise).
/// - empty `error` is treated as absent: with `code`+live `state`
///   the exchange proceeds; without a code nothing is consumed.
/// - missing/empty `code` or missing `state`: nothing consumed,
///   no audit; the pending flow survives for the real callback.
/// - `code` + live `state`: consume exactly once and exchange;
///   audit success, or the failure if the exchange is refused.
/// - `code` + unknown/expired/replayed `state`: no audit.
///
/// Accepted residuals, deliberately not engineered further:
/// - Whoever holds a live `state` can kill that flow (provider
///   `error`, or a bad `code`) and force exactly one failure audit
///   row. That is bounded by the management-authenticated mint and
///   the pending-flow cap, the 256-bit state cannot be guessed,
///   and killing is all it buys: storing tokens still needs a
///   provider-issued code bound to the PKCE verifier that never
///   left this process. Restarting sign-in is the remedy.
/// - No per-source rate limit on forged callbacks: each hit is one
///   map lookup with an identical static page — no audit row, no
///   exchange, no scan of pending flows — so the work an
///   unauthenticated flood can force stays constant per request,
///   and a limiter on the provider's redirect path could just as
///   easily block the one real callback.
pub async fn oauth_callback(
    State(state): State<Arc<AppState>>,
    method: Method,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if method != Method::GET {
        return callback_page_status(axum::http::StatusCode::METHOD_NOT_ALLOWED, false);
    }
    let flow_state = params
        .get("state")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty());
    if params.get("error").is_some_and(|v| !v.trim().is_empty()) {
        if let Some(flow_state) = flow_state {
            if state.oauth.consume_sign_in_error(flow_state) {
                state.audit("oauth.sign_in", "provider returned an error", false);
            }
        }
        return callback_page(false);
    }
    let (Some(code), Some(flow_state)) = (
        params.get("code").filter(|v| !v.trim().is_empty()),
        flow_state,
    ) else {
        return callback_page(false);
    };
    match state
        .oauth
        .complete_sign_in_by_state(&state, flow_state, code)
        .await
    {
        Ok(done) => {
            finish_sign_in(&state, &done);
            callback_page(true)
        }
        Err(e) => {
            if e.consumed_live {
                state.audit("oauth.sign_in", "callback exchange failed", false);
            }
            callback_page(false)
        }
    }
}

fn finish_sign_in(state: &Arc<AppState>, done: &crate::oauth::SignInComplete) {
    state.audit(
        "oauth.sign_in",
        format!(
            "provider={} connection={}",
            done.provider, done.connection_id
        ),
        true,
    );
    // A fresh credential invalidates any standing auth verdict, and
    // the pool is rebuilt from the store so the account can serve
    // immediately (same rule as connection create/update).
    state
        .circuits
        .clear_account_verdict(&format!("{}#{}", done.provider, done.connection_id));
    crate::server::admin::refresh_account_pool(state, &done.provider);
}

fn callback_page(ok: bool) -> Response {
    callback_page_status(axum::http::StatusCode::OK, ok)
}

fn callback_page_status(status: axum::http::StatusCode, ok: bool) -> Response {
    let (title, body) = if ok {
        (
            "Signed in",
            "The account is connected. You can close this tab and return to the dashboard.",
        )
    } else {
        (
            "Sign-in did not complete",
            "Nothing was stored. Return to the dashboard and start sign-in again; \
             if it keeps failing, check that the redirect URI registered in your \
             OAuth client matches the one the dashboard showed.",
        )
    };
    (
        status,
        [("cache-control", "no-store")],
        Html(format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <title>{title}</title></head><body style=\"font-family:system-ui;\
             margin:3rem auto;max-width:32rem;padding:0 1rem\">\
             <h1>{title}</h1><p>{body}</p>\
             <p><a href=\"/dashboard\">Open the dashboard</a></p></body></html>"
        )),
    )
        .into_response()
}
