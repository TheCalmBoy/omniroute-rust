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
//!   `{provider?, model?}` narrows the scope; an empty/absent body clears
//!   everything. Also clears the smart-429 limiter's cooldowns for the same
//!   provider scope (learned intervals stay — they are provider truth).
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
    let rows: Vec<_> = state
        .circuits
        .cooldown_snapshot()
        .into_iter()
        .map(|r| {
            json!({
                "provider": r.provider,
                "connectionId": r.connection_id,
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
                "cooldownRemainingMs": r.cooldown_remaining_ms,
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "modelCooldowns": rows }))).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct ResetRequest {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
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
        ResetRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return crate::errors::ApiError::new(400, format!("invalid reset body: {e}"))
                    .into()
            }
        }
    };
    let provider = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model = request.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let cleared = state.circuits.reset_cooldowns(provider, model);
    // The smart-429 limiter keeps its own per-key+model cooldowns; a reset
    // that left those in place would report success while dispatch still
    // skips the account. Its reset is provider/account scoped, so a
    // model-narrowed reset only touches the circuit store.
    if model.is_none() {
        state
            .ratelimit
            .reset(provider, None, crate::router::quota::now_ms());
    }
    state.audit(
        "resilience.reset",
        format!(
            "provider={} model={} cleared={cleared}",
            provider.unwrap_or("*"),
            model.unwrap_or("*")
        ),
        true,
    );
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "cleared": cleared })),
    )
        .into_response()
}
