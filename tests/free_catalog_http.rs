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
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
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
async fn connected_state_is_exact_id_only_and_host_match_is_a_hint() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path().to_path_buf());
    // TokenRouter is a registry provider: exact provider id connects.
    // 100milionseek's connection only shares the base-URL host: that
    // is a display hint, never connected state (and never an
    // onboarding write target).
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
                free_lane_account: false,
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
    assert!(!ids.contains(&"100milionseek"), "host hint is not connected: {ids:?}");
    assert!(body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["connected"] == true && p["enabledConnections"].as_u64().unwrap() >= 1));

    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/100milionseek"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["provider"]["connected"], false);
    assert_eq!(body["provider"]["connectionIds"], json!([]));
    assert_eq!(body["provider"]["possibleConnectionIds"], json!(["c2"]));
}

#[tokio::test]
async fn catalog_browsing_chips_pagination_and_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    // Grid summaries: no model rosters, but tags/capabilities/quota and
    // facet counts for chips are all present without any search term.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?includeModels=false&limit=5&offset=0&sort=name"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 5);
    assert!(providers.iter().all(|p| p["models"].as_array().unwrap().is_empty()));
    assert!(providers.iter().all(|p| p["activeModelCount"].as_u64().unwrap() >= 1));
    assert!(providers.iter().all(|p| p["tags"].is_array()
        && p["capabilities"].is_object()
        && p["quota"].is_object()
        && p["region"].is_null()));
    let meta = &body["meta"];
    assert!(meta["totalCount"].as_u64().unwrap() >= 90);
    assert_eq!(meta["returnedCount"], 5);
    assert_eq!(meta["limit"], 5);
    assert_eq!(meta["offset"], 0);
    assert_eq!(meta["hasMore"], true);
    assert!(meta["facets"]["categories"]["permanent"].as_u64().unwrap() > 50);
    assert!(meta["facets"]["tags"]["key-required"].as_u64().unwrap() > 0);
    assert!(meta["facets"]["keyRequired"]["unknown"].as_u64().unwrap() > 0);
    assert!(meta["facets"]["cardRequired"]["false"].as_u64().unwrap() > 0);
    assert!(meta["facets"]["capabilities"]["vision"].as_u64().unwrap() > 0);

    // Pages are disjoint and together cover the filtered total.
    let (_, page2) = get(
        &client,
        &format!("{gw}/v1/free-catalog?includeModels=false&limit=5&offset=5&sort=name"),
        Some(MASTER),
    )
    .await;
    let ids1: Vec<&str> = providers.iter().map(|p| p["id"].as_str().unwrap()).collect();
    let ids2: Vec<&str> = page2["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert!(ids1.iter().all(|id| !ids2.contains(id)), "{ids1:?} vs {ids2:?}");

    // Chip stacking: category OR, tag/capability AND, known values only.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?category=trial,credits&includeModels=false"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body["providers"].as_array().unwrap().iter().all(|p| {
        p["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "trial" || c == "credits")
    }));
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?tag=permanent,vision&capability=vision&cardRequired=false&includeModels=false"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body["providers"].as_array().unwrap().iter().all(|p| {
        p["capabilities"]["vision"] == true && p["cardRequired"] == false
    }));

    // Invalid chip/pagination values are 400s, not empty grids.
    for bad in [
        "limit=0",
        "limit=501",
        "offset=-1",
        "sort=popular",
        "capability=telepathy",
        "keyRequired=maybe",
        "cardRequired=maybe",
        "tos=shrug",
        "authType=smoke-signal",
        "minContext=0",
        "includeModels=perhaps",
    ] {
        let (status, _) = get(&client, &format!("{gw}/v1/free-catalog?{bad}"), Some(MASTER)).await;
        assert_eq!(status, 400, "{bad}");
    }
}

#[tokio::test]
async fn catalog_detail_quota_card_and_base_url_are_honest_unknowns() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    // Agnes: retired in the TS source, description claims no card, no
    // quota numbers anywhere. Base-URL discovery filled its endpoint
    // from a named source, with provenance. Quota unknowns stay
    // null + reason.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/agnes"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let agnes = &body["provider"];
    assert_eq!(agnes["status"], "discontinued");
    assert_eq!(agnes["cardRequired"], false);
    assert_eq!(agnes["keyRequired"], true);
    assert!(agnes["baseUrl"].as_str().unwrap().contains("agnes-ai.com"));
    assert_eq!(agnes["resolvedBaseUrlSource"], "catalog");
    assert!(agnes["baseUrlProvenance"]["source"].is_string());
    assert!(agnes["baseUrlProvenance"]["confidence"].is_string());
    assert_eq!(agnes["requiresExecutor"], false);
    assert!(agnes["baseUrlUnknownReason"].is_null());

    // DuckDuckGo: executor-only + ToS avoid with a stated reason and
    // source, and no inherited volcengine evidence (carry-over bug).
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/duckduckgo-web"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    let ddg = &body["provider"];
    assert_eq!(ddg["requiresExecutor"], true);
    assert_eq!(ddg["baseUrlProvenance"]["kind"], "executor");
    assert_eq!(ddg["tos"], "avoid");
    assert!(ddg["tosReason"].as_str().unwrap().contains("Duck.ai"));
    assert!(ddg["tosEvidenceUrl"].as_str().unwrap().contains("duckduckgo.com"));
    assert!(!ddg["evidenceUrls"]
        .as_array()
        .map(|urls| urls.iter().any(|u| u.as_str().is_some_and(|u| u.contains("volcengine"))))
        .unwrap_or(false));
    let quota = &agnes["quota"];
    assert!(quota["tokensPerDay"].is_null());
    assert!(quota["requestsPerDay"].is_null());
    assert!(quota["requestsPerMinute"].is_null());
    assert_eq!(quota["resetPeriods"].as_array().unwrap().len(), 0);
    assert!(quota["unknownReason"].as_str().unwrap().contains("retired"));

    // A provider neither source nor registry can place: resolved URL
    // is null and the reason tells the operator what to do.
    let (status, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/100milionseek"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["provider"]["resolvedBaseUrlSource"], "catalog");
    assert_eq!(body["provider"]["cardRequired"], false);

    let (_, body) = get(
        &client,
        &format!("{gw}/v1/free-catalog?includeModels=false&limit=500"),
        Some(MASTER),
    )
    .await;
    let unplaced: Vec<&Value> = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["resolvedBaseUrl"].is_null())
        .collect();
    // Discovery fills every endpoint except agy's (executor-only, no
    // literal URL); the unplaced remainder must name the reason.
    assert_eq!(
        unplaced.iter().map(|p| p["id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["agy"]
    );
    assert!(unplaced
        .iter()
        .all(|p| p["baseUrlUnknownReason"].as_str().is_some_and(|r| !r.is_empty())));
    assert_eq!(unplaced[0]["requiresExecutor"], true);
}

#[tokio::test]
async fn catalog_detail_resolves_legacy_family_and_alias_ids() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf())).await;
    let client = reqwest::Client::new();

    // Provider detail asks by the group id it shows; a legacy family
    // connection id must still find its free-catalog entry.
    for (asked, expected) in [
        ("openai-compatible-groq", "groq"),
        ("anthropic-compatible-cc-tokenrouter", "tokenrouter"),
        ("google", "gemini"),
    ] {
        let (status, body) = get(
            &client,
            &format!("{gw}/v1/free-catalog/providers/{asked}"),
            Some(MASTER),
        )
        .await;
        assert_eq!(status, 200, "{asked}: {body}");
        assert_eq!(body["provider"]["id"], expected, "{asked}");
    }

    // Unknown ids still 404 rather than resolving to a guess.
    let (status, _) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/openai-compatible-no-such"),
        Some(MASTER),
    )
    .await;
    assert_eq!(status, 404);
}
