//! Free-provider catalog sync API (phase 3: opt-in mnfst overlay
//! refresh — see `docs/free-provider-catalog.md`, "Sync API", for the
//! contract the dashboard diff view builds against).
//!
//! * `GET  /v1/free-catalog/sync` — opt-in state, source/attribution,
//!   overlay freshness, last error, pending preview summary.
//! * `POST /v1/free-catalog/sync/settings` `{enabled}` — the opt-in.
//!   Off (the default) means no fetch ever happens, background included.
//! * `POST /v1/free-catalog/sync/preview` — fetch mnfst (GET-only),
//!   stage a candidate overlay, return its diff. Nothing is applied.
//! * `POST /v1/free-catalog/sync/apply` `{previewId}` — apply exactly
//!   the previewed candidate. A stale id is refused (409).
//! * `POST /v1/free-catalog/sync/discard` `{previewId?}` — drop the
//!   pending preview.
//!
//! Management-gated like the catalog read API. A failed preview is a
//! 502 with the last good overlay still serving (offline-safe); sync
//! being off is a 409 naming the opt-in, not a silent no-op.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::errors::ApiError;
use crate::free_catalog_sync;
use crate::state::AppState;

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/free-catalog/sync", get(sync_status))
        .route("/v1/free-catalog/sync/settings", post(sync_settings))
        .route("/v1/free-catalog/sync/preview", post(sync_preview))
        .route("/v1/free-catalog/sync/apply", post(sync_apply))
        .route("/v1/free-catalog/sync/discard", post(sync_discard))
}

fn gate(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(), Response> {
    crate::server::auth::require_management(state, headers).map_err(|e| e.into())
}

/// An internal configured sync mirror is an internal dial (and its
/// overlay can carry internal provider bases): enabling, previewing,
/// or applying it is operator-tier.
fn internal_source_gate(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(), Response> {
    if crate::server::providers_admin::url_host_is_internal(&state.config.free_catalog_sync_url) {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "using an internal free-catalog sync source",
        )
        .map_err(|e| -> Response { e.into() })?;
    }
    Ok(())
}

fn status_body(state: &AppState) -> Value {
    free_catalog_sync::status(&state.config.data_dir, &state.config.free_catalog_sync_url)
}

pub async fn sync_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = gate(&state, &headers) {
        return e;
    }
    Json(status_body(&state)).into_response()
}

pub async fn sync_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    // Auth before parse: an unauthenticated body must not leak schema.
    if let Err(e) = gate(&state, &headers) {
        return e;
    }
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return ApiError::new(400, "invalid JSON body").into(),
    };
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return ApiError::new(400, "expected {\"enabled\": true|false}").into();
    };
    // Compare and set under one lock: a stale admin no-op
    // (enabled:true while already on) must not land after an
    // operator disables sync and silently re-enable it.
    let _gate = crate::server::admin::gate_apply_lock();
    let current = free_catalog_sync::load_state(&state.config.data_dir).enabled;
    if enabled != current {
        if let Err(e) = internal_source_gate(&state, &headers) {
            return e;
        }
        // Enabling sync is operator consent to fetch and stage an
        // external overlay; disabling stays admin-automatable.
        if enabled {
            if let Err(e) = crate::server::auth::require_not_admin_key(
                &state,
                &headers,
                "enabling free-catalog sync",
            ) {
                return e.into();
            }
        }
    }
    match free_catalog_sync::set_enabled(&state.config.data_dir, enabled) {
        Ok(_) => {
            state.audit("catalog_sync.settings", format!("enabled={enabled}"), true);
            Json(status_body(&state)).into_response()
        }
        Err(error) => {
            state.audit("catalog_sync.settings", format!("enabled={enabled} failed"), false);
            ApiError::new(500, error).into()
        }
    }
}

pub async fn sync_preview(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = gate(&state, &headers) {
        return e;
    }
    if let Err(e) = internal_source_gate(&state, &headers) {
        return e;
    }
    if !free_catalog_sync::load_state(&state.config.data_dir).enabled {
        return ApiError::new(
            409,
            "free-catalog sync is off; enable it first (POST /v1/free-catalog/sync/settings {\"enabled\": true})",
        )
        .into();
    }
    match free_catalog_sync::preview(&state.config.data_dir, &state.config.free_catalog_sync_url)
        .await
    {
        Ok(pending) => Json(json!({
            "ok": true,
            "applied": false,
            "previewId": pending.preview_id,
            "fetchedAt": pending.fetched_at,
            "generatedAt": pending.overlay.generated_at,
            "sourceUrl": pending.source_url,
            "diff": pending.diff,
            "warnings": pending.warnings,
            "sync": status_body(&state),
        }))
        .into_response(),
        // Offline-safe: the last good overlay/baseline keep serving;
        // the error is also recorded in the sync state for the UI.
        Err(error) => ApiError::new(502, format!("free-catalog sync preview failed: {error}")).into(),
    }
}

pub async fn sync_apply(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = gate(&state, &headers) {
        return e;
    }
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return ApiError::new(400, "invalid JSON body").into(),
    };
    let Some(preview_id) = body
        .get("previewId")
        .or_else(|| body.get("preview_id"))
        .and_then(Value::as_str)
    else {
        return ApiError::new(400, "expected {\"previewId\": \"<id from preview>\"}").into();
    };
    if let Err(e) = internal_source_gate(&state, &headers) {
        return e;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    match free_catalog_sync::apply(&state.config.data_dir, preview_id) {
        Ok(pending) => {
            state.audit(
                "catalog_sync.apply",
                format!("preview={}", pending.preview_id),
                true,
            );
            Json(json!({
            "ok": true,
            "applied": true,
            "previewId": pending.preview_id,
            "generatedAt": pending.overlay.generated_at,
            "fetchedAt": pending.fetched_at,
            "diff": pending.diff,
            "sync": status_body(&state),
            }))
            .into_response()
        }
        Err(error) => {
            state.audit("catalog_sync.apply", "failed", false);
            let status = if error.contains("opt-in") || error.contains("mismatch") || error.contains("no pending") {
                409
            } else {
                500
            };
            ApiError::new(status, error).into()
        }
    }
}

pub async fn sync_discard(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    if let Err(e) = gate(&state, &headers) {
        return e;
    }
    let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
    let preview_id = parsed
        .as_ref()
        .and_then(|value| value.get("previewId").and_then(Value::as_str));
    match free_catalog_sync::discard(&state.config.data_dir, preview_id) {
        Ok(discarded) => {
            state.audit(
                "catalog_sync.discard",
                format!("discarded={discarded}"),
                true,
            );
            Json(json!({
                "ok": true,
                "discarded": discarded,
                "sync": status_body(&state),
            }))
            .into_response()
        }
        Err(error) => ApiError::new(409, error).into(),
    }
}
