//! Discovery admin endpoints.
//!
//! Two read-only-with-respect-to-routing surfaces:
//!
//!  * `GET  /v1/discovery/candidates` — the merged candidate list
//!    (`$DATA_DIR/discovered-providers.json`), annotated with whether each row
//!    is currently eligible for automatic/free routing. Refreshing the file is
//!    a separate, explicit action; a plain GET never hits the network.
//!  * `POST /v1/discovery/probe` — fire a single-token probe at one candidate's
//!    upstream and record the verdict against it.
//!
//! Neither endpoint enables or registers anything. Turning a candidate into a
//! routable provider stays a hand action in the provider-connections admin.

use crate::discovery::{
    apply_probe_record, auto_free_eligible, cached_verdict, load, now_ms, persist, probe_once,
    refresh, Candidate, ProbeRecord, VerifiedBy,
};
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::sync::Arc;

/// `GET /v1/discovery/candidates` — the persisted candidate list.
///
/// Pass `?refresh=1` to re-pull both catalogs over the network first. A stale
/// file is served as-is when the network is unreachable (discovery must not
/// take the admin surface down because a third-party site is offline).
pub async fn candidates(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let data_dir = state.config.data_dir.clone();
    let wants_refresh = matches!(
        params.get("refresh").map(String::as_str),
        Some("1") | Some("true") | Some("yes")
    );

    let mut candidates = load(&data_dir);
    let mut refreshed = false;
    let mut refresh_error: Option<String> = None;
    if wants_refresh {
        match refresh(&data_dir).await {
            Ok(fresh) => {
                candidates = fresh;
                refreshed = true;
            }
            Err(e) => {
                refresh_error = Some(e);
            }
        }
    }

    let now = now_ms();
    let rows: Vec<Value> = candidates
        .iter()
        .map(|c| candidate_json(c, now))
        .collect();
    let auto_free = candidates
        .iter()
        .filter(|c| auto_free_eligible(c, now))
        .count();

    axum::Json(json!({
        "candidates": rows,
        "total": candidates.len(),
        "auto_free_eligible": auto_free,
        "note": "candidates only — never auto-enabled; create a provider connection to use one",
        "refreshed": refreshed,
        "refresh_error": refresh_error,
    }))
    .into_response()
}

/// One candidate as the admin API renders it.
pub fn candidate_json(c: &Candidate, now: u128) -> Value {
    let eligible = auto_free_eligible(c, now);
    json!({
        "id": c.id,
        "name": c.name,
        "category": c.category.as_str(),
        "auto_free_eligible": eligible,
        "enabled": c.enabled,
        "url": c.url,
        "api_base_url": c.api_base_url,
        "key_url": c.key_url,
        "card_required": c.card_required,
        "offering": c.offering,
        "limits": c.limits,
        "quota": quota_json(&c.quota),
        "trains_on_data": c.trains_on_data,
        "models": c.models,
        "sources": c.sources,
        "source": match c.source {
            crate::discovery::Source::Primary => "primary",
            crate::discovery::Source::Secondary => "secondary",
        },
        "catalog_verified_at": c.catalog_verified_at,
        "verified_by": match c.verified_by {
            VerifiedBy::Probe => "probe",
            VerifiedBy::Catalog => "catalog",
            VerifiedBy::Unverified => "unverified",
        },
        "verified_at_ms": c.verified_at_ms,
        "last_probe": c.last_probe.as_ref().map(probe_json),
        "guard": {
            "unnamed_upstream": c.guard.unnamed_upstream,
            "sibling_data_licensing": c.guard.sibling_data_licensing,
            "watchlisted": c.guard.watchlisted,
            "free_tier_marketing_only": c.guard.free_tier_marketing_only,
            "blocked": c.guard.blocked(),
            "reasons": c.guard.reasons(),
        },
    })
}

fn quota_json(q: &crate::discovery::Quota) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in [
        ("rpm", q.rpm.map(|x| x as u64)),
        ("rpd", q.rpd.map(|x| x as u64)),
        ("tpm", q.tpm),
        ("tpd", q.tpd),
        ("monthly_token_budget", q.monthly_token_budget),
    ] {
        m.insert(k.to_string(), v.map(Value::from).unwrap_or(Value::Null));
    }
    Value::Object(m)
}

fn probe_json(p: &ProbeRecord) -> Value {
    json!({
        "verdict": match p.verdict {
            crate::discovery::ProbeVerdict::Free => "free",
            crate::discovery::ProbeVerdict::PaidOrInvalid => "paid_or_invalid",
            crate::discovery::ProbeVerdict::UnknownRetry => "unknown_retry",
            crate::discovery::ProbeVerdict::UnknownError => "unknown_error",
        },
        "status": p.status,
        "at_ms": p.at_ms,
        "detail": p.detail,
    })
}

/// `POST /v1/discovery/probe` `{ "id": "<candidate>", "api_key"?: "<key>" }`.
///
/// Probes the candidate's upstream with a one-token chat request and records
/// the verdict on the candidate. Without a key the probe is sent unauthenticated
/// — exactly what a no-account (`Free`) upstream accepts, and what a paid
/// upstream rejects with 401/403. A verdict is only cached when it is inside the
/// 7-day TTL *and* was produced with the same key fingerprint.
///
/// The probe never enables the candidate and never stores the key.
pub async fn probe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> impl IntoResponse {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => return crate::errors::ApiError::new(400, format!("invalid JSON body: {e}")).into(),
    };
    let Some(id) = body.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
        return crate::errors::ApiError::new(400, "missing candidate `id`").into();
    };

    let data_dir = state.config.data_dir.clone();
    let mut candidates = load(&data_dir);
    let now = now_ms();

    let Some(index) = candidates.iter().position(|c| c.id == id) else {
        return crate::errors::ApiError::new(
            404,
            format!("candidate `{id}` not found; refresh discovery first"),
        )
        .into();
    };

    // Probe target: the candidate's own endpoint, else its chat URL derived
    // from the API base, else the site (which will not accept a chat POST, but
    // the 404/405 still tells us the shape).
    let candidate = &candidates[index];
    let Some(endpoint) = candidate
        .api_base_url
        .clone()
        .or_else(|| candidate.url.clone())
    else {
        return crate::errors::ApiError::new(
            400,
            format!("candidate `{id}` publishes no API base URL to probe"),
        )
        .into();
    };
    let key = body
        .get("api_key")
        .and_then(|v| v.as_str())
        .filter(|k| !k.trim().is_empty())
        .map(str::trim)
        .map(str::to_string);
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| candidate.models.first().cloned().unwrap_or_else(|| "default".into()));

    // The endpoint is catalog-supplied data, not operator configuration: a
    // poisoned catalog row must not turn this probe into an internal port
    // scan or harvest the operator's key at an arbitrary host. Public hosts
    // only, https whenever a key is sent, and no redirects — the verdict
    // must be the endpoint's own answer, and a redirect must never carry
    // the bearer key to a second host.
    if let Err(e) = crate::server::providers_admin::validate_base_url_resolved(
        &endpoint,
        crate::server::providers_admin::SsrfPolicy::PublicOnly,
    )
    .await
    {
        return crate::errors::ApiError::new(
            400,
            format!("candidate `{id}` endpoint rejected: {e}"),
        )
        .into();
    }
    if key.is_some() && !endpoint.trim_start().to_ascii_lowercase().starts_with("https://") {
        return crate::errors::ApiError::new(
            400,
            "refusing to send an api_key to a non-https candidate endpoint",
        )
        .into();
    }

    let client = match reqwest::Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => return crate::errors::ApiError::new(500, format!("probe client: {e}")).into(),
    };

    let record = probe_once(&client, &endpoint, key.as_deref(), &model).await;
    state.audit(
        "discovery.probe",
        &format!("candidate {id} → {}", record.status.map(|s| s.to_string()).unwrap_or_else(|| "no response".into())),
        record.verdict.is_free(),
    );

    // A definitive verdict (free or paid/invalid) is authoritative and sets
    // `verified_by = Probe`; a paid verdict is sticky and only such a fresh
    // probe clears it. An unknown verdict (429/5xx/timeout) must not mask a
    // still-fresh free verdict or erase a sticky paid one.
    apply_probe_record(&mut candidates[index], record.clone(), now);
    // Candidates stay candidates: a probe never flips `enabled`.
    candidates[index].enabled = false;
    if let Err(e) = persist(&data_dir, &candidates) {
        return crate::errors::ApiError::new(500, format!("persist candidates: {e}")).into();
    }

    let candidate = &candidates[index];
    axum::Json(json!({
        "id": candidate.id,
        "probe": probe_json(&record),
        "auto_free_eligible": auto_free_eligible(candidate, now),
        "cached": cached_verdict(candidate, key.as_deref(), now).is_some(),
        "note": "verdict cached per (provider, key) for 7 days; candidate remains disabled",
    }))
    .into_response()
}
