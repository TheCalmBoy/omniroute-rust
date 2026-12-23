//! Roxy cycle-1 residual partition C: models shape, webhooks stub,
//! request-id, search validation, MCP schema enforcement.

use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

async fn spawn() -> String {
    let mut state = AppState::for_tests(Vec::new(), None);
    state.config.api_key = Some("test-master-key".into());
    let app = omniroute_rust::server::build_router(Arc::new(state));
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
async fn models_shape_single_get_webhooks_and_request_id() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let r = client
        .get(format!("{gw}/v1/models"))
        .bearer_auth("test-master-key")
        .header("x-request-id", "client-req-1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-request-id"], "client-req-1");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["object"], "list");
    if let Some(first) = body["data"].as_array().and_then(|a| a.first()) {
        assert_eq!(first["object"], "model", "{first}");
        assert!(first["created"].is_number(), "{first}");
        assert!(first["owned_by"].is_string(), "{first}");
        let id = first["id"].as_str().unwrap();
        let one = client
            .get(format!("{gw}/v1/models/{id}"))
            .bearer_auth("test-master-key")
            .send()
            .await
            .unwrap();
        assert_eq!(one.status(), 200);
        let one: Value = one.json().await.unwrap();
        assert_eq!(one["id"], id);
    }
    let missing = client
        .get(format!("{gw}/v1/models/nope/nothing"))
        .bearer_auth("test-master-key")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
    let missing: Value = missing.json().await.unwrap();
    assert_eq!(missing["error"]["param"], "model");
    assert!(missing["error"]["request_id"]
        .as_str()
        .unwrap()
        .starts_with("req_"));

    let hooks = client
        .post(format!("{gw}/v1/webhooks"))
        .bearer_auth("test-master-key")
        .json(&json!({"url": "https://example.com/hook"}))
        .send()
        .await
        .unwrap();
    assert_eq!(hooks.status(), 501);
    let hooks: Value = hooks.json().await.unwrap();
    assert_eq!(hooks["error"]["code"], "not_implemented");
}

#[tokio::test]
async fn search_unknown_field_and_mcp_schema_are_loud() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth("test-master-key")
        .json(&json!({"model": "search/auto", "query": "x", "bogus_filter": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["param"], "bogus_filter");

    // MCP: wrong content-type is 415, unknown tool argument is -32602.
    let r = client
        .post(format!("{gw}/mcp"))
        .bearer_auth("test-master-key")
        .header("content-type", "text/plain")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 415);
    let r = client
        .post(format!("{gw}/mcp"))
        .bearer_auth("test-master-key")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "health", "arguments": {"bogus": 1}},
        }))
        .send()
        .await
        .unwrap();
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["code"], -32602, "{body}");
}

#[tokio::test]
async fn bom_body_and_unknown_chat_field() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let mut payload = vec![0xEF, 0xBB, 0xBF];
    payload.extend_from_slice(
        br#"{"model":"x","messages":[{"role":"user","content":"hi"}],"bogus_param":1}"#,
    );
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth("test-master-key")
        .header("content-type", "application/json")
        .body(payload)
        .send()
        .await
        .unwrap();
    // BOM is rejected outright (parser-differential leniency),
    // naming `body` before any field validation.
    assert_eq!(r.status(), 400);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["param"], "body", "{body}");
    // The same payload without the BOM reaches field validation.
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth("test-master-key")
        .header("content-type", "application/json")
        .body(
            br#"{"model":"x","messages":[{"role":"user","content":"hi"}],"bogus_param":1}"#
                .to_vec(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["param"], "bogus_param", "{body}");
    assert_eq!(body["error"]["code"], "unsupported_parameter");
}
