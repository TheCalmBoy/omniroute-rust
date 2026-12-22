//! Swarm regression: concurrent quota/connection writes must not lose
//! each other, absent-value log facet buckets must filter, and MCP
//! batches are bounded.

use omniroute_rust::state::{AppState, RequestLogEntry};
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

fn test_state(dir: &std::path::Path) -> Arc<AppState> {
    let mut state = AppState::for_tests(vec![], Some(dir.to_path_buf()));
    state.config.api_key = Some(MASTER.into());
    Arc::new(state)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pool_and_connection_writes_all_survive() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let gw = spawn(state).await;
    let client = reqwest::Client::new();

    // Connections first, with explicit ids: pool members must name a
    // known connection_id (unknown members are a 400, never a no-op cap).
    let mut tasks = Vec::new();
    for i in 0..24 {
        let (c, gw) = (client.clone(), gw.clone());
        tasks.push(tokio::spawn(async move {
            let r = c
                .post(format!("{gw}/v1/provider-connections"))
                .bearer_auth(MASTER)
                .json(&json!({
                    "id": format!("conn-{i}"),
                    "provider": "openai-compatible-swarm",
                    "name": format!("acct-{i}"),
                    "api_key": format!("sk-swarm-{i}"),
                    "base_url": "http://127.0.0.1:9/v1",
                    "allowInternal": true,
                    "models": ["model-a"],
                    "enabled": true,
                }))
                .send()
                .await
                .unwrap();
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            assert_eq!(status, 201, "connection {i}: {body}");
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let v: Value = client
        .get(format!("{gw}/v1/provider-connections"))
        .bearer_auth(MASTER)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let conns = v["connections"].as_array().expect("connections list");
    assert_eq!(
        conns.len(),
        24,
        "every concurrent connection create survives"
    );

    let mut tasks = Vec::new();
    for i in 0..24 {
        let (c, gw) = (client.clone(), gw.clone());
        tasks.push(tokio::spawn(async move {
            let r = c
                .post(format!("{gw}/v1/quota/pools"))
                .bearer_auth(MASTER)
                .json(&json!({
                    "id": format!("pool-{i}"), "name": format!("pool {i}"),
                    "enabled": true, "unit": "tokens",
                    "limits": {"rpd": 100 + i},
                    "members": [{"connection_id": format!("conn-{i}")}],
                }))
                .send()
                .await
                .unwrap();
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            assert!(status.is_success(), "pool {i}: {status} {body}");
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let v: Value = client
        .get(format!("{gw}/v1/quota/pools"))
        .bearer_auth(MASTER)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pools = v["pools"].as_array().expect("pools list");
    assert_eq!(pools.len(), 24, "every concurrent pool create survives: {v}");
}

fn entry(ts_ms: u128, provider: Option<&str>, combo: Option<&str>) -> RequestLogEntry {
    RequestLogEntry {
        id: String::new(),
        ts_ms,
        model: "model-a".into(),
        combo: combo.map(str::to_string),
        combo_known: combo.is_some(),
        routed_model: provider.map(|p| format!("{p}/model-a")),
        provider: provider.map(str::to_string),
        account: None,
        requester: None,
        api_key_id: None,
        endpoint: "/v1/chat/completions".into(),
        reasoning_effort: None,
        client_ip: None,
        status: 200,
        latency_ms: 10,
        tokens_saved: 0,
        compressed: false,
        prompt_tokens: 10,
        completion_tokens: 5,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        neurons: 0.0,
        stream: false,
        selection_reason: None,
        is_fallback: None,
        request_id: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_value_log_buckets_filter_ring_and_durable() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    state.log_request(entry(now - 3000, Some("alpha"), Some("combo-a")));
    state.log_request(entry(now - 2000, None, None));
    state.log_request(entry(now - 1000, None, Some("combo-a")));
    let gw = spawn(state).await;
    let client = reqwest::Client::new();

    for source in ["&source=ring", ""] {
        // Durable copy lands asynchronously; poll the merged view.
        let mut total = None;
        for _ in 0..50 {
            let v: Value = client
                .get(format!(
                    "{gw}/v1/logs?provider=(unrouted)&limit=10{source}"
                ))
                .bearer_auth(MASTER)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            total = v["total"].as_u64();
            if total == Some(2) {
                let logs = v["logs"].as_array().unwrap();
                assert_eq!(logs.len(), 2, "{v}");
                assert!(logs.iter().all(|l| l["provider"].is_null()), "{v}");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(total, Some(2), "provider=(unrouted) source={source:?}");
    }

    let v: Value = client
        .get(format!("{gw}/v1/logs?combo=(none)&source=ring"))
        .bearer_auth(MASTER)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["total"], 1, "combo=(none): {v}");

    // Bucket ORs with real values.
    let v: Value = client
        .get(format!("{gw}/v1/logs?provider=alpha,(unrouted)&source=ring"))
        .bearer_auth(MASTER)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["total"], 3, "provider=alpha,(unrouted): {v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_batch_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let gw = spawn(test_state(dir.path())).await;
    let client = reqwest::Client::new();
    let ping = |i: u64| json!({"jsonrpc": "2.0", "id": i, "method": "ping"});

    let ok: Vec<Value> = (0..3).map(ping).collect();
    let v: Value = client
        .post(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .json(&ok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v.as_array().map(|a| a.len()), Some(3), "{v}");

    let big: Vec<Value> = (0..101).map(ping).collect();
    let v: Value = client
        .post(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .json(&big)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["error"]["code"], -32600, "oversized batch refused: {v}");
}
