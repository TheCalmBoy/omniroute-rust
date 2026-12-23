//! TS-parity small items: strategy-name validation, advertised endpoint
//! routing, resilience surface, model capability overrides.

use omniroute_rust::errors::FailureKind;
use omniroute_rust::registry::AuthType;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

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

#[tokio::test]
async fn ts_parity_small_items() {
    let mut state = AppState::for_tests(Vec::new(), None);
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    state
        .circuits
        .record_failure("alpha", FailureKind::Auth, false, AuthType::ApiKey);
    state
        .circuits
        .record_model_failure("alpha", "m1", FailureKind::Server, false);
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // --- strategy write validation: unknown/legacy 400, canonical accepted ---
    let r = mgmt(client.post(format!("{gw}/v1/combos/managed")))
        .json(&json!({"name": "bad-strategy", "strategy": "bogus",
                      "providers": ["alpha/m"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown strategy must be rejected on write");
    let body: Value = r.json().await.unwrap();
    assert!(
        body.to_string().contains("unknown strategy"),
        "{body}"
    );
    let r = mgmt(client.post(format!("{gw}/v1/combos/managed")))
        .json(&json!({"name": "cachey", "strategy": "smart",
                      "providers": ["alpha/m"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "canonical smart must be accepted");

    // --- duplicate combo name: the caller's conflict, 409 not 500 ---
    let r = mgmt(client.post(format!("{gw}/v1/combos/managed")))
        .json(&json!({"name": "cachey", "providers": ["beta/m"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "duplicate combo name must be a conflict");
    let body: Value = r.json().await.unwrap();
    assert!(body.to_string().contains("already exists"), "{body}");

    // --- advertised endpoints are routed (400 without a provider, not 404) ---
    for path in ["/v1/search", "/v1/music/generations", "/v1/videos/generations"] {
        let r = mgmt(client.post(format!("{gw}{path}")))
            .json(&json!({"query": "hello"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{path} must route to the passthrough handler");
    }
    let e: Value = mgmt(client.get(format!("{gw}/v1/endpoints")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paths: Vec<&str> = e["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["path"].as_str())
        .collect();
    for path in ["/v1/search", "/v1/music/generations", "/v1/videos/generations"] {
        assert!(paths.contains(&path), "{path} advertised: {paths:?}");
    }

    // --- resilience surface: mgmt-gated read + reset ---
    let r = client
        .get(format!("{gw}/v1/resilience/cooldowns"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "cooldowns unauthenticated");
    let v: Value = mgmt(client.get(format!("{gw}/v1/resilience/cooldowns")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        v["cooldowns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["provider"] == "alpha" && r["cooldownRemainingMs"].as_i64().unwrap() > 0),
        "{v}"
    );
    let v: Value = mgmt(client.get(format!("{gw}/v1/resilience/model-cooldowns")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        v["modelCooldowns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["provider"] == "alpha" && r["model"] == "m1"),
        "{v}"
    );
    let r = client
        .post(format!("{gw}/v1/resilience/reset"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "reset unauthenticated");
    let v: Value = mgmt(client.post(format!("{gw}/v1/resilience/reset")))
        .json(&json!({"provider": "alpha"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["ok"], true);
    assert!(v["cleared"].as_u64().unwrap() >= 2, "{v}");
    let v: Value = mgmt(client.get(format!("{gw}/v1/resilience/cooldowns")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["cooldowns"].as_array().unwrap().is_empty(), "{v}");

    // --- capability overrides CRUD + effect on resolution ---
    let before = state.capabilities_for_model("alpha", "mystery-model");
    let r = client
        .post(format!("{gw}/v1/model-capability-overrides"))
        .json(&json!({"provider": "alpha", "model": "mystery-model",
                      "contextWindow": 999_000}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "override write unauthenticated");
    let r = mgmt(client.post(format!("{gw}/v1/model-capability-overrides")))
        .json(&json!({"provider": "alpha", "model": "mystery-model",
                      "contextWindow": 999_000, "supportsVision": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let after = state.capabilities_for_model("alpha", "mystery-model");
    assert_eq!(after.context_window, 999_000);
    assert!(after.supports_vision);
    assert_ne!(before.context_window, 999_000);
    let v: Value = mgmt(client.get(format!("{gw}/v1/model-capability-overrides")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["overrides"].as_array().unwrap().len(), 1, "{v}");
    let r = mgmt(client.delete(format!("{gw}/v1/model-capability-overrides")))
        .json(&json!({"provider": "alpha", "model": "mystery-model"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        state.capabilities_for_model("alpha", "mystery-model").context_window,
        before.context_window,
        "deleting the override restores inferred capabilities"
    );
}

#[tokio::test]
async fn combo_patch_applies_fields_and_unknown_targets_warn() {
    let mut state = AppState::for_tests(Vec::new(), None);
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // Unknown target provider: stored (pre-provisioning is legit)
    // but the 201 must warn instead of reading as "this works".
    let r = mgmt(client.post(format!("{gw}/v1/combos/managed")))
        .json(&json!({"name": "chain", "strategy": "priority",
                      "targets": [{"target": "openai/gpt-x", "enabled": true},
                                  {"target": "no-such-provider-xyz/model", "enabled": true}]}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);
    let body: Value = r.json().await.unwrap();
    let warnings = body["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 1, "{body}");
    assert!(warnings[0].as_str().unwrap().contains("no-such-provider-xyz"), "{body}");
    let id = body["combo"]["id"].as_str().unwrap().to_string();

    // Re-POST under the same name without the id stays a 409
    // conflict (create never silently overwrites another combo).
    let r = mgmt(client.post(format!("{gw}/v1/combos/managed")))
        .json(&json!({"name": "chain", "providers": ["openai/gpt-x"]}))
        .send().await.unwrap();
    assert_eq!(r.status(), 409);

    // PATCH reorder actually reorders (was a silent 200 no-op).
    let r = mgmt(client.patch(format!("{gw}/v1/combos/managed/{id}")))
        .json(&json!({"targets": [{"target": "no-such-provider-xyz/model", "enabled": true},
                                  {"target": "openai/gpt-x", "enabled": true}]}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["combo"]["targets"][0]["target"], "no-such-provider-xyz/model", "{body}");
    assert_eq!(state.combos.get(&id).unwrap().targets[0].target, "no-such-provider-xyz/model");

    // PATCH rename + toggle in one call.
    let r = mgmt(client.patch(format!("{gw}/v1/combos/managed/{id}")))
        .json(&json!({"name": "chain-renamed", "enabled": false}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let stored = state.combos.get(&id).unwrap();
    assert_eq!(stored.name, "chain-renamed");
    assert!(!stored.enabled);

    // PATCH failures are loud: unknown field, empty patch, wrong
    // type, and a nonexistent id (with or without `enabled`).
    for (path, payload, want) in [
        (format!("{gw}/v1/combos/managed/{id}"), json!({"concurrency": 2}), 400),
        (format!("{gw}/v1/combos/managed/{id}"), json!({}), 400),
        (format!("{gw}/v1/combos/managed/{id}"), json!({"enabled": "false"}), 400),
        (format!("{gw}/v1/combos/managed/nope"), json!({"enabled": true}), 404),
        (format!("{gw}/v1/combos/managed/nope"), json!({"name": "x"}), 404),
    ] {
        let r = mgmt(client.patch(path)).json(&payload).send().await.unwrap();
        assert_eq!(r.status(), want, "{payload}");
    }
}
