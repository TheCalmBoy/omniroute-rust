//! Free-provider catalog read API (baseline + overlay/local merge;
//! sync lives in `free_catalog_sync_admin` — see
//! `docs/free-provider-catalog.md` for the full contract
//! the dashboard catalog page builds against).
//!
//! * `GET /v1/free-catalog` — merged provider list, filterable by
//!   `search`, `category`, `status`, `authType`, `source`, `connected`.
//! * `GET /v1/free-catalog/providers/{id}` — one provider, all models
//!   (including discontinued, with `disabledBy` provenance).
//! * `GET /v1/free-catalog/meta` — counts, sources/attribution, layer
//!   state and warnings, without the provider payload.
//!
//! Every handler sits behind [`crate::server::auth::require_management`],
//! the same gate as `/v1/quota/*` and `/v1/proxies`: the catalog is an
//! operator surface (it names signup pages and gates), not a client API.
//! Reads never hit the network and never mutate the baseline; overlay and
//! local files are re-read per request so an operator edit or a future
//! sync write takes effect without a restart.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::free_catalog::{
    is_stale, merged_from_data_dir, query, today_iso, CatalogProvider, CatalogQuery,
    MergedCatalog,
};
use crate::state::AppState;

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::get;
    axum::Router::new()
        .route("/v1/free-catalog", get(catalog_list))
        .route("/v1/free-catalog/meta", get(catalog_meta))
        .route("/v1/free-catalog/providers/{id}", get(catalog_provider))
}

pub(crate) fn host_of(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let host = rest.split(['/', ':', '?', '#']).next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}

/// Connection state for one catalog provider. A connection counts when it
/// names the provider id (directly or as an `openai-compatible-<id>`
/// family) or when its base URL host matches the catalog base URL host —
/// the latter is how a hand-added compatible connection to a provider the
/// registry does not know (e.g. 100milionseek) still shows as connected.
pub(crate) fn connection_state(
    provider: &CatalogProvider,
    connections: &[crate::server::providers_admin::ProviderConnection],
) -> (Vec<String>, usize, usize) {
    let catalog_host = provider.base_url.as_deref().and_then(host_of);
    let matching: Vec<_> = connections
        .iter()
        .filter(|c| {
            c.provider == provider.id
                || c.provider.ends_with(&format!("-{}", provider.id))
                || match (&catalog_host, c.base_url.as_deref().and_then(host_of)) {
                    (Some(want), Some(got)) => *want == got,
                    _ => false,
                }
        })
        .collect();
    let ids = matching.iter().map(|c| c.id.clone()).collect();
    let enabled = matching.iter().filter(|c| c.enabled).count();
    (ids, enabled, matching.len())
}

/// Render one provider with the runtime annotations the dashboard needs.
/// `include_discontinued_models` false trims retired models from list
/// payloads; counts always describe the full entry.
pub(crate) fn render_provider(
    state: &AppState,
    provider: &CatalogProvider,
    connections: &[crate::server::providers_admin::ProviderConnection],
    include_discontinued_models: bool,
    today: &str,
) -> Value {
    let mut value = serde_json::to_value(provider).unwrap_or_else(|_| json!({}));
    let obj = value.as_object_mut().expect("provider serializes to an object");
    let active_models = provider.models.iter().filter(|m| m.status == "active").count();
    obj.insert("modelCount".into(), json!(provider.models.len()));
    obj.insert("activeModelCount".into(), json!(active_models));
    obj.insert(
        "stale".into(),
        json!(is_stale(provider.last_seen.as_deref(), today)),
    );
    obj.insert(
        "registryKnown".into(),
        json!(state.registry.contains(&provider.id)),
    );
    let (ids, enabled, total) = connection_state(provider, connections);
    obj.insert("connected".into(), json!(enabled > 0));
    obj.insert("connectionIds".into(), json!(ids));
    obj.insert("enabledConnections".into(), json!(enabled));
    obj.insert("totalConnections".into(), json!(total));
    if !include_discontinued_models {
        if let Some(models) = obj.get_mut("models").and_then(Value::as_array_mut) {
            models.retain(|m| m.get("status").and_then(Value::as_str) == Some("active"));
        }
    }
    value
}

fn meta(merged: &MergedCatalog, returned: usize, sync_enabled: bool) -> Value {
    let mut by_category: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut models_by_category: BTreeMap<String, usize> = BTreeMap::new();
    let mut models_by_status: BTreeMap<String, usize> = BTreeMap::new();
    for p in &merged.providers {
        *by_status.entry(p.status.clone()).or_default() += 1;
        if p.status == "active" {
            if let Some(c) = &p.category {
                *by_category.entry(c.clone()).or_default() += 1;
            }
        }
        for m in &p.models {
            *models_by_status.entry(m.status.clone()).or_default() += 1;
            if m.status == "active" {
                if let Some(c) = &m.category {
                    *models_by_category.entry(c.clone()).or_default() += 1;
                }
            }
        }
    }
    json!({
        "schemaVersion": 1,
        "baselineGeneratedAt": merged.baseline_generated_at,
        "overlayGeneratedAt": merged.overlay_generated_at,
        "overlayFetchedAt": merged.overlay_fetched_at,
        "hasOverlay": merged.has_overlay,
        "hasLocalOverrides": merged.has_local,
        "syncEnabled": sync_enabled,
        "sources": merged.sources,
        "providerCount": merged.providers.len(),
        "returnedCount": returned,
        "providersByCategory": by_category,
        "providersByStatus": by_status,
        "modelsByCategory": models_by_category,
        "modelsByStatus": models_by_status,
        "tombstonedProviders": merged.tombstoned_providers,
        "tombstonedModels": merged.tombstoned_models,
        "warnings": merged.warnings,
    })
}

fn truthy(value: Option<&String>) -> bool {
    matches!(
        value.map(String::as_str),
        Some("1") | Some("true") | Some("yes")
    )
}

/// `GET /v1/free-catalog` — see module docs. Defaults: `status=active`,
/// discontinued models trimmed. Invalid enum filters are a 400, not an
/// empty list, so a dashboard typo cannot masquerade as "no providers".
pub async fn catalog_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let status = params
        .get("status")
        .cloned()
        .unwrap_or_else(|| "active".to_string());
    if !["active", "discontinued", "all"].contains(&status.as_str()) {
        return crate::errors::ApiError::new(
            400,
            format!("invalid status filter '{status}' (expected active|discontinued|all)"),
        )
        .into();
    }
    if let Some(category) = params.get("category") {
        if !["permanent", "keyless", "trial", "credits", "unknown"].contains(&category.as_str()) {
            return crate::errors::ApiError::new(
                400,
                format!(
                    "invalid category filter '{category}' (expected permanent|keyless|trial|credits|unknown)"
                ),
            )
            .into();
        }
    }

    let merged = merged_from_data_dir(&state.config.data_dir);
    let q = CatalogQuery {
        search: params.get("search").cloned().filter(|s| !s.trim().is_empty()),
        category: params.get("category").cloned(),
        status: Some(status.clone()),
        auth_type: params.get("authType").cloned(),
        source: params.get("source").cloned(),
        include_discontinued_models: truthy(params.get("includeDiscontinuedModels")),
    };
    let include_discontinued = q.include_discontinued_models || status != "active";
    let connections = state.provider_connections.all_unmasked();
    let today = today_iso();
    let want_connected = params.get("connected").map(|v| truthy(Some(v)));

    let providers: Vec<Value> = query(&merged.providers, &q)
        .into_iter()
        .map(|p| render_provider(&state, p, &connections, include_discontinued, &today))
        .filter(|v| match want_connected {
            Some(want) => v.get("connected").and_then(Value::as_bool) == Some(want),
            None => true,
        })
        .collect();
    let returned = providers.len();
    Json(json!({
        "providers": providers,
        "meta": meta(&merged, returned, crate::free_catalog_sync::load_state(&state.config.data_dir).enabled),
    }))
    .into_response()
}

/// `GET /v1/free-catalog/providers/{id}` — full entry, discontinued
/// models included. Tombstoned providers are gone, hence 404.
pub async fn catalog_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let merged = merged_from_data_dir(&state.config.data_dir);
    let Some(provider) = merged.providers.iter().find(|p| p.id == id) else {
        return crate::errors::ApiError::new(
            404,
            format!("no free-catalog provider '{id}' (unknown id or tombstoned locally)"),
        )
        .into();
    };
    let connections = state.provider_connections.all_unmasked();
    let today = today_iso();
    Json(json!({
        "provider": render_provider(&state, provider, &connections, true, &today),
        "meta": meta(&merged, 1, crate::free_catalog_sync::load_state(&state.config.data_dir).enabled),
    }))
    .into_response()
}

/// `GET /v1/free-catalog/meta` — counts/attribution/layer state only.
pub async fn catalog_meta(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let merged = merged_from_data_dir(&state.config.data_dir);
    let total = merged.providers.len();
    let mut body = Map::new();
    body.insert("meta".into(), meta(&merged, total, crate::free_catalog_sync::load_state(&state.config.data_dir).enabled));
    Json(Value::Object(body)).into_response()
}
