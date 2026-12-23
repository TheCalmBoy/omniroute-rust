//! OAuth sign-in endpoints (authorization-code + PKCE, loopback
//! redirect). Start/complete/status are management-gated; the
//! callback is a top-level browser navigation from the provider and
//! is gated by the single-use `state` minted at start instead — see
//! `crate::oauth` for the flow itself.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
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
/// tokens: on an internal-effective connection that is operator/
/// master tier, same as any other internal mutation. An admin key
/// must not drive sign-in against a loopback token endpoint. The
/// same holds for a designated free-lane account, public or not:
/// replacing its tokens is the identity swap PATCH refuses.
#[allow(clippy::result_large_err)]
fn internal_oauth_gate(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    connection_id: &str,
) -> Result<(), ApiError> {
    if let Some(conn) = state.provider_connections.get(connection_id) {
        crate::server::admin::internal_connection_mutation_gate(state, headers, &conn)?;
        if conn.free_lane_account {
            crate::server::auth::require_not_admin_key(
                state,
                headers,
                "replacing the tokens of a free-lane account",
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
            Json(json!({
                "authorizeUrl": start.authorize_url,
                "redirectUri": start.redirect_uri,
                "expiresAt": start.expires_at_ms,
            }))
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
        .complete_sign_in_by_connection(&state, &connection_id, &code)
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
            state.audit(
                "oauth.sign_in",
                format!("connection={connection_id} failed"),
                false,
            );
            e.into()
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
pub async fn oauth_callback(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if params.contains_key("error") {
        state.audit("oauth.sign_in", "provider returned an error", false);
        return callback_page(false);
    }
    let (Some(code), Some(flow_state)) = (params.get("code"), params.get("state")) else {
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
        Err(_) => {
            state.audit("oauth.sign_in", "callback exchange failed", false);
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
        axum::http::StatusCode::OK,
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
