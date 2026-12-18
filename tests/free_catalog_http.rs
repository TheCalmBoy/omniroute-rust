//! Free-provider catalog read API over HTTP: management gate, list
//! filters, single-provider shape, overlay/local merge through the data
//! dir, and connected-state annotation. Phase 1 is read-only: no sync,
//! no probing, no network.

use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

const MASTER: &str = "test-master-key";

async fn spawn(state: Arc<AppState>) -> String {
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn test_state(data_dir: std::path::PathBuf) -> Arc<AppState> {
    let mut state = AppState::for_tests(Vec::new(), Some(data_dir));
    state.config.api_key = Some(MASTER.into());
    Arc::new(state)
}

async fn get(client: &reqwest::Client, url: &str, key: Option<&str>) -> (u16, Value) {
    let mut req = client.get(url);
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "unparsed": text }));
    (status, value)
}

#[tokio::test]
async fn catalog_list_is_management_gated_and_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    let (status, _) = get(&client, &format!("{gw}/v1/free-catalog"), None).await;
    assert_eq!(status, 401, "catalog must sit behind the management gate");

    let (status, body) = get(&client, &format!("{gw}/v1/free-catalog"), Some(MASTER)).await;
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();
    assert!(providers.len() >= 90, "active providers: {}", providers.len());
    assert!(providers.iter().all(|p| p["status"] == "active"));
    assert!(
        providers
            .iter()
            .all(|p| p["models"].as_array().unwrap().iter().all(|m| m["status"] == "active")),
        "list payloads trim discontinued models by default"
    );
    let meta = &body["meta"];
    assert_eq!(meta["syncEnabled"], false);
    assert_eq!(meta["hasOverlay"], false);
    assert!(meta["providersByCategory"]["permanent"].as_u64().unwrap() > 50);
    assert!(meta["providersByCategory"]["trial"].as_u64().unwrap() > 0);
    assert!(meta["providersByCategory"]["credits"].as_u64().unwrap() > 0);
    let licenses: Vec<&str> = meta["sources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["license"].as_str())
        .collect();
    assert!(licenses.contains(&"MIT") && licenses.contains(&"CC0-1.0"), "{licenses:?}");

    // Category filter: keyless only, and every row badges keyless.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?category=keyless"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();
    assert!(!providers.is_empty());
    assert!(providers.iter().all(|p| {
        p["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "keyless")
    }));

    // Search finds the hand-curated niche providers neither seed carries.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?search=100milionseek"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["id"], "100milionseek");
    assert_eq!(providers[0]["category"], "credits");
    assert_eq!(providers[0]["connected"], false);
    assert_eq!(providers[0]["registryKnown"], false);

    // Invalid enum filter is a 400, not a silently empty catalog.
    let (status, _) = get(
        &client,
        &format!("{gw}/v1/free-catalog?category=free-ish"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn catalog_provider_detail_and_meta() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/tokenrouter"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let provider = &body["provider"];
    assert_eq!(provider["baseUrl"], "https://api.tokenrouter.com/v1");
    assert_eq!(provider["category"], "unknown");
    assert_eq!(provider["provenance"], "baseline");
    assert_eq!(provider["registryKnown"], true);
    assert!(provider["models"].as_array().unwrap().len() >= 4);
    assert!(provider["models"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["quotaHint"]["uncertain"] == true));

    // Discontinued detail keeps retired models with disabledBy provenance.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?status=discontinued"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let retired = body["providers"].as_array().unwrap();
    assert!(!retired.is_empty());
    assert!(retired.iter().all(|p| p["status"] == "discontinued"));
    assert!(retired
        .iter()
        .all(|p| p["models"].as_array().unwrap().iter().all(|m| m["disabledBy"].is_object())));

    let (status, _) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/no-such-provider"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 404);

    let (status, body) = get(&client, &format!("{gw}/v1/free-catalog/meta"), Some(MASTER)).await;
    assert_eq!(status, 200);
    assert!(body["meta"]["providerCount"].as_u64().unwrap() >= 120);
    assert!(body["meta"]["modelsByStatus"]["discontinued"].as_u64().unwrap() > 300);
}

#[tokio::test]
async fn overlay_and_local_files_merge_through_the_data_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("free-catalog-overlay.json"),
        json!({
            "schemaVersion": 1,
            "generatedAt": "2026-12-20",
            "fetchedAt": "2026-12-21",
            "providers": [{
                "id": "overlay-only",
                "name": "Overlay Only",
                "models": [{"id": "o1", "category": "permanent", "status": "active"}]
            }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("free-catalog-local.json"),
        json!({
            "schemaVersion": 1,
            "tombstones": ["tokenrouter"],
            "providers": [{
                "id": "100milionseek",
                "description": "operator note wins"
            }]
        })
        .to_string(),
    )
    .unwrap();

    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    let (status, body) = get(&client, &format!("{gw}/v1/free-catalog/meta"), Some(MASTER)).await;
    assert_eq!(status, 200);
    assert_eq!(body["meta"]["hasOverlay"], true);
    assert_eq!(body["meta"]["hasLocalOverrides"], true);
    assert_eq!(body["meta"]["overlayGeneratedAt"], "2026-12-20");
    assert_eq!(body["meta"]["overlayFetchedAt"], "2026-12-21");
    assert_eq!(body["meta"]["tombstonedProviders"], 1);

    // Tombstoned provider is gone from detail too.
    let (status, _) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/tokenrouter"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 404);

    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/overlay-only"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["provider"]["provenance"], "synced");

    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/100milionseek"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["provider"]["description"], "operator note wins");
    assert_eq!(body["provider"]["provenance"], "local");
    assert!(
        !body["provider"]["models"].as_array().unwrap().is_empty(),
        "partial local override must not blank baseline models"
    );
}

#[tokio::test]
async fn connected_state_matches_connections_by_id_and_base_url_host() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path().to_path_buf());
    // TokenRouter is a registry provider: match by provider id.
    // 100milionseek is not: match by base-URL host on a compatible family.
    for (id, provider, base_url) in [
        ("c1", "tokenrouter", None),
        (
            "c2",
            "openai-compatible-seek",
            Some("https://100milionseek.top/v1"),
        ),
    ] {
        state
            .provider_connections
            .upsert(omniroute_rust::server::providers_admin::ProviderConnection {
                id: id.into(),
                provider: provider.into(),
                base_url: base_url.map(str::to_string),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
    }
    let gw = spawn(state).await;
    let client = reqwest::Client::new();

    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?connected=true"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let ids: Vec<&str> = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"tokenrouter"), "{ids:?}");
    assert!(ids.contains(&"100milionseek"), "{ids:?}");
    assert!(body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["connected"] == true && p["enabledConnections"].as_u64().unwrap() >= 1));
}
