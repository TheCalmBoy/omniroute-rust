//! Free-provider catalog onboarding (phase 2) over HTTP: preview is a
//! dry run, add creates connection + quota + combo, re-add is idempotent,
//! missing base URL / key are named rather than guessed, an all-auth
//! probe failure stores nothing, and a quota-write failure rolls the
//! connection back. The upstream is a local mock; the catalog entry comes
//! from a local override file, exactly how an operator would add one.

use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const MASTER: &str = "test-master-key";
const PROVIDER_KEY: &str = "sk-mock-provider-key-1234";

async fn spawn_gateway(state: Arc<AppState>) -> String {
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// Mock OpenAI-compatible upstream. Model behaviour by id:
/// `ok-model`/`second-model` answer, `quota-model` is 429, `bad-model`
/// is 404, anything else answers. A wrong/absent bearer key is 401 on
/// both routes, and the error body echoes the key back (a real upstream
/// misbehaviour the onboarding scrub must neutralise).
async fn spawn_upstream() -> (String, Arc<AtomicUsize>) {
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let authed = |headers: &HeaderMap| {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            == Some(concat!("Bearer ", "sk-mock-provider-key-1234"))
    };
    let app = axum::Router::new()
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| async move {
                if !authed(&headers) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(json!({"error": {"message": format!("bad key {PROVIDER_KEY}")}})),
                    );
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({"data": [
                        {"id": "ok-model"}, {"id": "second-model"},
                        {"id": "quota-model"}, {"id": "bad-model"},
                        {"id": "paid-extra-model"}
                    ]})),
                )
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    if !authed(&headers) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error": {"message": format!("bad key {PROVIDER_KEY}")}})),
                        );
                    }
                    let value: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
                    assert!(
                        value["max_tokens"].as_u64().unwrap_or(999) <= 16,
                        "probe budget exceeded: {value}"
                    );
                    match value["model"].as_str().unwrap_or("") {
                        "quota-model" => (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"error": {"message": "daily free quota spent"}})),
                        ),
                        "bad-model" => (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"error": {"message": "model not found"}})),
                        ),
                        model => (
                            StatusCode::OK,
                            axum::Json(json!({
                                "id": "chatcmpl-mock", "model": model,
                                "choices": [{"message": {"role": "assistant", "content": "ok"}}]
                            })),
                        ),
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/v1"), calls)
}

fn write_local_catalog(dir: &std::path::Path, upstream_base: &str) {
    let doc = json!({
        "schemaVersion": 1,
        "providers": [
            {
                "id": "mockfree",
                "name": "Mock Free",
                "category": "permanent",
                "categories": ["permanent"],
                "signupUrl": "https://mockfree.invalid/signup",
                "baseUrl": upstream_base,
                "authType": "api-key",
                "status": "active",
                "poolKeys": ["mockfree-pool"],
                "models": [
                    {"id": "ok-model", "category": "permanent", "status": "active",
                     "poolKey": "mockfree-pool",
                     "quotaHint": {"rpm": 20, "rpd": 50, "monthlyTokens": 1200000, "sharedPool": true}},
                    {"id": "second-model", "category": "permanent", "status": "active",
                     "poolKey": "mockfree-pool",
                     "quotaHint": {"rpm": 20, "rpd": 50, "monthlyTokens": 1200000, "sharedPool": true}},
                    {"id": "quota-model", "category": "permanent", "status": "active",
                     "quotaHint": {"rpm": 5}},
                    {"id": "bad-model", "category": "permanent", "status": "active"}
                ]
            },
            {
                "id": "nobasefree",
                "name": "No Base Free",
                "category": "permanent",
                "categories": ["permanent"],
                "authType": "api-key",
                "status": "active",
                "models": [
                    {"id": "ok-model", "category": "permanent", "status": "active"}
                ]
            },
            {
                "id": "anonfree",
                "name": "Anonymous Free",
                "category": "keyless",
                "categories": ["keyless"],
                "baseUrl": upstream_base,
                "authType": "api-key",
                "anonymousApiKey": "0000000000",
                "status": "active",
                "models": [
                    {"id": "ok-model", "category": "keyless", "status": "active"}
                ]
            },
            {
                "id": "keylessfree",
                "name": "Keyless Free",
                "category": "keyless",
                "categories": ["keyless"],
                "baseUrl": upstream_base,
                "authType": "none",
                "status": "active",
                "models": [
                    {"id": "ok-model", "category": "keyless", "status": "active"}
                ]
            }
        ]
    });
    std::fs::write(
        dir.join("free-catalog-local.json"),
        serde_json::to_string_pretty(&doc).unwrap(),
    )
    .unwrap();
}

fn test_state(data_dir: std::path::PathBuf) -> Arc<AppState> {
    let mut state = AppState::for_tests(Vec::new(), Some(data_dir));
    state.config.api_key = Some(MASTER.into());
    Arc::new(state)
}

async fn post(
    client: &reqwest::Client,
    url: &str,
    key: Option<&str>,
    body: Value,
) -> (u16, Value, String) {
    let mut req = client.post(url).json(&body);
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "unparsed": text }));
    (status, value, text)
}

async fn get(client: &reqwest::Client, url: &str) -> (u16, Value) {
    let resp = client.get(url).bearer_auth(MASTER).send().await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap())
}

fn add_body() -> Value {
    json!({
        "apiKey": PROVIDER_KEY,
        "allowInternal": true,
        "combo": {"create": true}
    })
}

#[tokio::test]
async fn preview_is_a_dry_run_and_add_is_idempotent() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let preview_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/preview");
    let add_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add");

    // Management gate.
    let (status, _, _) = post(&client, &preview_url, None, add_body()).await;
    assert_eq!(status, 401);

    // Preview: discovery + probes + plan, no writes, key nowhere.
    let (status, body, text) = post(&client, &preview_url, Some(MASTER), add_body()).await;
    assert_eq!(status, 200, "{body}");
    assert!(!text.contains(PROVIDER_KEY), "key leaked into preview");
    assert_eq!(body["dryRun"], true);
    assert_eq!(body["applied"], false);
    assert_eq!(body["baseUrlSource"], "catalog");
    assert_eq!(body["requiresBaseUrl"], false);
    assert_eq!(body["discovery"]["ok"], true);
    assert_eq!(body["discovery"]["extraModels"], json!(["paid-extra-model"]));
    let statuses: Vec<(&str, &str)> = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["id"].as_str().unwrap(), m["probe"]["status"].as_str().unwrap()))
        .collect();
    // The merge engine sorts catalog models by id.
    assert_eq!(
        statuses,
        [
            ("bad-model", "failed"),
            ("ok-model", "verified"),
            ("quota-model", "quota-blocked"),
            ("second-model", "verified"),
        ]
    );
    assert_eq!(body["probeBudget"]["probed"], 4);
    assert_eq!(body["quota"]["accountLimits"]["rpm"], 5);
    let pools = body["quota"]["pools"].as_array().unwrap();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0]["limits"]["rpm"], 20);
    assert_eq!(pools[0]["limits"]["tpMonth"], 1_200_000);
    assert_eq!(body["comboOffer"]["suggestedName"], "free-mockfree");
    assert_eq!(body["catalogProvider"]["connected"], false);
    assert!(
        state.provider_connections.all_unmasked().is_empty(),
        "preview must write nothing"
    );
    let planned_id = body["connection"]["id"].as_str().unwrap().to_string();

    // Add, reusing the preview's planned id.
    let mut add = add_body();
    add["connectionId"] = json!(planned_id);
    let (status, body, text) = post(&client, &add_url, Some(MASTER), add.clone()).await;
    assert_eq!(status, 201, "{body}");
    assert!(!text.contains(PROVIDER_KEY), "key leaked into add response");
    assert_eq!(body["applied"], true);
    assert_eq!(body["connection"]["created"], true);
    assert_eq!(body["connection"]["provider"], "mockfree");
    assert_eq!(body["catalogProvider"]["connected"], true);
    assert_eq!(body["combo"]["name"], "free-mockfree");
    assert_eq!(body["combo"]["created"], true);

    let conns = state.provider_connections.all_unmasked();
    assert_eq!(conns.len(), 1);
    let conn = &conns[0];
    assert_eq!(conn.id, planned_id);
    assert!(conn.model_list.contains(&"ok-model".to_string()));
    assert!(conn.model_list.contains(&"quota-model".to_string()));
    assert!(!conn.model_list.contains(&"bad-model".to_string()));
    assert!(conn.hidden_models.contains(&"bad-model".to_string()));
    assert!(conn.synced_models.contains(&"paid-extra-model".to_string()));
    assert!(state.registry.contains("mockfree"));

    // Quota landed live and on disk; combo targets pin the connection.
    let limits = state.quota.limits();
    assert_eq!(limits.accounts[&planned_id].rpm, Some(5));
    assert_eq!(limits.pools.len(), 1);
    assert_eq!(limits.pools[0].limits.tp_month, Some(1_200_000));
    assert_eq!(limits.pools[0].members[0].connection_id, planned_id);
    assert!(dir.path().join("quota-limits.json").exists());
    let combo = state.combos.get("free-mockfree").unwrap();
    assert_eq!(combo.targets.len(), 3, "failed model stays out of the combo");
    assert!(combo
        .targets
        .iter()
        .all(|t| t.connection_id.as_deref() == Some(planned_id.as_str())));

    // Catalog annotation reflects the add without a restart.
    let (status, body) = get(&client, &format!("{gw}/v1/free-catalog/providers/mockfree")).await;
    assert_eq!(status, 200);
    assert_eq!(body["provider"]["connected"], true);
    assert_eq!(body["provider"]["connectionIds"], json!([planned_id]));

    // Idempotent re-add: same id, same key — one connection, one pool,
    // combo targets unchanged.
    let (status, body, _) = post(&client, &add_url, Some(MASTER), add).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["connection"]["existing"], true);
    assert_eq!(body["connection"]["created"], false);
    assert_eq!(state.provider_connections.all_unmasked().len(), 1);
    assert_eq!(state.quota.limits().pools.len(), 1);
    assert_eq!(state.combos.get("free-mockfree").unwrap().targets.len(), 3);
}

#[tokio::test]
async fn missing_base_url_and_key_are_named_never_guessed() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();

    // No catalogued base URL, unknown to the registry: preview names the
    // gap, add refuses, operator override fixes it.
    let preview_url = format!("{gw}/v1/free-catalog/providers/nobasefree/onboarding/preview");
    let add_url = format!("{gw}/v1/free-catalog/providers/nobasefree/onboarding/add");
    let (status, body, _) = post(
        &client,
        &preview_url,
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["requiresBaseUrl"], true);
    assert_eq!(body["baseUrl"], Value::Null);
    assert_eq!(body["discovery"]["attempted"], false);

    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY}),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(state.provider_connections.all_unmasked().is_empty());

    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY, "baseUrl": upstream, "allowInternal": true}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["baseUrlSource"], "operator");
    assert_eq!(body["models"][0]["probe"]["status"], "verified");

    // Missing key: preview plans, add refuses.
    let (status, body, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/preview"),
        Some(MASTER),
        json!({"allowInternal": true}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["requiresApiKey"], true);
    let (status, _, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add"),
        Some(MASTER),
        json!({"allowInternal": true}),
    )
    .await;
    assert_eq!(status, 422);

    // Unknown catalog id is a 404, not a guess.
    let (status, _, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/nope/onboarding/add"),
        Some(MASTER),
        json!({}),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn all_auth_failure_stores_nothing_and_keyless_adds_without_a_key() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();

    let (status, body, text) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add"),
        Some(MASTER),
        json!({"apiKey": "sk-wrong-key-9999", "allowInternal": true}),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(!text.contains("sk-wrong-key-9999"));
    assert!(
        state.provider_connections.all_unmasked().is_empty(),
        "a rejected credential must not be stored"
    );

    // Keyless: no key, discovery/probe still run. The mock demands a key,
    // so probe/discovery are disabled here; the add itself must not
    // require one.
    let (status, body, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/keylessfree/onboarding/add"),
        Some(MASTER),
        json!({"allowInternal": true, "probe": false, "discover": false}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["requiresApiKey"], false);
    assert_eq!(state.provider_connections.all_unmasked().len(), 1);
}

#[tokio::test]
async fn quota_write_failure_rolls_back_the_connection() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    // A directory where the quota document belongs: the atomic rename
    // over it must fail, after the connection write already succeeded.
    std::fs::create_dir(dir.path().join("quota-limits.json")).unwrap();
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();

    let (status, body, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add"),
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY, "allowInternal": true, "combo": {"create": true}}),
    )
    .await;
    assert_eq!(status, 500, "{body}");
    assert!(
        state.provider_connections.all_unmasked().is_empty(),
        "connection must be rolled back"
    );
    assert!(!state.registry.contains("mockfree"));
    assert!(state.combos.get("free-mockfree").is_none());
    let (status, body) = get(&client, &format!("{gw}/v1/free-catalog/providers/mockfree")).await;
    assert_eq!(status, 200);
    assert_eq!(body["provider"]["connected"], false);
}

#[tokio::test]
async fn colliding_catalog_slug_falls_back_instead_of_400() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    // `cf` is cloudflare-ai's catalogue alias: a free-catalog provider
    // whose slug is `cf` cannot live under that id (it would never
    // route), and onboarding must not dead-end in apply_connection's
    // collision 400.
    let doc = json!({
        "schemaVersion": 1,
        "providers": [{
            "id": "cf",
            "name": "Colliding Free",
            "category": "permanent",
            "categories": ["permanent"],
            "baseUrl": upstream,
            "authType": "api-key",
            "status": "active",
            "models": [
                {"id": "ok-model", "category": "permanent", "status": "active"}
            ]
        }]
    });
    std::fs::write(
        dir.path().join("free-catalog-local.json"),
        serde_json::to_string_pretty(&doc).unwrap(),
    )
    .unwrap();
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let body = json!({
        "apiKey": PROVIDER_KEY, "allowInternal": true,
        "probe": false, "discover": false
    });

    let (status, preview, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/cf/onboarding/preview"),
        Some(MASTER),
        body.clone(),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["connection"]["provider"], "cf-free", "{preview}");
    assert!(
        preview["warnings"].as_array().unwrap().iter().any(|w| {
            w.as_str().unwrap_or_default().contains("collide")
        }),
        "fallback is named, not silent: {preview}"
    );

    let (status, added, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/cf/onboarding/add"),
        Some(MASTER),
        body,
    )
    .await;
    assert_eq!(status, 201, "{added}");
    assert_eq!(added["connection"]["provider"], "cf-free");
    let conns = state.provider_connections.all_unmasked();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].provider, "cf-free");
    assert_eq!(conns[0].custom_kind.as_deref(), Some("openai"));

    // Detail lookup by the fallback slug (what the provider group
    // shows) resolves back to the catalog entry via the base host,
    // and by the legacy family spelling via the stripped slug.
    for asked in ["cf-free", "openai-compatible-cf"] {
        let (status, detail) = get(
            &client,
            &format!("{gw}/v1/free-catalog/providers/{asked}"),
        )
        .await;
        assert_eq!(status, 200, "{asked}: {detail}");
        assert_eq!(detail["provider"]["id"], "cf", "{asked}");
    }
}

#[tokio::test]
async fn executor_only_and_anonymous_key_states_are_distinct() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();

    // Executor-only (t3-web, cookie auth in the baseline): preview
    // renders the requiresExecutor state instead of demanding a base
    // URL, and add refuses with the executor reason.
    let preview_url = format!("{gw}/v1/free-catalog/providers/t3-web/onboarding/preview");
    let add_url = format!("{gw}/v1/free-catalog/providers/t3-web/onboarding/add");
    let (status, body, _) = post(&client, &preview_url, Some(MASTER), json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["requiresExecutor"], true);
    assert_eq!(body["requiresBaseUrl"], false);
    assert_eq!(body["baseUrl"], Value::Null);
    let (status, body, _) = post(&client, &add_url, Some(MASTER), json!({})).await;
    assert_eq!(status, 422, "{body}");
    assert!(
        body["error"]["message"].as_str().unwrap().contains("executor-only"),
        "{body}"
    );
    assert!(state.provider_connections.all_unmasked().is_empty());

    // Documented anonymous key: no operator key needed even though
    // the catalog authType still says api-key; the stored connection
    // carries the anonymous credential.
    let preview_url = format!("{gw}/v1/free-catalog/providers/anonfree/onboarding/preview");
    let add_url = format!("{gw}/v1/free-catalog/providers/anonfree/onboarding/add");
    // probe:false — the mock upstream only accepts PROVIDER_KEY; this
    // test is about key wiring, not probe verdicts.
    let body = json!({"allowInternal": true, "probe": false, "discover": false});
    let (status, preview, _) = post(&client, &preview_url, Some(MASTER), body.clone()).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["requiresApiKey"], false);
    assert_eq!(preview["requiresExecutor"], false);
    let (status, added, _) = post(&client, &add_url, Some(MASTER), body).await;
    assert_eq!(status, 201, "{added}");
    let conns = state.provider_connections.all_unmasked();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0].api_key.as_deref(), Some("0000000000"));
}
