use crate::server::admin::{connection_probe_creds, fetch_models_listing, models_listing_url};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

/// Background task: sync provider `synced_models` from upstream `/models`.
///
/// Runs an immediate round on startup, then a steady cadence.
/// Each round iterates over all enabled provider connections and attempts
/// to refresh their `synced_models` from the upstream `/models` endpoint.
pub fn spawn_background(state: Arc<crate::state::AppState>, ttl_seconds: u64) {
    tokio::spawn(async move {
        // initial attempt
        if let Err(e) = sync_all(&state).await {
            warn!("provider sync: initial round failed: {e}");
        } else {
            info!("provider sync: initial round complete");
        }

        // Seconds, not hours: a sub-hour cadence is what makes this loop
        // observable in a test or a local smoke run.
        let ttl = Duration::from_secs(ttl_seconds.max(1));
        let mut attempts = 0;
        loop {
            crate::sleep_wall(ttl).await;
            match sync_all(&state).await {
                Ok(count) => {
                    info!("provider sync: periodic round complete ({count} connections synced)");
                    attempts = 0;
                }
                Err(e) => {
                    attempts += 1;
                    warn!("provider sync: periodic round failed (attempt {attempts}): {e}");
                }
            }
        }
    });
}

/// Sync all enabled provider connections.
/// Returns the number of connections successfully synced.
async fn sync_all(state: &Arc<crate::state::AppState>) -> Result<usize, String> {
    let connections: Vec<_> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        // Do NOT require a hand-declared `model_list`: discovering the upstream
        // roster is the whole point, and dashboard-created connections start
        // with an empty list.
        .filter(|c| c.enabled)
        .collect();

    if connections.is_empty() {
        return Ok(0);
    }

    let mut synced = 0;
    for conn in connections {
        match sync_one(state, conn.clone(), false).await {
            Ok(cnt) => {
                info!(
                    "provider sync: {} ({}) synced {} models",
                    conn.provider, conn.id, cnt
                );
                synced += 1;
            }
            Err(e) => {
                warn!("provider sync: {} ({}) failed: {}", conn.provider, conn.id, e);
            }
        }
    }
    Ok(synced)
}

/// Refresh one connection immediately, outside the background cadence.
///
/// A dashboard-created connection must not wait up to a full TTL before its
/// `/models` roster is discovered; the admin handlers call this right after the
/// store write.
pub async fn sync_connection_once(
    state: &Arc<crate::state::AppState>,
    conn: crate::server::providers_admin::ProviderConnection,
    admin_triggered: bool,
) -> Result<usize, String> {
    sync_one(state, conn, admin_triggered).await
}

/// Sync a single provider connection's models from upstream.
async fn sync_one(
    state: &Arc<crate::state::AppState>,
    conn: crate::server::providers_admin::ProviderConnection,
    admin_triggered: bool,
) -> Result<usize, String> {
    // Execution-time re-gate: an immediate sync is queued
    // fire-and-forget and the cadence works from a round snapshot,
    // so designation/internal retarget (or an allowInternal
    // opt-out) can land between the spawn/snapshot decision and
    // this dial. Re-read the current row and dial that, never the
    // stale clone; a deleted row is not dialled. Admin triggers
    // additionally refuse a now-protected row; the literal-internal
    // opt-in gate below binds every trigger.
    let Some(conn) = state.provider_connections.get(&conn.id) else {
        return Ok(0);
    };
    if admin_triggered
        && (conn.free_lane_account
            || crate::server::admin::connection_dial_is_internal(state, &conn))
    {
        return Ok(0);
    }
    if !conn.enabled {
        return Err("connection disabled".to_string());
    }
    let Some(entry) = state.registry.get(&conn.provider) else {
        return Err(format!("provider '{}' not registered", conn.provider));
    };
    // Subscription catalogs are not OpenAI /models APIs. Preserve the
    // operator's explicit model list; never probe them with an API-key header.
    if crate::oauth::is_subscription_provider(&conn.provider) {
        return Ok(state.models_for_provider(&conn.provider).len());
    }
    // Search APIs have no OpenAI /models listing either; syncing one
    // would mark an empty roster authoritative and hide its `search`
    // model from the catalogue.
    if crate::search::SearchKind::resolve(
        conn.search_provider.as_deref(),
        &conn.provider,
        conn.base_url.as_deref(),
    )
    .is_some()
    {
        return Ok(state.models_for_provider(&conn.provider).len());
    }
    // Literal-internal opt-in gate for every trigger, background
    // cadence included: spawn_connection_sync refuses the immediate
    // sync, but the periodic round reaches sync_one directly, so
    // this is the choke point that stops a stored/imported internal
    // base without allowInternal being dialled on a timer. Judged
    // on the fresh row re-read above.
    if let Err(e) = crate::server::admin::literal_internal_base_dial_gate(state, &conn) {
        return Err(e.message);
    }
    let (key, base) = connection_probe_creds(state, &conn);
    let Some(base) = base else {
        return Err(format!("no upstream base for '{}'", conn.provider));
    };

    if models_listing_url(&conn, &base).is_none() {
        // Search/fetch provider: no listing exists to sync.
        return Ok(state.models_for_provider(&conn.provider).len());
    }
    let (mut models, metadata) = fetch_models_listing(state, &conn, &entry, &base, key)
        .await
        .map_err(|(_status, detail)| detail)?;
    models.truncate(500);
    if models.is_empty() {
        return Err("upstream returned no models".to_string());
    }

    // Upsert the connection with updated synced_models and metadata.
    // Re-read the stored row first: the clone this sync started from may
    // predate an operator edit (a distributed proxy_url, a rotated key),
    // and upserting it whole would silently revert that edit. A row
    // deleted mid-sync stays deleted.
    // Persist under the gate-apply lock with a fresh re-gate: a
    // designation landing during the fetch must not receive the
    // roster rewrite from an admin-triggered sync.
    let _gate = crate::server::admin::gate_apply_lock();
    let Some(snapshot) = state.provider_connections.get(&conn.id) else {
        return Ok(models.len());
    };
    if admin_triggered
        && (snapshot.free_lane_account
            || crate::server::admin::connection_dial_is_internal(state, &snapshot))
    {
        return Ok(models.len());
    }
    if crate::server::admin::literal_internal_base_dial_gate(state, &snapshot).is_err() {
        return Ok(models.len());
    }
    let mut updated_conn = snapshot.clone();
    updated_conn.synced_models = models.clone();
    updated_conn.model_metadata = metadata;
    updated_conn.synced_at_ms = crate::server::security::now_ms();
    // Refresh the live registry/credential overlay too, so a dynamic
    // `*-compatible-*` connection routes the newly discovered ids without
    // waiting for a restart or an unrelated dashboard edit.
    crate::server::admin::apply_connection(state, &mut updated_conn)
        .map_err(|e| format!("connection rejected: {e}"))?;
    // Conditional: an operator edit after the reload wins.
    let _ = state
        .provider_connections
        .upsert_if_unchanged(Some(&snapshot), updated_conn)?;

    Ok(models.len())
}

/// Convenience for tests: run one full sync cycle synchronously.
#[cfg(test)]
pub async fn sync_all_once(state: &Arc<crate::state::AppState>) -> Result<usize, String> {
    sync_all(state).await
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn background_sync_refuses_literal_internal_base_without_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let conn = crate::server::providers_admin::ProviderConnection {
            id: "c-local".into(),
            provider: "openai".into(),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            allow_internal: Some(false),
            enabled: true,
            ..Default::default()
        };
        state.provider_connections.upsert(conn.clone()).unwrap();
        // Cadence trigger (admin_triggered=false): refused before
        // any dial, naming the opt-in.
        let err = sync_one(&state, conn.clone(), false).await.unwrap_err();
        assert!(err.contains("allowInternal"), "{err}");
        // A stale opted-in clone does not carry the dial once the
        // stored row drops the opt-in: the fresh row is judged.
        let mut stale = conn.clone();
        stale.allow_internal = Some(true);
        let err = sync_one(&state, stale, false).await.unwrap_err();
        assert!(err.contains("allowInternal"), "{err}");
        // Opted in on the stored row: the gate passes and the dial
        // is attempted (dead port, so an in-band network error that
        // does not name the opt-in).
        let mut opted_in = conn;
        opted_in.allow_internal = Some(true);
        state.provider_connections.upsert(opted_in.clone()).unwrap();
        let err = sync_one(&state, opted_in, false).await.unwrap_err();
        assert!(!err.contains("allowInternal"), "{err}");
    }
}
