//! Free-provider catalog sync over HTTP (phase 3): opt-in gate,
//! preview-before-apply against a local mock mnfst server (fixtures,
//! no live fetch), local-override preservation, and offline-safe
//! failure keeping the last good overlay.

use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Mock mnfst host serving the committed fixtures; `fail` flips
/// data.json to a 500 to prove offline-safe behaviour.
async fn spawn_mnfst(fail: Arc<AtomicBool>) -> String {
    let app = axum::Router::new()
        .route(
            "/data.json",
            axum::routing::get(move || {
                let fail = fail.clone();
                async move {
                    if fail.load(Ordering::SeqCst) {
                        (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response()
                    } else {
                        axum::response::Response::new(axum::body::Body::from(
                            include_str!("fixtures/mnfst-data.json"),
                        ))
                    }
                }
            }),
        )
        .route(
            "/sources.json",
            axum::routing::get(|| async { include_str!("fixtures/mnfst-sources.json") }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}/data.json")
}

use axum::response::IntoResponse;

fn test_state(data_dir: std::path::PathBuf, sync_url: String) -> Arc<AppState> {
    let mut state = AppState::for_tests(Vec::new(), Some(data_dir));
    state.config.api_key = Some(MASTER.into());
    state.config.free_catalog_sync_url = sync_url;
    Arc::new(state)
}

async fn call(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = match method {
        "POST" => client.post(url),
        _ => client.get(url),
    };
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or_else(|_| json!({"unparsed": text})))
}

#[tokio::test]
async fn sync_is_opt_in_preview_then_apply_and_local_wins() {
    let dir = tempfile::tempdir().unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let mnfst_url = spawn_mnfst(fail.clone()).await;
    // Operator local overrides + tombstone, present before any sync.
    let local_text = r#"{"tombstones":["llm7"],"providers":[{"id":"groq","description":"operator note"}]}"#;
    std::fs::write(dir.path().join("free-catalog-local.json"), local_text).unwrap();
    let gw = spawn(test_state(dir.path().to_path_buf(), mnfst_url)).await;
    let client = reqwest::Client::new();
    let sync = format!("{gw}/v1/free-catalog/sync");

    // Management gate.
    let (status, _) = call(&client, "GET", &sync, None, None).await;
    assert_eq!(status, 401);

    // Default off: status says so, preview refuses, meta agrees.
    let (status, body) = call(&client, "GET", &sync, Some(MASTER), None).await;
    assert_eq!(status, 200);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["source"]["license"], "CC0-1.0");
    assert_eq!(body["pending"], Value::Null);
    let (status, _) = call(&client, "POST", &format!("{sync}/preview"), Some(MASTER), None).await;
    assert_eq!(status, 409, "preview before opt-in must refuse");
    let (_, body) = call(&client, "GET", &format!("{gw}/v1/free-catalog/meta"), Some(MASTER), None).await;
    assert_eq!(body["meta"]["syncEnabled"], false);

    // Opt in, preview: diff staged, nothing applied yet.
    let (status, body) = call(
        &client, "POST", &format!("{sync}/settings"), Some(MASTER),
        Some(json!({"enabled": true})),
    ).await;
    assert_eq!(status, 200);
    assert_eq!(body["enabled"], true);

    let (status, body) = call(&client, "POST", &format!("{sync}/preview"), Some(MASTER), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["applied"], false);
    assert_eq!(body["generatedAt"], "2026-12-19");
    let preview_id = body["previewId"].as_str().unwrap().to_string();
    let counts = &body["diff"]["counts"];
    assert!(counts["providersAdded"].as_u64().unwrap() >= 1, "{counts}"); // newco-ai
    assert!(counts["maskedByLocal"].as_u64().unwrap() >= 1, "{counts}"); // llm7 tombstone
    assert!(
        body["diff"]["providersAdded"].as_array().unwrap()
            .iter().any(|p| p["providerId"] == "newco-ai"),
        "{body}"
    );
    assert!(!dir.path().join("free-catalog-overlay.json").exists(), "preview must not apply");

    // Wrong id refused; right id applies exactly the preview.
    let (status, _) = call(
        &client, "POST", &format!("{sync}/apply"), Some(MASTER),
        Some(json!({"previewId": "stale"})),
    ).await;
    assert_eq!(status, 409);
    let (status, body) = call(
        &client, "POST", &format!("{sync}/apply"), Some(MASTER),
        Some(json!({"previewId": preview_id})),
    ).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["applied"], true);
    assert!(dir.path().join("free-catalog-overlay.json").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("free-catalog-local.json")).unwrap(),
        local_text,
        "local overrides byte-identical after sync"
    );

    // Merged catalog: synced provider visible with provenance, local
    // tombstone still hides llm7, local description wins.
    let (status, body) = call(
        &client, "GET", &format!("{gw}/v1/free-catalog/providers/newco-ai"), Some(MASTER), None,
    ).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["provider"]["provenance"], "synced");
    assert_eq!(body["meta"]["syncEnabled"], true);
    assert_eq!(body["meta"]["hasOverlay"], true);
    let (status, _) = call(
        &client, "GET", &format!("{gw}/v1/free-catalog/providers/llm7"), Some(MASTER), None,
    ).await;
    assert_eq!(status, 404, "local tombstone must survive sync");
    let (_, body) = call(
        &client, "GET", &format!("{gw}/v1/free-catalog/providers/groq"), Some(MASTER), None,
    ).await;
    assert_eq!(body["provider"]["description"], "operator note");

    // Offline-safe: upstream 500 -> 502, overlay untouched, error recorded.
    let overlay_before = std::fs::read_to_string(dir.path().join("free-catalog-overlay.json")).unwrap();
    fail.store(true, Ordering::SeqCst);
    let (status, _) = call(&client, "POST", &format!("{sync}/preview"), Some(MASTER), None).await;
    assert_eq!(status, 502);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("free-catalog-overlay.json")).unwrap(),
        overlay_before,
        "failed fetch must keep the last good overlay"
    );
    let (_, body) = call(&client, "GET", &sync, Some(MASTER), None).await;
    assert!(body["lastError"].as_str().unwrap().contains("500"), "{body}");
    assert_eq!(body["hasOverlay"], true);

    // Opt out: preview refuses again.
    let (status, _) = call(
        &client, "POST", &format!("{sync}/settings"), Some(MASTER),
        Some(json!({"enabled": false})),
    ).await;
    assert_eq!(status, 200);
    let (status, _) = call(&client, "POST", &format!("{sync}/preview"), Some(MASTER), None).await;
    assert_eq!(status, 409);
}
