//! Passthrough/search accounting: quota admission, request log/history,
//! native model rewrite, and credential/proxy/base pairing on one
//! connection. Local mock upstream, no real keys.

use omniroute_rust::router::quota::{LimitSet, QuotaLimits};
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    authorization: Option<String>,
    body: Value,
}

type SeenLog = Arc<Mutex<Vec<Seen>>>;

async fn spawn_mock() -> (String, SeenLog) {
    use axum::extract::State;
    use axum::response::IntoResponse;
    use axum::routing::any;

    async fn handler(
        State(seen): State<SeenLog>,
        req: axum::http::Request<axum::body::Body>,
    ) -> axum::response::Response {
        let path = req.uri().path().to_string();
        let authorization = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(req.into_body(), 1_000_000)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        seen.lock().unwrap().push(Seen {
            path: path.clone(),
            authorization,
            body,
        });
        let payload = if path.ends_with("/embeddings") {
            json!({"data": [{"embedding": [0.1]}], "usage": {"prompt_tokens": 7, "total_tokens": 7}})
        } else if path.ends_with("/search") {
            json!({"results": [{"title": "hit", "url": "https://example.test/a", "content": "snippet", "score": 0.5}]})
        } else {
            json!({"ok": true})
        };
        axum::Json(payload).into_response()
    }

    let seen: SeenLog = Arc::new(Mutex::new(Vec::new()));
    let app = axum::Router::new()
        .route("/{*path}", any(handler))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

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

#[tokio::test]
async fn passthrough_and_search_are_quota_charged_logged_and_paired() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    // Two requests/minute for the passthrough provider, one for search.
    let mut defaults = HashMap::new();
    defaults.insert(
        "openai-compatible-mock".to_string(),
        LimitSet { rpm: Some(2), ..Default::default() },
    );
    defaults.insert(
        "tavily".to_string(),
        LimitSet { rpm: Some(1), ..Default::default() },
    );
    state.quota.set_limits(QuotaLimits {
        provider_defaults: defaults,
        ..Default::default()
    });
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let auth = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // Two connections for one provider: pairing must keep the first
    // credentialled connection's key with its own base (not the overlay's
    // last-written key on the first connection's exit).
    for (base, key) in [(format!("{mock}/first"), "key-first"), (format!("{mock}/second"), "key-second")] {
        let r = auth(client.post(format!("{gw}/v1/provider-connections")))
            .json(&json!({"provider": "openai-compatible-mock", "baseUrl": base, "apiKey": key}))
            .send().await.unwrap();
        assert_eq!(r.status(), 201);
    }
    let r = auth(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({"provider": "tavily", "baseUrl": format!("{mock}/tavily"), "apiKey": "k-tavily"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);

    // Embeddings: routing id in, native id upstream, paired key+base.
    for _ in 0..2 {
        let r = auth(client.post(format!("{gw}/v1/embeddings")))
            .json(&json!({"model": "openai-compatible-mock/emb-1", "input": "hello"}))
            .send().await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
    }
    {
        let hits = seen.lock().unwrap().clone();
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.path == "/first/embeddings"), "{hits:?}");
        assert!(hits.iter().all(|h| h.authorization.as_deref() == Some("Bearer key-first")), "{hits:?}");
        assert!(hits.iter().all(|h| h.body["model"] == "emb-1"), "{hits:?}");
    }
    // Third request exceeds rpm=2: refused locally, never dispatched.
    let r = auth(client.post(format!("{gw}/v1/embeddings")))
        .json(&json!({"model": "openai-compatible-mock/emb-1", "input": "hello"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 429);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["code"], "quota_exhausted");
    assert_eq!(seen.lock().unwrap().len(), 2, "quota-denied request dispatched");

    // Search: charged and logged the same way.
    let r = auth(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "search/auto", "query": "rust gateway"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.text().await.unwrap();
    let r = auth(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "search/auto", "query": "rust gateway"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 429, "search bypassed quota");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["code"], "quota_exhausted");

    // History/stats rows exist for both surfaces, with reported usage.
    let rows = state.request_log_snapshot(20);
    let emb: Vec<_> = rows.iter().filter(|r| r.endpoint == "/v1/embeddings").collect();
    assert_eq!(emb.len(), 3, "2 served + 1 quota-denied embeddings rows: {rows:?}");
    assert!(emb.iter().any(|r| r.status == 200 && r.prompt_tokens == 7));
    assert!(emb.iter().any(|r| r.status == 429));
    let search: Vec<_> = rows.iter().filter(|r| r.endpoint == "/v1/search").collect();
    assert_eq!(search.len(), 2, "served + quota-denied search rows");
    assert!(search.iter().any(|r| r.status == 200 && r.routed_model.as_deref() == Some("tavily/search")));

    // count_tokens: array system + tool definitions count too.
    let small = auth(client.post(format!("{gw}/v1/messages/count_tokens")))
        .json(&json!({"model": "x/y", "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap().json::<Value>().await.unwrap();
    let big = auth(client.post(format!("{gw}/v1/messages/count_tokens")))
        .json(&json!({
            "model": "x/y",
            "system": [{"type": "text", "text": "s".repeat(400)}],
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"name": "t", "description": "d".repeat(400), "input_schema": {"type": "object"}}]
        }))
        .send().await.unwrap().json::<Value>().await.unwrap();
    assert!(
        big["input_tokens"].as_i64().unwrap() > small["input_tokens"].as_i64().unwrap() + 150,
        "array system/tools undercounted: {small} vs {big}"
    );
}
