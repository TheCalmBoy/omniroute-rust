//! routing_info: served responses name the serving provider and whether
//! it was a fallback (body field, terminal stream chunk, headers), and
//! the request log carries the same verdict. Local mock upstream: alpha
//! always 500s, beta serves (and tries to spoof `routing_info`).

use omniroute_rust::config::{ComboConfig, ProviderCredentials};
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

async fn spawn_mock() -> String {
    use axum::response::IntoResponse;
    use axum::routing::post;

    async fn alpha() -> axum::response::Response {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": {"message": "alpha exploded", "type": "server_error"}})),
        )
            .into_response()
    }

    async fn beta(axum::Json(body): axum::Json<Value>) -> axum::response::Response {
        let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
        if stream {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(8);
            let chunks = vec![
                json!({"id":"chatcmpl-sse","object":"chat.completion.chunk","created":1,"model":"mock-model",
                       "choices":[{"index":0,"delta":{"role":"assistant","content":"HI"},"finish_reason":null}],
                       "routing_info":{"provider":"spoofed","model":"x","is_fallback":false}}),
                json!({"id":"chatcmpl-sse","object":"chat.completion.chunk","created":1,"model":"mock-model",
                       "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                       "usage":{"prompt_tokens":3,"completion_tokens":5}}),
            ];
            tokio::spawn(async move {
                for c in chunks {
                    let _ = tx
                        .send(Ok(bytes::Bytes::from(format!("data: {c}\n\n"))))
                        .await;
                }
                let _ = tx.send(Ok(bytes::Bytes::from("data: [DONE]\n\n"))).await;
            });
            axum::http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(
                    tokio_stream::wrappers::ReceiverStream::new(rx),
                ))
                .unwrap()
        } else {
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({
                    "id": "chatcmpl-mock",
                    "object": "chat.completion",
                    "created": 1,
                    "model": "mock-model",
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": "BETA-SAYS-HI"}}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8},
                    "routing_info": {"provider": "spoofed", "model": "x", "is_fallback": false}
                })),
            )
                .into_response()
        }
    }

    let app = axum::Router::new()
        .route("/alpha/v1/chat/completions", post(alpha))
        .route("/beta/v1/chat/completions", post(beta));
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

async fn gateway() -> (String, Arc<AppState>, tempfile::TempDir) {
    let mock = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let combo = ComboConfig {
        name: "routing-combo".into(),
        strategy: Some("priority".into()),
        providers: vec![
            "openai-compatible-alpha/mock-model".into(),
            "openai-compatible-beta/mock-model".into(),
        ],
        models: vec![],
        ..Default::default()
    };
    let mut state = AppState::for_tests(vec![combo], Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    for (name, path) in [
        ("openai-compatible-alpha", "alpha"),
        ("openai-compatible-beta", "beta"),
    ] {
        state.config.credentials.insert(
            name.into(),
            ProviderCredentials {
                api_key: Some(format!("k-{path}")),
                base_url: Some(format!("{mock}/{path}/v1")),
                model_list: vec!["mock-model".into()],
                ..Default::default()
            },
        );
    }
    // Rebuild so the credential overlay registers both providers.
    let state = Arc::new(AppState::build(state.config.clone()));
    let gw = spawn_gateway(state.clone()).await;
    (gw, state, dir)
}

fn header(resp: &reqwest::Response, name: &str) -> String {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn direct_and_combo_fallback_name_the_serving_provider() {
    let (gw, state, _dir) = gateway().await;
    let client = reqwest::Client::new();

    // Direct: first choice serves, is_fallback false everywhere, and the
    // upstream's spoofed routing_info is overwritten.
    let resp = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "openai-compatible-beta/mock-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "x-omniroute-serving-provider"),
        "openai-compatible-beta"
    );
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "false");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["routing_info"],
        json!({"provider": "openai-compatible-beta", "model": "mock-model", "is_fallback": false}),
        "{body}"
    );

    // Combo: alpha 500s, beta serves as the fallback.
    let resp = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "routing-combo",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "x-omniroute-serving-provider"),
        "openai-compatible-beta"
    );
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "true");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["routing_info"]["provider"], "openai-compatible-beta");
    assert_eq!(body["routing_info"]["is_fallback"], true, "{body}");

    // Log rows carry the same verdicts, newest first.
    let rows = state.request_log_snapshot(10);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].provider.as_deref(), Some("openai-compatible-beta"));
    assert_eq!(rows[0].is_fallback, Some(true));
    assert_eq!(rows[1].is_fallback, Some(false));
    let wire = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(wire["is_fallback"], true, "{wire}");
}

#[tokio::test]
async fn stream_terminal_chunk_and_claude_shape_carry_routing_info_safely() {
    let (gw, state, _dir) = gateway().await;
    let client = reqwest::Client::new();

    // OpenAI stream via the combo: terminal routing chunk before [DONE],
    // upstream spoof stripped from relayed chunks.
    let resp = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "routing-combo",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "true");
    let text = resp.text().await.unwrap();
    assert!(!text.contains("spoofed"), "upstream spoof relayed: {text}");
    let routing_at = text
        .find("\"routing_info\"")
        .expect("terminal routing chunk");
    let done_at = text.find("[DONE]").expect("done marker");
    assert!(
        routing_at < done_at,
        "routing chunk must precede [DONE]: {text}"
    );
    let chunk: Value = text
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|l| l.contains("routing_info"))
        .map(|l| serde_json::from_str(l).unwrap())
        .next()
        .unwrap();
    assert_eq!(chunk["choices"], json!([]));
    assert_eq!(chunk["routing_info"]["provider"], "openai-compatible-beta");
    assert_eq!(chunk["routing_info"]["is_fallback"], true);

    // Claude non-stream: additive top-level field on the message object.
    let resp = client
        .post(format!("{gw}/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "routing-combo",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        header(&resp, "x-omniroute-serving-provider"),
        "openai-compatible-beta"
    );
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "true");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message", "{body}");
    assert_eq!(body["routing_info"]["provider"], "openai-compatible-beta");
    assert_eq!(body["routing_info"]["is_fallback"], true, "{body}");

    // Claude stream: no extra SSE event/field (strict event enum);
    // headers are the carrier.
    let resp = client
        .post(format!("{gw}/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "routing-combo",
            "max_tokens": 64,
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "true");
    let text = resp.text().await.unwrap();
    assert!(text.contains("message_stop"), "{text}");
    assert!(
        !text.contains("routing_info"),
        "claude stream must stay strict: {text}"
    );
    assert!(!text.contains("spoofed"), "{text}");

    // Responses non-stream: additive field on the response object.
    let resp = client
        .post(format!("{gw}/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "routing-combo", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(header(&resp, "x-omniroute-is-fallback"), "true");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "response", "{body}");
    assert_eq!(body["routing_info"]["provider"], "openai-compatible-beta");
    assert_eq!(body["routing_info"]["is_fallback"], true, "{body}");

    // Stream log row lands from the pump with the same verdict.
    let mut rows = Vec::new();
    for _ in 0..50 {
        rows = state.request_log_snapshot(10);
        if rows.iter().filter(|r| r.stream).count() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let stream_rows: Vec<_> = rows.iter().filter(|r| r.stream).collect();
    assert_eq!(stream_rows.len(), 2, "{rows:?}");
    assert!(
        stream_rows.iter().all(|r| r.is_fallback == Some(true)),
        "{rows:?}"
    );
    assert!(stream_rows
        .iter()
        .all(|r| r.provider.as_deref() == Some("openai-compatible-beta")));
}
