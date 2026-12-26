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
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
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
    let seen_models = calls.clone();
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
                seen_models.fetch_add(1, Ordering::SeqCst);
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
    let (upstream, calls) = spawn_upstream().await;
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

    // Preview: plan only. No discovery, no probes, no writes, no
    // network at all — the key is never sent anywhere.
    let (status, body, text) = post(&client, &preview_url, Some(MASTER), add_body()).await;
    assert_eq!(status, 200, "{body}");
    assert!(!text.contains(PROVIDER_KEY), "key leaked into preview");
    assert_eq!(body["dryRun"], true);
    assert_eq!(body["applied"], false);
    assert_eq!(body["baseUrlSource"], "catalog");
    assert_eq!(body["requiresBaseUrl"], false);
    assert_eq!(body["discovery"]["attempted"], false);
    assert_eq!(body["discovery"]["extraModels"], json!([]));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "preview must not probe");
    let statuses: Vec<(&str, &str)> = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["id"].as_str().unwrap(), m["probe"]["status"].as_str().unwrap()))
        .collect();
    // The merge engine sorts catalog models by id; nothing is probed,
    // so nothing is routable or stored yet.
    assert_eq!(
        statuses,
        [
            ("bad-model", "unprobed"),
            ("ok-model", "unprobed"),
            ("quota-model", "unprobed"),
            ("second-model", "unprobed"),
        ]
    );
    assert!(body["models"].as_array().unwrap().iter().all(|m| {
        m["routable"] == false && m["stored"] == false
    }));
    assert_eq!(body["connection"]["models"], json!([]));
    assert_eq!(body["connection"]["routableModels"], json!([]));
    assert_eq!(body["comboOffer"]["targets"], json!([]));
    assert_eq!(body["probeBudget"]["probed"], 0);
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
    // Explicit probe:false force stores the model unverified: on the
    // roster, but not routable and in no combo.
    assert_eq!(body["connection"]["models"], json!(["ok-model"]));
    assert_eq!(body["connection"]["routableModels"], json!([]));
    assert_eq!(body["models"][0]["routable"], false);
    assert_eq!(body["models"][0]["stored"], true);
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

    // Stored provenance recognises the fallback connection as cf's:
    // connected state shows it, and a re-add updates it instead of
    // minting cf-free-2.
    let (status, detail) = get(
        &client,
        &format!("{gw}/v1/free-catalog/providers/cf"),
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["provider"]["connected"], true, "{detail}");
    let first_id = conns[0].id.clone();
    assert_eq!(detail["provider"]["connectionIds"], json!([first_id]));
    let (status, readded, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/cf/onboarding/add"),
        Some(MASTER),
        json!({
            "apiKey": PROVIDER_KEY, "allowInternal": true,
            "probe": false, "discover": false
        }),
    )
    .await;
    assert_eq!(status, 201, "{readded}");
    assert_eq!(readded["connection"]["id"], first_id);
    assert_eq!(readded["connection"]["existing"], true);
    assert_eq!(state.provider_connections.all_unmasked().len(), 1);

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

#[tokio::test]
async fn wrong_typed_flags_are_400_and_hint_connections_are_never_overwritten() {
    let (upstream, calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    // An unrelated connection that resembles mockfree by suffix AND
    // host AND carries the same key: the old matching adopted it as
    // the write target and overwrote name/base/models/hidden.
    state
        .provider_connections
        .upsert(omniroute_rust::server::providers_admin::ProviderConnection {
            free_lane_account: false,
            id: "unrelated".into(),
            provider: "evil-mockfree".into(),
            name: "Unrelated".into(),
            api_key: Some(PROVIDER_KEY.into()),
            base_url: Some(upstream.clone()),
            model_list: vec!["keep-me".into()],
            hidden_models: vec!["keep-hidden".into()],
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let add_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add");
    let preview_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/preview");

    // Wrong-typed flags are a 400, never a default: "true" dryRun
    // must not write, "false" probe must not probe.
    for (url, body) in [
        (&add_url, json!({"apiKey": PROVIDER_KEY, "dryRun": "true"})),
        (&add_url, json!({"apiKey": PROVIDER_KEY, "probe": "false"})),
        (&preview_url, json!({"apiKey": PROVIDER_KEY, "probe": "false"})),
    ] {
        let (status, body, _) = post(&client, url, Some(MASTER), body).await;
        assert_eq!(status, 400, "{body}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no probe may have run");
    assert_eq!(state.provider_connections.all_unmasked().len(), 1);

    // The catalog view names the resemblance as a hint, not connected.
    let (status, detail) = get(&client, &format!("{gw}/v1/free-catalog/providers/mockfree")).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["provider"]["connected"], false, "{detail}");
    assert_eq!(detail["provider"]["connectionIds"], json!([]));
    assert_eq!(detail["provider"]["possibleConnectionIds"], json!(["unrelated"]));

    // Same-key add creates its own connection; the hint is untouched.
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY, "allowInternal": true}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["connection"]["provider"], "mockfree");
    assert_ne!(body["connection"]["id"], "unrelated");
    let conns = state.provider_connections.all_unmasked();
    assert_eq!(conns.len(), 2);
    let unrelated = conns.iter().find(|c| c.id == "unrelated").unwrap();
    assert_eq!(unrelated.name, "Unrelated");
    assert_eq!(unrelated.provider, "evil-mockfree");
    assert_eq!(unrelated.model_list, ["keep-me"]);
    assert_eq!(unrelated.hidden_models, ["keep-hidden"]);

    // Explicitly naming the hint connection is still refused.
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({"apiKey": PROVIDER_KEY, "allowInternal": true, "connectionId": "unrelated"}),
    )
    .await;
    assert_eq!(status, 409, "{body}");
}

#[tokio::test]
async fn keyless_add_never_adopts_a_hint_connection() {
    let (upstream, _calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    // Keyless providers used to adopt the first matching connection;
    // a suffix/host hint must not become that target.
    state
        .provider_connections
        .upsert(omniroute_rust::server::providers_admin::ProviderConnection {
            free_lane_account: false,
            id: "unrelated".into(),
            provider: "evil-keylessfree".into(),
            name: "Unrelated".into(),
            base_url: Some(upstream.clone()),
            model_list: vec!["keep-me".into()],
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let (status, body, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/keylessfree/onboarding/add"),
        Some(MASTER),
        json!({"allowInternal": true, "probe": false, "discover": false}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_ne!(body["connection"]["id"], "unrelated");
    let conns = state.provider_connections.all_unmasked();
    assert_eq!(conns.len(), 2);
    let unrelated = conns.iter().find(|c| c.id == "unrelated").unwrap();
    assert_eq!(unrelated.name, "Unrelated");
    assert_eq!(unrelated.model_list, ["keep-me"]);
}

#[tokio::test]
async fn admin_key_cannot_reonboard_over_internal_owned_connection() {
    let (upstream, calls) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream);
    let state = test_state(dir.path().to_path_buf());
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let add_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add");

    let (status, body, _) = post(&client, &add_url, Some(MASTER), add_body()).await;
    assert_eq!(status, 201, "{body}");
    let before = state.provider_connections.all_unmasked();
    assert_eq!(before.len(), 1);
    let calls_before = calls.load(Ordering::SeqCst);

    let admin = state
        .api_keys
        .try_create(
            "automation", "admin", None, vec![], vec![], false, false, false, None, None,
            false, None,
        )
        .unwrap();
    // Literal public IP: the fixture means "public base URL", and a
    // hostname would make that depend on the runner's DNS resolving
    // it to a public address (fake-IP DNS answers 198.18.0.0/15,
    // which the resolved-base guard classifies internal).
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(&admin.key),
        json!({
            "apiKey": PROVIDER_KEY,
            "baseUrl": "https://93.184.216.34/v1",
            "probe": false,
            "discover": false
        }),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(calls.load(Ordering::SeqCst), calls_before);
    let after = state.provider_connections.all_unmasked();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before[0].id);
    assert_eq!(after[0].base_url, before[0].base_url);
    assert_eq!(after[0].allow_internal, before[0].allow_internal);
}

// Leg 5 (A1 stage-0 corpus): onboarding retarget of an owned
// credentialed public row. A loopback attacker base is already
// admin-gated at base (internal onboarding), so the behavioral
// red is a public attacker base with probing disabled; the
// operator/master positives retarget to the counting upstream
// and prove the counter moves only for them.
#[tokio::test]
async fn admin_key_cannot_retarget_owned_public_connection_via_onboarding() {
    let (upstream_a, calls_a) = spawn_upstream().await;
    let (upstream_b, calls_b) = spawn_upstream().await;
    let dir = tempfile::tempdir().unwrap();
    write_local_catalog(dir.path(), &upstream_a);
    let state = test_state(dir.path().to_path_buf());
    // Owned credentialed public row for the catalog provider.
    state
        .provider_connections
        .upsert(
            omniroute_rust::server::providers_admin::ProviderConnection {
                id: "c-owned".into(),
                provider: "mockfree".into(),
                name: "owned".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                api_key: Some(PROVIDER_KEY.into()),
                enabled: true,
                model_list: vec!["ok-model".into()],
                ..Default::default()
            },
        )
        .unwrap();
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let add_url = format!("{gw}/v1/free-catalog/providers/mockfree/onboarding/add");
    let admin = state
        .api_keys
        .try_create(
            "automation",
            "admin",
            None,
            vec![],
            vec![],
            false,
            false,
            false,
            None,
            None,
            false,
            None,
        )
        .unwrap();

    // R9 separate validation cell: placeholder baseUrl is 400
    // for every principal incl. master, row unchanged. This is
    // validation, never authz evidence.
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({
            "connectionId": "c-owned",
            "baseUrl": "https://attacker.example.org/v1",
            "probe": false,
            "discover": false
        }),
    )
    .await;
    assert_eq!(status, 400, "master placeholder onboarding: {body}");
    assert_eq!(
        state
            .provider_connections
            .get("c-owned")
            .unwrap()
            .base_url
            .as_deref(),
        Some("https://api.openai.test/v1")
    );

    // Admin fresh onboarding of its own new (keyless) provider.
    let (status, body, _) = post(
        &client,
        &format!("{gw}/v1/free-catalog/providers/keylessfree/onboarding/add"),
        Some(&admin.key),
        json!({"allowInternal": true, "probe": false, "discover": false}),
    )
    .await;
    assert_eq!(status, 201, "admin fresh onboarding: {body}");

    // Operator retarget to upstream B applies and dials B.
    let token = state.auth.login("CHANGEME").unwrap();
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(&token),
        json!({
            "connectionId": "c-owned",
            "apiKey": PROVIDER_KEY,
            "baseUrl": upstream_b,
            "allowInternal": true
        }),
    )
    .await;
    assert_eq!(status, 201, "operator onboarding retarget: {body}");
    assert!(
        calls_b.load(Ordering::SeqCst) > 0,
        "operator probe dialed B"
    );
    assert_eq!(
        state.provider_connections.get("c-owned").unwrap().base_url,
        Some(upstream_b.clone())
    );

    // Master unchanged re-add and retarget back to A apply.
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(MASTER),
        json!({
            "connectionId": "c-owned",
            "apiKey": PROVIDER_KEY,
            "baseUrl": upstream_a,
            "allowInternal": true
        }),
    )
    .await;
    assert_eq!(status, 201, "master onboarding retarget: {body}");
    assert!(calls_a.load(Ordering::SeqCst) > 0, "master probe dialed A");
    assert_eq!(
        state.provider_connections.get("c-owned").unwrap().base_url,
        Some(upstream_a.clone())
    );
    // Re-seed the owned row and counters so the admin leg below
    // asserts against the original state (leg-reorder).
    state
        .provider_connections
        .upsert(
            omniroute_rust::server::providers_admin::ProviderConnection {
                id: "c-owned".into(),
                provider: "mockfree".into(),
                name: "owned".into(),
                base_url: Some("https://api.openai.test/v1".into()),
                api_key: Some(PROVIDER_KEY.into()),
                enabled: true,
                model_list: vec!["ok-model".into()],
                ..Default::default()
            },
        )
        .unwrap();
    calls_a.store(0, Ordering::SeqCst);
    calls_b.store(0, Ordering::SeqCst);

    // Admin retarget to a public attacker base, no key supplied
    // (the stored key would be reused).
    let (status, body, _) = post(
        &client,
        &add_url,
        Some(&admin.key),
        json!({
            "connectionId": "c-owned",
            "baseUrl": "https://attacker.test/v1",
            "probe": false,
            "discover": false
        }),
    )
    .await;
    assert_eq!(status, 403, "admin onboarding retarget: {body}");
    let row = state.provider_connections.get("c-owned").unwrap();
    assert_eq!(row.base_url.as_deref(), Some("https://api.openai.test/v1"));
    assert_eq!(row.api_key.as_deref(), Some(PROVIDER_KEY));
    assert_eq!(calls_a.load(Ordering::SeqCst), 0, "no dial to A");
    assert_eq!(calls_b.load(Ordering::SeqCst), 0, "no dial to B");
}
