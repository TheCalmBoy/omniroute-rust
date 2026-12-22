//! Resilience control surface (parity: TS `src/app/api/resilience/**`).
//!
//! The cooldown/breaker state always existed in [`crate::router::circuit`];
//! nothing could read or reset it over HTTP, so a provider parked by a
//! transient failure stayed parked until its window expired or the process
//! restarted. This module is that surface:
//!
//! * `GET  /v1/resilience/cooldowns` — provider/account cooldowns + breakers.
//! * `GET  /v1/resilience/model-cooldowns` — model cooldowns, per-account
//!   model cooldowns and expiring model bans.
//! * `POST /v1/resilience/reset` — operator escape hatch. Optional JSON body
//!   `{provider?, model?, connectionId?}` narrows the scope (a
//!   connection id clears only that account); an empty/absent body
//!   clears everything. Also clears the smart-429 limiter's cooldowns
//!   for the same scope (learned intervals stay — provider truth).
//!   Rows carry `accountLabel` (connection display name) beside the
//!   connection id, so the operator sees whose account is parked.
//!
//! Every handler sits behind [`crate::server::auth::require_management`],
//! the same gate as `/v1/quota/*` and `/v1/proxies`.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::server::AppState;

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/resilience/cooldowns", get(cooldowns_get))
        .route("/v1/resilience/model-cooldowns", get(model_cooldowns_get))
        .route("/v1/resilience/reset", post(reset_post))
}

fn require_management_or_reply(state: &Arc<AppState>, headers: &HeaderMap) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

/// `GET /v1/resilience/cooldowns`
pub async fn cooldowns_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let labels = state.connection_labels();
    let rows: Vec<_> = state
        .circuits
        .cooldown_snapshot()
        .into_iter()
        .map(|r| {
            json!({
                "provider": r.provider,
                "connectionId": r.connection_id,
                "accountLabel": r.connection_id.as_ref()
                    .map(|id| labels.get(id).cloned().unwrap_or_else(|| id.clone())),
                "cooldownRemainingMs": r.cooldown_remaining_ms,
                "breakerRemainingMs": r.breaker_remaining_ms,
                "backoffLevel": r.backoff_level,
                "inFlight": r.in_flight,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "cooldowns": rows }))).into_response()
}

/// `GET /v1/resilience/model-cooldowns`
pub async fn model_cooldowns_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let labels = state.connection_labels();
    let rows: Vec<_> = state
        .circuits
        .model_cooldown_snapshot()
        .into_iter()
        .map(|r| {
            json!({
                "provider": r.provider,
                "model": r.model,
                "kind": r.kind,
                "connectionId": r.connection_id,
                "accountLabel": r.connection_id.as_ref()
                    .map(|id| labels.get(id).cloned().unwrap_or_else(|| id.clone())),
                "cooldownRemainingMs": r.cooldown_remaining_ms,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "modelCooldowns": rows }))).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetRequest {
    #[serde(default)]
    all: Option<bool>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    /// One account only. Both spellings accepted; the dashboard sends
    /// `connectionId`, scripts tend to send `connection_id`.
    #[serde(default, alias = "connectionId")]
    connection_id: Option<String>,
}

/// `POST /v1/resilience/reset` — clear cooldown state in the given scope.
pub async fn reset_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let request: ResetRequest = if body.is_empty() {
        return crate::errors::ApiError::new(
            400,
            "resilience reset needs provider, model, connection_id, or {\"all\":true}",
        )
        .into();
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return crate::errors::ApiError::new(400, format!("invalid reset body: {e}"))
                    .into()
            }
        }
    };
    if request.all != Some(true)
        && request.provider.is_none()
        && request.model.is_none()
        && request.connection_id.is_none()
    {
        return crate::errors::ApiError::new(
            400,
            "resilience reset needs provider, model, connection_id, or {\"all\":true} to clear everything",
        )
        .into();
    }
    let provider = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model = request.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let connection = request
        .connection_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let _gate = crate::server::admin::gate_apply_lock();
    // A connection id names its provider; resolve it so the limiter
    // reset and the audit row carry the full scope even when the
    // caller sent only the id. Unknown ids still reset by id (the
    // circuit may outlive the connection row).
    let labels = state.connection_labels();
    let account_label = connection.map(|id| {
        labels.get(id).cloned().unwrap_or_else(|| id.to_string())
    });
    let resolved_provider: Option<String> = if provider.is_none() {
        connection.and_then(|id| {
            state
                .provider_connections
                .all_unmasked()
                .into_iter()
                .find(|c| c.id == id)
                .map(|c| c.provider)
        })
    } else {
        None
    };
    let provider = provider.or(resolved_provider.as_deref());
    {
        let touches = if provider.is_none()
            && model.is_none()
            && connection.is_none()
        {
            crate::server::admin::any_internal_connection(&state)
        } else {
            provider.is_some_and(|p| {
                crate::server::admin::internal_provider_touched(&state, p)
            }) || connection.is_some_and(|id| {
                crate::server::admin::internal_connection_touched(&state, id)
            }) || model.is_some_and(|m| {
                crate::server::admin::model_spec_touches_internal(&state, m)
                    || (provider.is_none()
                        && connection.is_none()
                        && crate::server::admin::any_internal_connection(&state))
            })
        };
        if let Err(e) = crate::server::admin::internal_routing_gate(
            &state,
            &headers,
            touches,
            "resetting cooldowns for an internal provider connection",
        ) {
            return e.into();
        }
    }
    let cleared = state.circuits.reset_cooldowns(provider, model, connection);
    // The smart-429 limiter keeps its own per-key+model cooldowns; a reset
    // that left those in place would report success while dispatch still
    // skips the account. Its account key is the bare connection id, so
    // a connection-scoped reset clears exactly that account there too.
    // A model-narrowed reset only touches the circuit store.
    if model.is_none() {
        state.ratelimit.reset(
            provider,
            connection,
            crate::router::quota::now_ms(),
        );
    }
    state.audit(
        "resilience.reset",
        format!(
            "provider={} model={} connection={} account={} cleared={cleared}",
            provider.unwrap_or("*"),
            model.unwrap_or("*"),
            connection.unwrap_or("*"),
            account_label.as_deref().unwrap_or("*")
        ),
        true,
    );
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "cleared": cleared,
            "provider": provider,
            "model": model,
            "connectionId": connection,
            "accountLabel": account_label,
        })),
    )
        .into_response()
}
