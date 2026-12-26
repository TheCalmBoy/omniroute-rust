//! Free-provider catalog read API (baseline + overlay/local merge;
//! sync lives in `free_catalog_sync_admin` — see
//! `docs/free-provider-catalog.md` for the full contract
//! the dashboard catalog page builds against).
//!
//! * `GET /v1/free-catalog` — merged provider list, browsable by
//!   filter chips (`category`, `tag`, `capability`, `tos`, `gate`,
//!   `noGate`, `freeType`, `keyRequired`, `minContext`, `authType`,
//!   `source`, `connected`, `status`), sortable (`sort`) and
//!   paginated (`limit`/`offset`); `includeModels=false` returns
//!   grid-card summaries without the model rosters. Chip counts ride
//!   in `meta.facets`. Full contract: `docs/free-provider-catalog.md`.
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
    has_capability, is_stale, key_required, merged_from_data_dir, provider_capabilities,
    provider_free_types, provider_quota, provider_tags, query, region_gated,
    sort_providers, today_iso,
    CatalogProvider, CatalogQuery, MergedCatalog,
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

/// Stored onboarding provenance: which catalog provider each
/// onboarding-created connection belongs to, keyed by connection id.
/// This is what lets a collision-fallback connection (`cf-free` for
/// catalog `cf`) be recognised as that provider's on re-add without
/// ever guessing from a name suffix or a shared host. A record only
/// counts while the live connection still carries the recorded
/// connection-provider id, so a reused connection id cannot inherit
/// another connection's provenance. Missing/corrupt file = no
/// provenance (fail closed: exact-id matching still works).
pub(crate) const ONBOARDING_PROVENANCE_FILE: &str = "free-catalog-onboarding.json";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProvenanceEntry {
    pub catalog_provider: String,
    pub connection_provider: String,
}

pub(crate) type OnboardingProvenance = BTreeMap<String, ProvenanceEntry>;

/// Serializes whole-document load-modify-save of the provenance
/// file: two concurrent onboarding adds (or an add racing a
/// rollback) must not each save a map missing the other's entry.
/// Hold across load+modify+save only; never across an await, and
/// drop before calling rollback, which takes it again.
pub(crate) fn onboarding_provenance_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Locked load-modify-save: the only way to mutate provenance, so
/// no caller can load before locking and lose a concurrent entry.
/// The closure returns whether to persist; a corrupt document is
/// an error and is never overwritten.
pub(crate) fn update_onboarding_provenance<T>(
    data_dir: &std::path::Path,
    update: impl FnOnce(&mut OnboardingProvenance) -> (bool, T),
) -> Result<T, String> {
    let _guard = onboarding_provenance_lock();
    let (mut provenance, warning) = load_onboarding_provenance(data_dir);
    if let Some(warning) = warning {
        return Err(warning);
    }
    let (persist, out) = update(&mut provenance);
    if persist {
        save_onboarding_provenance(data_dir, &provenance)?;
    }
    Ok(out)
}

pub(crate) fn load_onboarding_provenance(
    data_dir: &std::path::Path,
) -> (OnboardingProvenance, Option<String>) {
    let path = data_dir.join(ONBOARDING_PROVENANCE_FILE);
    let text = match crate::read_regular_file_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (BTreeMap::new(), None),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "onboarding provenance unreadable");
            return (
                BTreeMap::new(),
                Some(format!("onboarding provenance ignored: {path:?}: {e}")),
            );
        }
    };
    let parsed: Result<Value, _> = serde_json::from_str(&text);
    // Shape-strict like the backup validator: a schema-1 document
    // whose `connections` is missing/not an object, or with an
    // entry missing its provider strings, is corrupt — it must
    // not read as empty provenance that the next update silently
    // overwrites without quarantine. Unknown fields still load,
    // so the persist guard can name and refuse them.
    let valid = parsed.ok().and_then(|value| {
        if value.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        let connections = value.get("connections")?.as_object()?;
        let mut out = BTreeMap::new();
        for (id, entry) in connections {
            let catalog = entry
                .get("catalogProvider")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())?;
            let connection = entry
                .get("connectionProvider")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())?;
            out.insert(
                id.clone(),
                ProvenanceEntry {
                    catalog_provider: catalog.to_string(),
                    connection_provider: connection.to_string(),
                },
            );
        }
        Some(out)
    });
    match valid {
        Some(out) => (out, None),
        None => {
            crate::quarantine_corrupt_state(
                &path,
                "onboarding provenance unparsable or unsupported schema",
            );
            (
                BTreeMap::new(),
                Some(
                    "onboarding provenance ignored: unparsable or unsupported schema; original quarantined"
                        .to_string(),
                ),
            )
        }
    }
}

/// Persist the provenance map atomically (tmp + rename in the data
/// dir), so a crash mid-write cannot leave a half-written record that
/// a later add would misread.
pub(crate) fn save_onboarding_provenance(
    data_dir: &std::path::Path,
    provenance: &OnboardingProvenance,
) -> Result<(), String> {
    // Unknown/future fields on disk (top level or inside a
    // connection entry) would be dropped by this typed rewrite;
    // refuse instead, like the sibling stores (GAP6 G2). The
    // onboarding caller rolls the connection back on this error,
    // and the load-modify-save map is discarded unpublished.
    let unknown = crate::unknown_object_fields(
        &data_dir.join(ONBOARDING_PROVENANCE_FILE),
        |document, report| {
            crate::report_unknown_keys(
                document,
                "",
                &["schemaVersion", "connections"],
                &mut *report,
            );
            if let Some(connections) = document.get("connections").and_then(|v| v.as_object()) {
                for entry in connections.values() {
                    if let Some(entry) = entry.as_object() {
                        crate::report_unknown_keys(
                            entry,
                            "connections",
                            &["catalogProvider", "connectionProvider"],
                            &mut *report,
                        );
                    }
                }
            }
        },
    );
    if !unknown.is_empty() {
        return Err(crate::unknown_fields_persist_error(
            ONBOARDING_PROVENANCE_FILE,
            &unknown,
        ));
    }
    let connections: Map<String, Value> = provenance
        .iter()
        .map(|(id, entry)| {
            (
                id.clone(),
                json!({
                    "catalogProvider": entry.catalog_provider,
                    "connectionProvider": entry.connection_provider,
                }),
            )
        })
        .collect();
    let doc = json!({ "schemaVersion": 1, "connections": connections });
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = data_dir.join(format!(
        "{ONBOARDING_PROVENANCE_FILE}.tmp-{}-{nonce}",
        std::process::id()
    ));
    std::fs::write(&tmp, text).map_err(|e| format!("write provenance: {e}"))?;
    std::fs::rename(&tmp, data_dir.join(ONBOARDING_PROVENANCE_FILE))
        .map_err(|e| format!("rename provenance: {e}"))
}

/// Exact identity: the connection names the catalog provider id
/// itself, or a legacy compatible-family id whose slug is exactly
/// that id (`openai-compatible-<id>` — stored provenance in the id).
/// A `-<id>` suffix on some other name (`evil-<id>`, `<other>-<id>`)
/// is NOT identity, however suggestive.
pub(crate) fn exact_connection_match(
    catalog_id: &str,
    connection: &crate::server::providers_admin::ProviderConnection,
) -> bool {
    connection.provider == catalog_id
        || (crate::registry::legacy_custom_kind(&connection.provider).is_some()
            && crate::registry::short_provider_slug(&connection.provider) == catalog_id)
}

/// Stored-provenance identity (see [`load_onboarding_provenance`]).
fn provenance_match(
    provider: &CatalogProvider,
    connection: &crate::server::providers_admin::ProviderConnection,
    provenance: &OnboardingProvenance,
) -> bool {
    provenance.get(&connection.id).is_some_and(|entry| {
        entry.catalog_provider == provider.id
            && entry.connection_provider == connection.provider
    })
}

/// Whether a connection may be treated as this catalog provider's —
/// the only connections onboarding may write to and the only ones
/// that count as connected: exact id or stored provenance, never a
/// suffix/host resemblance.
pub(crate) fn owned_connection_match(
    provider: &CatalogProvider,
    connection: &crate::server::providers_admin::ProviderConnection,
    provenance: &OnboardingProvenance,
) -> bool {
    exact_connection_match(&provider.id, connection)
        || provenance_match(provider, connection, provenance)
}

/// Hint-only resemblance: a `-<id>` name suffix or a shared base-URL
/// host. Useful to tell the operator "this existing connection might
/// be the same upstream" — never a write target and never counted as
/// connected, because an unrelated connection can share a host (every
/// tenant of a gateway) or end in the same suffix by accident.
pub(crate) fn hint_connection_match(
    provider: &CatalogProvider,
    connection: &crate::server::providers_admin::ProviderConnection,
    provenance: &OnboardingProvenance,
) -> bool {
    if owned_connection_match(provider, connection, provenance) {
        return false;
    }
    if connection.provider.ends_with(&format!("-{}", provider.id)) {
        return true;
    }
    let catalog_host = provider.base_url.as_deref().and_then(host_of);
    match (catalog_host, connection.base_url.as_deref().and_then(host_of)) {
        (Some(want), Some(got)) => want == got,
        _ => false,
    }
}

/// Connection state for one catalog provider: owned connections only
/// (exact id / stored provenance). Hint matches are reported
/// separately ([`connection_hints`]) and never inflate this.
pub(crate) fn connection_state(
    provider: &CatalogProvider,
    connections: &[crate::server::providers_admin::ProviderConnection],
    provenance: &OnboardingProvenance,
) -> (Vec<String>, usize, usize) {
    let matching: Vec<_> = connections
        .iter()
        .filter(|c| owned_connection_match(provider, c, provenance))
        .collect();
    let ids = matching.iter().map(|c| c.id.clone()).collect();
    let enabled = matching.iter().filter(|c| c.enabled).count();
    (ids, enabled, matching.len())
}

/// Ids of hint-only connections (suffix/host resemblance), for
/// display as "possibly the same upstream" — never written to.
pub(crate) fn connection_hints(
    provider: &CatalogProvider,
    connections: &[crate::server::providers_admin::ProviderConnection],
    provenance: &OnboardingProvenance,
) -> Vec<String> {
    connections
        .iter()
        .filter(|c| hint_connection_match(provider, c, provenance))
        .map(|c| c.id.clone())
        .collect()
}

/// Render one provider with the runtime annotations the dashboard needs.
/// `include_discontinued_models` false trims retired models from list
/// payloads; `include_models` false empties `models` for grid-card
/// summaries (detail endpoint fetches the roster). Counts, tags and
/// capability rollups always describe the full entry either way.
pub(crate) fn render_provider(
    state: &AppState,
    provider: &CatalogProvider,
    connections: &[crate::server::providers_admin::ProviderConnection],
    provenance: &OnboardingProvenance,
    include_discontinued_models: bool,
    include_models: bool,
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
    let (ids, enabled, total) = connection_state(provider, connections, provenance);
    obj.insert("connected".into(), json!(enabled > 0));
    obj.insert("connectionIds".into(), json!(ids));
    obj.insert("enabledConnections".into(), json!(enabled));
    obj.insert("totalConnections".into(), json!(total));
    // Hint-only resemblances (suffix/host): shown so the operator can
    // recognise a hand-added connection to the same upstream, but they
    // are not connected state and never an onboarding write target.
    let hints = connection_hints(provider, connections, provenance);
    obj.insert("possibleConnections".into(), json!(hints.len()));
    obj.insert("possibleConnectionIds".into(), json!(hints));
    // Derived browsing fields (see free_catalog::provider_tags): only
    // stated facts become tags; unknowns stay null / absent.
    obj.insert("tags".into(), json!(provider_tags(provider)));
    obj.insert("keyRequired".into(), json!(key_required(provider)));
    obj.insert(
        "capabilities".into(),
        serde_json::to_value(provider_capabilities(provider)).unwrap_or_else(|_| json!({})),
    );
    obj.insert("freeTypes".into(), json!(provider_free_types(provider)));
    obj.insert("region".into(), Value::Null);
    obj.insert("regionGated".into(), json!(region_gated(provider)));
    let quota = provider_quota(provider);
    obj.insert("cardRequired".into(), json!(quota.card_required));
    obj.insert(
        "quota".into(),
        serde_json::to_value(&quota).unwrap_or_else(|_| json!({})),
    );
    // Base URL resolution, never guessed: catalog value first, else
    // the gateway registry's own endpoint for known providers (which
    // may be a full chat-completions URL, not an API root — onboarding
    // handles both; the dashboard must not append paths blindly).
    // `baseUrl` itself stays the catalog value (null when uncatalogued).
    let registry_base = state
        .registry
        .get(&provider.id)
        .filter(|e| e.id == provider.id)
        .map(|e| e.base_url.clone());
    let (resolved, resolved_source) = match (&provider.base_url, &registry_base) {
        (Some(url), _) => (Some(url.clone()), Some("catalog")),
        (None, Some(url)) => (Some(url.clone()), Some("registry")),
        (None, None) => (None, None),
    };
    obj.insert("resolvedBaseUrl".into(), json!(resolved));
    obj.insert("resolvedBaseUrlSource".into(), json!(resolved_source));
    let requires_executor = crate::free_catalog_discovery::requires_executor(provider);
    obj.insert("requiresExecutor".into(), json!(requires_executor));
    obj.insert(
        "baseUrlUnknownReason".into(),
        if requires_executor {
            json!("executor-only provider: its endpoint is a web/CLI session integration, not an OpenAI-compatible API root; onboarding needs a dedicated executor, not an operator-supplied base URL")
        } else if resolved.is_none() {
            json!("no base URL in the catalog sources and the provider is not in the gateway registry; the operator must supply one at onboarding")
        } else {
            Value::Null
        },
    );
    if !include_models {
        obj.insert("models".into(), json!([]));
    } else if !include_discontinued_models {
        if let Some(models) = obj.get_mut("models").and_then(Value::as_array_mut) {
            models.retain(|m| m.get("status").and_then(Value::as_str) == Some("active"));
        }
    }
    value
}

/// Chip counts for browsing without search: how many providers carry
/// each category / tag / capability / gate / posture. Counted over
/// the providers matching the request's `status` filter only (the
/// unfiltered browse set), so counts stay stable while other chips
/// narrow the list. Unknown facts count only in their explicit
/// `unknown` buckets (`tos`, `keyRequired`), never as a positive tag.
fn facets(merged: &MergedCatalog, status: &str) -> Value {
    let mut categories: BTreeMap<String, usize> = BTreeMap::new();
    let mut auth_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut tos: BTreeMap<String, usize> = BTreeMap::new();
    let mut tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut capabilities: BTreeMap<String, usize> = BTreeMap::new();
    let mut gates: BTreeMap<String, usize> = BTreeMap::new();
    let mut free_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut key_req: BTreeMap<String, usize> = BTreeMap::new();
    let mut card_req: BTreeMap<String, usize> = BTreeMap::new();
    for p in merged
        .providers
        .iter()
        .filter(|p| status == "all" || p.status == status)
    {
        for c in &p.categories {
            *categories.entry(c.clone()).or_default() += 1;
        }
        *auth_types.entry(p.auth_type.clone()).or_default() += 1;
        *tos.entry(p.tos.clone().unwrap_or_else(|| "unknown".to_string()))
            .or_default() += 1;
        for t in provider_tags(p) {
            *tags.entry(t).or_default() += 1;
        }
        for capability in ["vision", "thinking", "tools", "image", "audio", "video", "embeddings"] {
            if has_capability(p, capability) {
                *capabilities.entry(capability.to_string()).or_default() += 1;
            }
        }
        for g in &p.gates {
            *gates.entry(g.clone()).or_default() += 1;
        }
        for t in provider_free_types(p) {
            *free_types.entry(t).or_default() += 1;
        }
        let bucket = match key_required(p) {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        };
        *key_req.entry(bucket.to_string()).or_default() += 1;
        let bucket = match crate::free_catalog::card_required(p) {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        };
        *card_req.entry(bucket.to_string()).or_default() += 1;
    }
    json!({
        "categories": categories,
        "authTypes": auth_types,
        "tos": tos,
        "tags": tags,
        "capabilities": capabilities,
        "gates": gates,
        "freeTypes": free_types,
        "keyRequired": key_req,
        "cardRequired": card_req,
    })
}

/// Pagination echo for list responses. `totalCount` is the filtered
/// count before paging; `returnedCount` is this page. No `limit`
/// means the whole filtered list (the pre-pagination behaviour).
struct Page {
    total: usize,
    limit: Option<usize>,
    offset: usize,
}

fn meta(merged: &MergedCatalog, returned: usize, page: &Page, facet_status: &str, sync_enabled: bool) -> Value {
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
        "totalCount": page.total,
        "limit": page.limit,
        "offset": page.offset,
        "hasMore": page.offset + returned < page.total,
        "facets": facets(merged, facet_status),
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

/// Comma-separated multi-value parameter, trimmed, empties dropped.
fn csv(params: &BTreeMap<String, String>, name: &str) -> Vec<String> {
    params
        .get(name)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn invalid(message: String) -> Response {
    crate::errors::ApiError::new(400, message).into()
}

/// `GET /v1/free-catalog` — see module docs. Defaults: `status=active`,
/// discontinued models trimmed, category-strength order, no pagination
/// limit. Invalid enum/numeric filters are a 400, not an empty list,
/// so a dashboard typo cannot masquerade as "no providers". Open
/// vocabularies (`tag`, `gate`, `noGate`, `freeType`, `source`) are
/// not validated: an unknown value simply matches nothing.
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
        return invalid(format!(
            "invalid status filter '{status}' (expected active|discontinued|all)"
        ));
    }
    let categories = csv(&params, "category");
    for category in &categories {
        if !["permanent", "keyless", "trial", "credits", "unknown"].contains(&category.as_str()) {
            return invalid(format!(
                "invalid category filter '{category}' (expected permanent|keyless|trial|credits|unknown, comma-separated for several)"
            ));
        }
    }
    let auth_types = csv(&params, "authType");
    for auth_type in &auth_types {
        if !["api-key", "oauth", "none", "cookie", "unknown"].contains(&auth_type.as_str()) {
            return invalid(format!(
                "invalid authType filter '{auth_type}' (expected api-key|oauth|none|cookie|unknown, comma-separated for several)"
            ));
        }
    }
    let tos = csv(&params, "tos");
    for posture in &tos {
        if !["ok", "caution", "avoid", "ambiguous", "unknown"].contains(&posture.as_str()) {
            return invalid(format!(
                "invalid tos filter '{posture}' (expected ok|caution|avoid|ambiguous|unknown, comma-separated for several)"
            ));
        }
    }
    let capabilities = csv(&params, "capability");
    for capability in &capabilities {
        if !["vision", "thinking", "tools", "text", "image", "audio", "video", "embeddings"]
            .contains(&capability.as_str())
        {
            return invalid(format!(
                "invalid capability filter '{capability}' (expected vision|thinking|tools|text|image|audio|video|embeddings, comma-separated for several)"
            ));
        }
    }
    for name in ["keyRequired", "cardRequired"] {
        if let Some(value) = params.get(name) {
            if !["true", "false", "unknown"].contains(&value.as_str()) {
                return invalid(format!(
                    "invalid {name} filter '{value}' (expected true|false|unknown)"
                ));
            }
        }
    }
    let sort = params
        .get("sort")
        .cloned()
        .unwrap_or_else(|| "category".to_string());
    if !["category", "name", "models", "recent"].contains(&sort.as_str()) {
        return invalid(format!(
            "invalid sort '{sort}' (expected category|name|models|recent)"
        ));
    }
    let limit = match params.get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(limit) if (1..=500).contains(&limit) => Some(limit),
            _ => {
                return invalid(format!(
                    "invalid limit '{raw}' (expected an integer 1-500)"
                ))
            }
        },
        None => None,
    };
    let offset = match params.get("offset") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(offset) => offset,
            Err(_) => {
                return invalid(format!(
                    "invalid offset '{raw}' (expected a non-negative integer)"
                ))
            }
        },
        None => 0,
    };
    let min_context = match params.get("minContext") {
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) if value > 0 => Some(value),
            _ => {
                return invalid(format!(
                    "invalid minContext '{raw}' (expected a positive integer)"
                ))
            }
        },
        None => None,
    };
    let include_models = match params.get("includeModels").map(String::as_str) {
        None | Some("1") | Some("true") | Some("yes") => true,
        Some("0") | Some("false") | Some("no") => false,
        Some(raw) => {
            return invalid(format!(
                "invalid includeModels '{raw}' (expected true|false)"
            ))
        }
    };

    let merged = merged_from_data_dir(&state.config.data_dir);
    let q = CatalogQuery {
        search: params.get("search").cloned().filter(|s| !s.trim().is_empty()),
        categories,
        status: Some(status.clone()),
        auth_types,
        source: params.get("source").cloned(),
        tags: csv(&params, "tag"),
        capabilities,
        tos,
        gates: csv(&params, "gate"),
        exclude_gates: csv(&params, "noGate"),
        free_types: csv(&params, "freeType"),
        key_required: params.get("keyRequired").cloned(),
        card_required: params.get("cardRequired").cloned(),
        min_context,
        include_discontinued_models: truthy(params.get("includeDiscontinuedModels")),
    };
    let include_discontinued = q.include_discontinued_models || status != "active";
    let connections = state.provider_connections.all_unmasked();
    let (provenance, _) = load_onboarding_provenance(&state.config.data_dir);
    let today = today_iso();
    let want_connected = params.get("connected").map(|v| truthy(Some(v)));

    let mut filtered: Vec<&CatalogProvider> = query(&merged.providers, &q)
        .into_iter()
        .filter(|p| match want_connected {
            Some(want) => (connection_state(p, &connections, &provenance).1 > 0) == want,
            None => true,
        })
        .collect();
    sort_providers(&mut filtered, &sort);
    let total = filtered.len();
    let providers: Vec<Value> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX))
        .map(|p| {
            render_provider(
                &state,
                p,
                &connections,
                &provenance,
                include_discontinued,
                include_models,
                &today,
            )
        })
        .collect();
    let returned = providers.len();
    let page = Page {
        total,
        limit,
        offset,
    };
    Json(json!({
        "providers": providers,
        "meta": meta(&merged, returned, &page, &status, crate::free_catalog_sync::load_state(&state.config.data_dir).enabled),
    }))
    .into_response()
}

/// Resolve a detail lookup to a catalog entry. The dashboard asks by
/// the provider-group id it is showing, which is not always the
/// catalog id: a legacy `openai-compatible-<slug>` connection, a
/// static alias (`claude` for `anthropic`), or a short custom slug
/// minted for the same upstream (onboarding's collision fallback
/// included). Exact id wins; then the legacy family prefix is
/// stripped; then the alias table; finally a connection under this
/// provider id whose base-URL host matches exactly one catalog
/// entry. Ambiguous host matches resolve to nothing rather than
/// guessing which provider's quota card to show.
fn resolve_catalog_provider<'a>(
    merged: &'a MergedCatalog,
    connections: &[crate::server::providers_admin::ProviderConnection],
    id: &str,
) -> Option<&'a CatalogProvider> {
    let by_id = |want: &str| merged.providers.iter().find(|p| p.id == want);
    if let Some(provider) = by_id(id) {
        return Some(provider);
    }
    let slug = crate::registry::short_provider_slug(id);
    if slug != id {
        if let Some(provider) = by_id(slug) {
            return Some(provider);
        }
    }
    if let Some(canonical) = crate::registry::resolve_provider_alias(id) {
        if let Some(provider) = by_id(canonical) {
            return Some(provider);
        }
    }
    let hosts: Vec<String> = connections
        .iter()
        .filter(|c| c.provider == id)
        .filter_map(|c| c.base_url.as_deref().and_then(host_of))
        .collect();
    if hosts.is_empty() {
        return None;
    }
    let mut matched: Option<&CatalogProvider> = None;
    for provider in &merged.providers {
        let Some(host) = provider.base_url.as_deref().and_then(host_of) else {
            continue;
        };
        if hosts.contains(&host) {
            if matched.is_some() {
                return None;
            }
            matched = Some(provider);
        }
    }
    matched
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
    let connections = state.provider_connections.all_unmasked();
    let (provenance, _) = load_onboarding_provenance(&state.config.data_dir);
    let Some(provider) = resolve_catalog_provider(&merged, &connections, &id) else {
        return crate::errors::ApiError::new(
            404,
            format!("no free-catalog provider '{id}' (unknown id or tombstoned locally)"),
        )
        .into();
    };
    let today = today_iso();
    let page = Page {
        total: 1,
        limit: None,
        offset: 0,
    };
    Json(json!({
        "provider": render_provider(&state, provider, &connections, &provenance, true, true, &today),
        "meta": meta(&merged, 1, &page, "active", crate::free_catalog_sync::load_state(&state.config.data_dir).enabled),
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
    let page = Page {
        total,
        limit: None,
        offset: 0,
    };
    let mut body = Map::new();
    body.insert("meta".into(), meta(&merged, total, &page, "active", crate::free_catalog_sync::load_state(&state.config.data_dir).enabled));
    Json(Value::Object(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::providers_admin::ProviderConnection;

    fn provider() -> CatalogProvider {
        CatalogProvider {
            id: "seek".to_string(),
            base_url: Some("https://api.seek.example/v1".to_string()),
            ..Default::default()
        }
    }

    fn conn(id: &str, provider: &str, base_url: Option<&str>) -> ProviderConnection {
        ProviderConnection {
            free_lane_account: false,
            id: id.to_string(),
            provider: provider.to_string(),
            base_url: base_url.map(str::to_string),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn suffix_and_host_matches_are_hints_never_owned() {
        let provider = provider();
        let connections = vec![
            conn("exact", "seek", None),
            conn("legacy", "openai-compatible-seek", None),
            conn("suffix", "evil-seek", None),
            conn("host", "unrelated", Some("https://api.seek.example/other")),
            conn("none", "other", Some("https://elsewhere.example/v1")),
        ];
        let provenance = OnboardingProvenance::new();
        let (ids, enabled, total) = connection_state(&provider, &connections, &provenance);
        assert_eq!(ids, ["exact", "legacy"]);
        assert_eq!((enabled, total), (2, 2));
        assert_eq!(
            connection_hints(&provider, &connections, &provenance),
            ["suffix", "host"],
            "suffix/host resemblance is a display hint only"
        );
    }

    #[test]
    fn stored_provenance_owns_the_fallback_slug_and_only_while_it_matches() {
        let provider = provider();
        let fallback = conn("c1", "seek-free", None);
        let mut provenance = OnboardingProvenance::new();
        // Without a record, the fallback slug is not identity.
        assert!(!owned_connection_match(&provider, &fallback, &provenance));
        provenance.insert(
            "c1".to_string(),
            ProvenanceEntry {
                catalog_provider: "seek".to_string(),
                connection_provider: "seek-free".to_string(),
            },
        );
        assert!(owned_connection_match(&provider, &fallback, &provenance));
        // A reused connection id under a different provider does not
        // inherit the record.
        let reused = conn("c1", "someone-else", None);
        assert!(!owned_connection_match(&provider, &reused, &provenance));
        // Nor does a record for a different catalog provider.
        provenance.get_mut("c1").unwrap().catalog_provider = "other".to_string();
        assert!(!owned_connection_match(&provider, &fallback, &provenance));
    }

    #[test]
    fn provenance_persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields (top level or inside an entry): a
        // save must refuse and leave the file byte-identical,
        // like the sibling stores.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ONBOARDING_PROVENANCE_FILE);
        let stored = r#"{"schemaVersion":1,"connections":{"c1":{"catalogProvider":"seek","connectionProvider":"seek-free","future_entry":1}},"future_top_field":1}"#;
        std::fs::write(&path, stored).unwrap();
        let err = update_onboarding_provenance(dir.path(), |provenance| {
            provenance.insert(
                "c2".to_string(),
                ProvenanceEntry {
                    catalog_provider: "other".to_string(),
                    connection_provider: "other-free".to_string(),
                },
            );
            (true, ())
        })
        .unwrap_err();
        for label in ["future_top_field", "connections.future_entry"] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        let (provenance, warning) = load_onboarding_provenance(dir.path());
        assert!(warning.is_none());
        assert_eq!(provenance.len(), 1, "refused add unpublished");
        // A known-only document persists.
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"connections":{"c1":{"catalogProvider":"seek","connectionProvider":"seek-free"}}}"#,
        )
        .unwrap();
        update_onboarding_provenance(dir.path(), |provenance| {
            provenance.insert(
                "c2".to_string(),
                ProvenanceEntry {
                    catalog_provider: "other".to_string(),
                    connection_provider: "other-free".to_string(),
                },
            );
            (true, ())
        })
        .unwrap();
        let (provenance, warning) = load_onboarding_provenance(dir.path());
        assert!(warning.is_none());
        assert_eq!(provenance.len(), 2);
    }

    #[test]
    fn malformed_provenance_shapes_are_quarantined_not_overwritten() {
        // A schema-1 document with a malformed `connections`
        // shape is corrupt, like the backup validator treats it:
        // it must not read as empty provenance that the next
        // update silently overwrites. The update is refused, the
        // original is quarantined byte-for-byte, and only then
        // can a fresh document be written.
        for stored in [
            r#"{"schemaVersion":1,"connections":[]}"#,
            r#"{"schemaVersion":1}"#,
            r#"{"schemaVersion":1,"connections":{"c1":"seek"}}"#,
            r#"{"schemaVersion":1,"connections":{"c1":{"catalogProvider":"seek"}}}"#,
            r#"{"schemaVersion":1,"connections":{"c1":{"catalogProvider":"","connectionProvider":"seek-free"}}}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(ONBOARDING_PROVENANCE_FILE);
            std::fs::write(&path, stored).unwrap();
            let err = update_onboarding_provenance(dir.path(), |provenance| {
                provenance.insert(
                    "c2".to_string(),
                    ProvenanceEntry {
                        catalog_provider: "other".to_string(),
                        connection_provider: "other-free".to_string(),
                    },
                );
                (true, ())
            })
            .unwrap_err();
            assert!(err.contains("ignored"), "{stored}: {err}");
            assert!(!path.exists(), "{stored}: original quarantined, not overwritten");
            let quarantined: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .contains(".corrupt-")
                })
                .collect();
            assert_eq!(quarantined.len(), 1, "{stored}");
            assert_eq!(
                std::fs::read_to_string(quarantined[0].path()).unwrap(),
                stored,
                "{stored}: quarantine preserves the original bytes"
            );
            update_onboarding_provenance(dir.path(), |provenance| {
                provenance.insert(
                    "c2".to_string(),
                    ProvenanceEntry {
                        catalog_provider: "other".to_string(),
                        connection_provider: "other-free".to_string(),
                    },
                );
                (true, ())
            })
            .unwrap();
            let (provenance, warning) = load_onboarding_provenance(dir.path());
            assert!(warning.is_none());
            assert_eq!(provenance.len(), 1);
        }
    }

    #[test]
    fn concurrent_provenance_adds_all_survive() {
        let dir = tempfile::tempdir().unwrap();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    update_onboarding_provenance(&path, |provenance| {
                        provenance.insert(
                            format!("c{i}"),
                            ProvenanceEntry {
                                catalog_provider: format!("cat{i}"),
                                connection_provider: format!("conn{i}"),
                            },
                        );
                        (true, ())
                    })
                    .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let (provenance, warning) = load_onboarding_provenance(dir.path());
        assert!(warning.is_none());
        assert_eq!(provenance.len(), 8, "no concurrent add lost");
    }

}
