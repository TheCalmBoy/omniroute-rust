//! MCP read-only server over HTTP (`POST /mcp`): protocol lifecycle,
//! tool catalogue + calls, management auth gate, JSON-RPC error shapes.

use omniroute_rust::config::ComboConfig;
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

fn test_state() -> Arc<AppState> {
    let mut state = AppState::for_tests(
        vec![ComboConfig {
            name: "fast-lane".into(),
            strategy: Some("priority".into()),
            providers: vec!["alpha/model-a".into()],
            models: vec!["model-a".into()],
            ..Default::default()
        }],
        None,
    );
    state.config.api_key = Some(MASTER.into());
    let state = Arc::new(state);
    state.log_request(RequestLogEntry {
        id: String::new(),
        ts_ms: 1_700_000_000_000,
        model: "fast-lane".into(),
        combo: Some("fast-lane".into()),
        combo_known: true,
        routed_model: Some("alpha/model-a".into()),
        provider: Some("alpha".into()),
        account: None,
        requester: None,
        api_key_id: None,
        endpoint: "/v1/chat/completions".into(),
        reasoning_effort: None,
        client_ip: None,
        status: 200,
        latency_ms: 120,
        tokens_saved: 0,
        compressed: false,
        prompt_tokens: 100,
        completion_tokens: 50,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        neurons: 0.0,
        stream: false,
        selection_reason: None,
        is_fallback: None,
        request_id: String::new(),
    });
    state
}

async fn rpc(client: &reqwest::Client, gw: &str, body: Value) -> (u16, Value) {
    let r = client
        .post(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    let value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "unparsed": text }))
    };
    (status, value)
}

async fn call_tool(client: &reqwest::Client, gw: &str, name: &str, arguments: Value) -> Value {
    let (status, body) = rpc(
        client,
        gw,
        json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }),
    )
    .await;
    assert_eq!(status, 200, "{name}: {body}");
    body
}

#[tokio::test]
async fn mcp_lifecycle_and_tools_list() {
    let gw = spawn(test_state()).await;
    let client = reqwest::Client::new();

    // initialize echoes a supported client version...
    let (status, body) = rpc(
        &client,
        &gw,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1" },
            },
        }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["protocolVersion"], "2025-03-26", "{body}");
    assert_eq!(body["result"]["serverInfo"]["name"], "omniroute-rust");
    assert_eq!(body["result"]["capabilities"]["tools"]["listChanged"], false);

    // ...and answers an unknown version with our newest (client decides).
    let (_, body) = rpc(
        &client,
        &gw,
        json!({
            "jsonrpc": "2.0", "id": "init-2", "method": "initialize",
            "params": { "protocolVersion": "1999-01-01", "capabilities": {} },
        }),
    )
    .await;
    assert_eq!(body["id"], "init-2");
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18", "{body}");

    // notifications/initialized: 202, empty body.
    let r = client
        .post(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    assert!(r.text().await.unwrap().is_empty());

    // ping
    let (_, body) = rpc(
        &client,
        &gw,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    )
    .await;
    assert_eq!(body["result"], json!({}));

    // tools/list: the read-only catalogue, all annotated read-only.
    let (_, body) = rpc(
        &client,
        &gw,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    )
    .await;
    let tools = body["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "list_models",
            "list_combos",
            "usage_summary",
            "health",
            "selection_stats",
            "quota_learned"
        ],
        "{body}"
    );
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
        assert_eq!(tool["annotations"]["destructiveHint"], false, "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }

    // GET is 405: no server-initiated SSE stream on offer.
    let r = client
        .get(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 405);
}

#[tokio::test]
async fn mcp_tool_calls_return_structured_content_and_audit() {
    let state = test_state();
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();

    let body = call_tool(&client, &gw, "list_models", json!({ "limit": 5 })).await;
    let result = &body["result"];
    assert_eq!(result["isError"], false, "{body}");
    assert!(result["structuredContent"]["models"].is_array());
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("untrusted"));

    let body = call_tool(
        &client,
        &gw,
        "list_models",
        json!({ "provider": "no-such-provider" }),
    )
    .await;
    assert_eq!(body["result"]["structuredContent"]["count"], 0, "{body}");

    let body = call_tool(&client, &gw, "list_combos", json!({})).await;
    let combos = body["result"]["structuredContent"]["combos"]
        .as_array()
        .unwrap();
    assert!(
        combos.iter().any(|c| c["name"] == "fast-lane" && c["source"] == "config"),
        "{body}"
    );
    assert!(body["result"]["structuredContent"]["autoCombos"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n.as_str().unwrap().starts_with("auto/")));

    let body = call_tool(&client, &gw, "usage_summary", json!({})).await;
    let recent = &body["result"]["structuredContent"]["recent"];
    assert_eq!(recent["entries"], 1, "{body}");
    assert_eq!(recent["totalTokens"], 150, "{body}");
    assert_eq!(recent["byModel"][0]["model"], "alpha/model-a", "{body}");

    let body = call_tool(&client, &gw, "health", json!({})).await;
    let health = &body["result"]["structuredContent"];
    assert_eq!(health["ok"], true, "{body}");
    assert_eq!(health["version"], omniroute_rust::VERSION);
    // No credential material anywhere in the payload.
    assert!(!body.to_string().contains(MASTER), "{body}");

    let body = call_tool(&client, &gw, "selection_stats", json!({})).await;
    assert!(body["result"]["structuredContent"]["mode"].is_string(), "{body}");

    let body = call_tool(&client, &gw, "quota_learned", json!({})).await;
    assert!(body["result"]["structuredContent"]["models"].is_array(), "{body}");
    assert!(body["result"]["structuredContent"]["cooldowns"].is_array(), "{body}");

    // Every tools/call above landed in the audit trail, tool name only.
    let audit = state.audit_snapshot(50);
    let mcp_entries: Vec<_> = audit
        .iter()
        .filter(|e| e.action == "mcp.tools_call")
        .collect();
    assert_eq!(mcp_entries.len(), 7, "{audit:?}");
    assert!(mcp_entries.iter().all(|e| e.ok));
    assert!(mcp_entries.iter().any(|e| e.detail == "tool=health"));
}

#[tokio::test]
async fn mcp_requires_management_auth() {
    let state = test_state();
    // An ordinary inference key must not be enough: usage/combos are
    // operator data. An admin-role key is.
    let inference = state.api_keys.create(
        "inference", "default", None, vec![], vec![], false, false, false, None, None, false,
        None,
    );
    let admin = state.api_keys.create(
        "ops", "admin", None, vec![], vec![], false, false, false, None, None, false, None,
    );
    let gw = spawn(state).await;
    let client = reqwest::Client::new();
    let payload = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    for (label, key) in [
        ("no key", None),
        ("wrong key", Some("not-a-key".to_string())),
        ("inference key", Some(inference.key.clone())),
    ] {
        let mut req = client.post(format!("{gw}/mcp")).json(&payload);
        if let Some(key) = key {
            req = req.bearer_auth(key);
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), 401, "{label} must be rejected");
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["error"]["code"], -32001, "{label}: {body}");
    }

    for (label, key) in [("master key", MASTER.to_string()), ("admin key", admin.key)] {
        let r = client
            .post(format!("{gw}/mcp"))
            .bearer_auth(key)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{label} must be admitted");
    }
}

#[tokio::test]
async fn mcp_jsonrpc_errors_and_batch() {
    let gw = spawn(test_state()).await;
    let client = reqwest::Client::new();

    // Unknown method -> -32601, id preserved.
    let (_, body) = rpc(
        &client,
        &gw,
        json!({ "jsonrpc": "2.0", "id": 9, "method": "resources/list" }),
    )
    .await;
    assert_eq!(body["id"], 9);
    assert_eq!(body["error"]["code"], -32601, "{body}");

    // Unknown tool -> -32602.
    let body = call_tool(&client, &gw, "delete_everything", json!({})).await;
    assert_eq!(body["error"]["code"], -32602, "{body}");

    // Invalid arguments -> -32602, not a silent default.
    let body = call_tool(&client, &gw, "list_models", json!({ "limit": 0 })).await;
    assert_eq!(body["error"]["code"], -32602, "{body}");
    let body = call_tool(&client, &gw, "usage_summary", json!({ "limit": "many" })).await;
    assert_eq!(body["error"]["code"], -32602, "{body}");

    // Missing tool name -> -32602.
    let (_, body) = rpc(
        &client,
        &gw,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {} }),
    )
    .await;
    assert_eq!(body["error"]["code"], -32602, "{body}");

    // Wrong jsonrpc version -> -32600.
    let (_, body) = rpc(
        &client,
        &gw,
        json!({ "jsonrpc": "1.0", "id": 5, "method": "ping" }),
    )
    .await;
    assert_eq!(body["error"]["code"], -32600, "{body}");

    // Malformed JSON -> -32700 with null id.
    let r = client
        .post(format!("{gw}/mcp"))
        .bearer_auth(MASTER)
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["id"], Value::Null);
    assert_eq!(body["error"]["code"], -32700, "{body}");

    // Batch: requests answered, notifications skipped, order kept.
    let (status, body) = rpc(
        &client,
        &gw,
        json!([
            { "jsonrpc": "2.0", "id": 1, "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": 2, "method": "tools/list" },
        ]),
    )
    .await;
    assert_eq!(status, 200);
    let batch = body.as_array().unwrap();
    assert_eq!(batch.len(), 2, "{body}");
    assert_eq!(batch[0]["id"], 1);
    assert_eq!(batch[1]["id"], 2);

    // Empty batch -> single -32600.
    let (_, body) = rpc(&client, &gw, json!([])).await;
    assert_eq!(body["error"]["code"], -32600, "{body}");
}
