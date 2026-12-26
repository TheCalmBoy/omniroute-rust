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
    content_type: Option<String>,
    raw: String,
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
        let content_type = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(req.into_body(), 1_000_000)
            .await
            .unwrap_or_default();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        seen.lock().unwrap().push(Seen {
            path: path.clone(),
            authorization,
            content_type,
            raw: String::from_utf8_lossy(&bytes).into_owned(),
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
            .json(&json!({"provider": "openai-compatible-mock", "baseUrl": base, "allowInternal": true, "apiKey": key}))
            .send().await.unwrap();
        assert_eq!(r.status(), 201);
    }
    let r = auth(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({"provider": "tavily", "baseUrl": format!("{mock}/tavily"), "allowInternal": true, "apiKey": "k-tavily"}))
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
        // Connection creation may probe /v1/models on the mock; only the
        // embeddings dispatches are this test's subject.
        let hits: Vec<_> = seen.lock().unwrap().iter()
            .filter(|h| h.path.ends_with("/embeddings")).cloned().collect();
        assert_eq!(hits.len(), 2, "{hits:?}");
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
    assert_eq!(
        seen.lock().unwrap().iter().filter(|h| h.path.ends_with("/embeddings")).count(),
        2,
        "quota-denied request dispatched"
    );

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
        .json(&json!({"model": "anthropic/claude-3", "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap().json::<Value>().await.unwrap();
    let big = auth(client.post(format!("{gw}/v1/messages/count_tokens")))
        .json(&json!({
            "model": "anthropic/claude-3",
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

#[tokio::test]
async fn header_pinned_provider_keeps_native_slash_model_verbatim() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);

    // Provider pinned by header; `openai/gpt-4o` is this upstream's
    // native slash id, not a routing prefix to strip.
    let r = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth("test-key")
        .header("x-omniroute-provider", "openai-compatible-mock")
        .json(&json!({"model": "openai/gpt-4o", "input": "hello"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.text().await.unwrap();

    // A routing id addressed to the pinned provider still strips.
    let r = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth("test-key")
        .header("x-omniroute-provider", "openai-compatible-mock")
        .json(&json!({"model": "openai-compatible-mock/emb-1", "input": "hello"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.text().await.unwrap();

    let hits: Vec<_> = seen.lock().unwrap().iter()
        .filter(|h| h.path.ends_with("/embeddings")).cloned().collect();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0].body["model"], "openai/gpt-4o", "native slash id stripped: {hits:?}");
    assert_eq!(hits[1].body["model"], "emb-1", "routing id not stripped: {hits:?}");
}

#[tokio::test]
async fn config_credential_keeps_pinned_proxy_exit() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    // Credential + base from config/env, not from a connection.
    state.config.credentials.insert(
        "openai-compatible-mock".into(),
        omniroute_rust::config::ProviderCredentials {
            api_key: Some("config-key".into()),
            base_url: Some(mock.clone()),
            ..Default::default()
        },
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    // Keyless connection carrying only the pinned (undialable) proxy.
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/conn"), "allowInternal": true, "proxyUrl": "http://127.0.0.1:1"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);

    let r = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth("test-key")
        .json(&json!({"model": "openai-compatible-mock/emb-1", "input": "hello"}))
        .send().await.unwrap();
    // Fail closed through the pinned exit: never a direct dispatch.
    assert_ne!(r.status(), 200, "pinned proxy dropped for config credential");
    assert!(
        seen.lock().unwrap().iter().all(|h| !h.path.ends_with("/embeddings")),
        "dispatched direct, bypassing pinned proxy"
    );
}

#[tokio::test]
async fn no_log_key_leaves_no_passthrough_log_row() {
    let (mock, _seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let quiet = state.api_keys.create(
        "quiet", "default", Some("all"), vec![], vec![],
        true, false, false, None, None, false, None,
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);

    let r = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth(&quiet.key)
        .json(&json!({"model": "openai-compatible-mock/emb-1", "input": "hello"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.text().await.unwrap();
    assert!(
        state.request_log_snapshot(20).iter().all(|row| row.endpoint != "/v1/embeddings"),
        "noLog key left a passthrough log row"
    );
}

#[tokio::test]
async fn raw_passthrough_header_decoy_cannot_run_body_model() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let restricted = state.api_keys.create(
        "scoped", "default", Some("restricted"),
        vec!["openai-compatible-mock/tts-1".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let wildcard = state.api_keys.create(
        "wild", "default", Some("restricted"),
        vec!["openai-compatible-mock/*".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);
    let decoy = "openai-compatible-mock/tts-1";

    // JSON speech: routing-id and bare body models are both judged,
    // not the allowed header decoy.
    for body_model in ["openai-compatible-mock/gpt-4o-mini-tts", "gpt-4o-mini-tts"] {
        let r = client
            .post(format!("{gw}/v1/audio/speech"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .json(&json!({"model": body_model, "input": "x", "voice": "alloy"}))
            .send().await.unwrap();
        assert_eq!(r.status(), 403, "body model {body_model} ran under header decoy");
    }
    // Capitalised JSON media type takes the same judged lane.
    let r = client
        .post(format!("{gw}/v1/audio/speech"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "Application/JSON")
        .body(r#"{"model":"gpt-4o-mini-tts","input":"x","voice":"alloy"}"#)
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "capitalised JSON bypassed scope");
    // Videos raw route, same decoy shape.
    let r = client
        .post(format!("{gw}/v1/videos"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .json(&json!({"model": "openai-compatible-mock/expensive-video", "prompt": "x"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "videos body model ran under header decoy");

    // Capitalised multipart: body model judged; duplicate model
    // fields refused instead of first-judged/last-executed.
    let form = |models: &[&str]| {
        let mut b = String::new();
        for m in models {
            b.push_str(&format!(
                "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{m}\r\n"
            ));
        }
        b.push_str("--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nabc\r\n--X--\r\n");
        b
    };
    for (models, want) in [
        (vec!["expensive-whisper"], 403),
        (vec!["openai-compatible-mock/tts-1", "expensive-whisper"], 400),
    ] {
        let r = client
            .post(format!("{gw}/v1/audio/transcriptions"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .header("content-type", "Multipart/Form-Data; BOUNDARY=X")
            .body(form(&models))
            .send().await.unwrap();
        assert_eq!(r.status(), want, "multipart models {models:?}");
    }
    {
        let hits = seen.lock().unwrap();
        assert!(
            hits.iter().all(|h| {
                !h.path.ends_with("/audio/speech")
                    && !h.path.ends_with("/videos")
                    && !h.path.ends_with("/audio/transcriptions")
            }),
            "denied raw passthrough dispatched upstream: {hits:?}"
        );
    }

    // Controls: allowed body model serves (native id upstream),
    // allowed multipart serves, wildcard may run the other model.
    let r = client
        .post(format!("{gw}/v1/audio/speech"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .json(&json!({"model": "openai-compatible-mock/tts-1", "input": "x", "voice": "alloy"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "allowed speech model refused");
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "Multipart/Form-Data; BOUNDARY=X")
        .body(form(&["openai-compatible-mock/tts-1"]))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "allowed multipart model refused");
    let r = client
        .post(format!("{gw}/v1/audio/speech"))
        .bearer_auth(&wildcard.key)
        .header("x-omniroute-provider", decoy)
        .json(&json!({"model": "gpt-4o-mini-tts", "input": "x", "voice": "alloy"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "wildcard speech model refused");

    let hits: Vec<_> = seen.lock().unwrap().iter()
        .filter(|h| h.path.ends_with("/audio/speech")).cloned().collect();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0].body["model"], "tts-1", "{hits:?}");
    assert_eq!(hits[1].body["model"], "gpt-4o-mini-tts", "{hits:?}");
}

#[tokio::test]
async fn raw_passthrough_strict_json_framing_and_absent_model() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let restricted = state.api_keys.create(
        "scoped", "default", Some("restricted"),
        vec!["openai-compatible-mock/tts-1".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let wildcard = state.api_keys.create(
        "wild", "default", Some("restricted"),
        vec!["openai-compatible-mock/*".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);
    let decoy = "openai-compatible-mock/tts-1";
    let speech = |key: &str, ct: Option<&str>, body: Vec<u8>| {
        let mut req = client
            .post(format!("{gw}/v1/audio/speech"))
            .bearer_auth(key.to_string())
            .header("x-omniroute-provider", decoy)
            .body(body);
        if let Some(ct) = ct {
            req = req.header("content-type", ct.to_string());
        }
        req
    };

    // B1: duplicate keys / BOM / trailing garbage under a wrong or
    // missing Content-Type are strict-JSON 400s, never forwarded
    // for a first-wins or BOM-stripping upstream to execute.
    let dup = br#"{"model":"gpt-4o-mini-tts","model":"tts-1","input":"x","voice":"alloy"}"#.to_vec();
    for ct in [Some("text/plain"), None] {
        let r = speech(&restricted.key, ct, dup.clone()).send().await.unwrap();
        assert_eq!(r.status(), 400, "duplicate keys under {ct:?} forwarded");
    }
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(br#"{"model":"gpt-4o-mini-tts","input":"x","voice":"alloy"}"#);
    let r = speech(&restricted.key, Some("text/plain"), bom).send().await.unwrap();
    assert_eq!(r.status(), 400, "BOM JSON under text/plain forwarded");
    let trailing = br#"{"model":"tts-1","input":"x","voice":"alloy"} {"model":"gpt-4o-mini-tts"}"#.to_vec();
    let r = speech(&restricted.key, Some("text/plain"), trailing).send().await.unwrap();
    assert_eq!(r.status(), 400, "trailing garbage under text/plain forwarded");

    // B2: duplicate boundary parameters and duplicate disposition
    // names are ambiguous framing, refused before dispatch.
    let form = "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nexpensive-whisper\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nabc\r\n--X--\r\n";
    for ct in [
        "multipart/form-data; boundary=X; boundary=Y",
        "multipart/form-data; boundary=X; boundary*=utf-8''Y",
    ] {
        let r = client
            .post(format!("{gw}/v1/audio/transcriptions"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .header("content-type", ct)
            .body(form)
            .send().await.unwrap();
        assert_eq!(r.status(), 400, "ambiguous boundary {ct} forwarded");
    }
    let dup_name = "--X\r\nContent-Disposition: form-data; name=\"file\"; name=\"model\"\r\n\r\nexpensive-whisper\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nabc\r\n--X--\r\n";
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "multipart/form-data; boundary=X")
        .body(dup_name)
        .send().await.unwrap();
    assert_eq!(r.status(), 400, "duplicate disposition name forwarded");
    // B5: model part only the gateway sees — whitespace before the
    // disposition colon, or an empty filename upstream classifies
    // as a file part — is ambiguous framing, never forwarded for
    // the upstream default to execute under the judged label.
    for form in [
        "--X\r\nContent-Disposition : form-data; name=\"model\"\r\n\r\ntts-1\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nabc\r\n--X--\r\n",
        "--X\r\nContent-Disposition: form-data; name=\"model\"; filename=\"\"\r\n\r\ntts-1\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nabc\r\n--X--\r\n",
    ] {
        let r = client
            .post(format!("{gw}/v1/audio/transcriptions"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .header("content-type", "multipart/form-data; boundary=X")
            .body(form)
            .send().await.unwrap();
        assert_eq!(r.status(), 400, "gateway-only model part forwarded: {form}");
    }

    // B3 binary lane: no body to inject into, so a specific header
    // model needs provider-wide scope.
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "application/octet-stream")
        .body(vec![0u8, 1, 2, 3])
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "binary absent-model ran under specific header");
    {
        let hits = seen.lock().unwrap();
        assert!(
            hits.iter().all(|h| {
                !h.path.ends_with("/audio/speech")
                    && !h.path.ends_with("/audio/transcriptions")
                    && !h.path.ends_with("/images/edits")
            }),
            "refused raw passthrough dispatched upstream: {hits:?}"
        );
    }

    // Controls: valid JSON under a wrong Content-Type serves as
    // judged JSON (normalised Content-Type, native model).
    let r = speech(
        &restricted.key,
        Some("text/plain"),
        br#"{"model":"openai-compatible-mock/tts-1","input":"x","voice":"alloy"}"#.to_vec(),
    )
    .send().await.unwrap();
    assert_eq!(r.status(), 200, "valid JSON under text/plain refused");
    // B3 JSON absent/empty model: resolved model injected.
    for body in [
        br#"{"input":"x","voice":"alloy"}"#.to_vec(),
        br#"{"model":"","input":"x","voice":"alloy"}"#.to_vec(),
    ] {
        let r = speech(&restricted.key, Some("application/json"), body)
            .send().await.unwrap();
        assert_eq!(r.status(), 200, "absent JSON model not injected");
    }
    // B4 (simplified): multipart absent model under exact scope is
    // refused, never inserted — an insert anchored on a closing
    // delimiter lands in the epilogue when a second closing
    // delimiter follows, and the upstream default executes under
    // the header label. Double-closing and truncated spellings
    // refuse the same way; no epilogue chase.
    let edits = "--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n\r\nabc\r\n--X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nhi\r\n--X--\r\n";
    for body in [
        edits,
        "--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n\r\nabc\r\n--X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nhi\r\n--X--\r\n--X--\r\n",
        "--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n\r\nabc\r\n--X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nhi\r\n",
    ] {
        let r = client
            .post(format!("{gw}/v1/images/edits"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .header("content-type", "multipart/form-data; boundary=X")
            .body(body)
            .send().await.unwrap();
        assert_eq!(r.status(), 403, "absent multipart model ran under exact scope");
    }
    // Control: a present-but-empty model field is a slot the
    // gateway rewrites in place, so exact scope still serves.
    let empty_model = "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n\r\n--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n\r\nabc\r\n--X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nhi\r\n--X--\r\n";
    let r = client
        .post(format!("{gw}/v1/images/edits"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "multipart/form-data; boundary=X")
        .body(empty_model)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "empty multipart model field not rewritten");
    // Control: provider-wide scope may forward an absent-model
    // form verbatim (any upstream model is authorised).
    let r = client
        .post(format!("{gw}/v1/images/edits"))
        .bearer_auth(&wildcard.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "multipart/form-data; boundary=X")
        .body(edits)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "wildcard absent multipart model refused");
    // Wildcard (provider-wide) binary control serves.
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&wildcard.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "application/octet-stream")
        .body(vec![0u8, 1, 2, 3])
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "wildcard binary refused");

    let hits: Vec<_> = seen.lock().unwrap().iter()
        .filter(|h| h.path.ends_with("/audio/speech")).cloned().collect();
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert!(hits.iter().all(|h| h.body["model"] == "tts-1"), "{hits:?}");
    assert_eq!(
        hits[0].content_type.as_deref(),
        Some("application/json"),
        "wrong Content-Type not normalised: {hits:?}"
    );
    // Only the empty-field rewrite and the wildcard verbatim form
    // dispatched; the three exact-scope absent forms never did.
    let edits_hits: Vec<_> = seen.lock().unwrap().iter()
        .filter(|h| h.path.ends_with("/images/edits")).cloned().collect();
    assert_eq!(edits_hits.len(), 2, "{edits_hits:?}");
    assert!(
        edits_hits[0].raw.contains("name=\"model\"\r\n\r\ntts-1\r\n"),
        "rewritten model field missing upstream: {edits_hits:?}"
    );
    assert!(
        !edits_hits[1].raw.contains("name=\"model\""),
        "absent model inserted upstream: {edits_hits:?}"
    );
    let rows = state.request_log_snapshot(20);
    let edit_rows: Vec<_> = rows.iter().filter(|r| r.endpoint == "/v1/images/edits").collect();
    assert_eq!(edit_rows.len(), 2, "{rows:?}");
    assert!(edit_rows.iter().all(|r| r.model == "tts-1"), "{rows:?}");
    assert!(
        edit_rows.iter().all(|r| {
            r.routed_model.as_deref() == Some("openai-compatible-mock/tts-1")
        }),
        "{rows:?}"
    );
}

#[tokio::test]
async fn raw_passthrough_masking_required_files_default_block_and_boundary_caps() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let restricted = state.api_keys.create(
        "scoped", "default", Some("restricted"),
        vec!["openai-compatible-mock/tts-1".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);
    let decoy = "openai-compatible-mock/tts-1";
    // Synthetic canary only, assembled so no credential-shaped
    // literal sits in the fixture.
    let canary = format!("{}-{}-{}", "sk-ant", "api03", "rawpassthroughcanary1234567890");
    let set_redaction = |mode: &str| {
        state
            .secret_redaction
            .replace(omniroute_rust::server::secret_redaction::SecretRedactionConfig {
                enabled: true,
                mode: mode.into(),
                ..Default::default()
            })
            .unwrap();
    };
    let seen_len = || seen.lock().unwrap().len();
    let hits = |suffix: &str| -> Vec<Seen> {
        seen.lock().unwrap().iter()
            .filter(|h| h.path.ends_with(suffix)).cloned().collect()
    };
    let form = |prompt: &str| {
        format!(
            "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai-compatible-mock/tts-1\r\n\
             --X\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n{prompt}\r\n\
             --X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nfilebytes-{canary}-end\r\n--X--\r\n"
        )
    };

    // R3 + R12: capitalised media type and BOUNDARY parameter name
    // take the judged multipart lane. The prompt text field masks,
    // the file part's bytes (canary included) survive verbatim,
    // the model field rewrites to the native id, and the declared
    // Content-Type forwards exactly as sent.
    set_redaction("vault");
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "Multipart/Form-Data; BOUNDARY=X")
        .body(form(&format!("use {canary} please")))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "capital BOUNDARY multipart refused");
    let transcription_hits = hits("/audio/transcriptions");
    assert_eq!(transcription_hits.len(), 1, "{transcription_hits:?}");
    let hit = &transcription_hits[0];
    assert_eq!(
        hit.content_type.as_deref(),
        Some("Multipart/Form-Data; BOUNDARY=X"),
        "declared Content-Type not forwarded verbatim: {hit:?}"
    );
    assert!(
        hit.raw.contains("name=\"model\"\r\n\r\ntts-1\r\n"),
        "model field not rewritten under BOUNDARY caps: {hit:?}"
    );
    let prompt_part = hit.raw.split("--X")
        .find(|part| part.contains("name=\"prompt\""))
        .expect("prompt part upstream");
    assert!(!prompt_part.contains(&canary), "prompt canary unmasked: {prompt_part}");
    assert!(prompt_part.contains("[SECRET:"), "prompt not labelled: {prompt_part}");
    assert!(prompt_part.contains("please"), "prompt text lost: {prompt_part}");
    assert!(
        hit.raw.contains(&format!("filebytes-{canary}-end")),
        "file bytes not preserved verbatim: {hit:?}"
    );
    assert_eq!(
        hit.raw.matches(&canary).count(),
        1,
        "canary should survive only inside the file part: {hit:?}"
    );
    // The boundary *value* stays case-sensitive: BOUNDARY=X does
    // not frame `--x` delimiters, so no model slot is judged and
    // the exact-scope request is refused, never dispatched.
    let before = seen_len();
    let lower = form("hi").replace("--X", "--x");
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "Multipart/Form-Data; BOUNDARY=X")
        .body(lower)
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "lowercase delimiters framed by BOUNDARY=X");
    assert_eq!(seen_len(), before, "boundary-mismatch request dispatched");

    // R7b: JSON raw lane masks content fields the same way, with
    // the native model rewrite still applied to what was judged.
    let r = client
        .post(format!("{gw}/v1/audio/speech"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .json(&json!({
            "model": "openai-compatible-mock/tts-1",
            "input": format!("say {canary} aloud"),
            "voice": "alloy"
        }))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "JSON speech with canary refused in vault mode");
    let speech_hits = hits("/audio/speech");
    assert_eq!(speech_hits.len(), 1, "{speech_hits:?}");
    assert_eq!(speech_hits[0].body["model"], "tts-1", "{speech_hits:?}");
    let input = speech_hits[0].body["input"].as_str().expect("input upstream");
    assert!(!input.contains(&canary), "JSON input canary unmasked: {input}");
    assert!(input.contains("[SECRET:"), "JSON input not labelled: {input}");
    assert_eq!(
        speech_hits[0].content_type.as_deref(),
        Some("application/json"),
        "{speech_hits:?}"
    );

    // R9: required parts/fields refuse locally on every raw
    // surface, before any dispatch.
    let before = seen_len();
    let required_cases: Vec<(&str, &str, String)> = vec![
        // Transcriptions without a file part, and with an empty one.
        (
            "/v1/audio/transcriptions",
            "multipart/form-data; boundary=X",
            "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ntts-1\r\n--X--\r\n".into(),
        ),
        (
            "/v1/audio/transcriptions",
            "multipart/form-data; boundary=X",
            "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ntts-1\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\n\r\n--X--\r\n".into(),
        ),
        // Images/edits without a prompt.
        (
            "/v1/images/edits",
            "multipart/form-data; boundary=X",
            "--X\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ntts-1\r\n--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\n\r\nabc\r\n--X--\r\n".into(),
        ),
        // Files without a purpose.
        (
            "/v1/files",
            "multipart/form-data; boundary=X",
            "--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.jsonl\"\r\n\r\nabc\r\n--X--\r\n".into(),
        ),
        // Speech without a voice, and with an empty input.
        (
            "/v1/audio/speech",
            "application/json",
            r#"{"model":"tts-1","input":"x"}"#.into(),
        ),
        (
            "/v1/audio/speech",
            "application/json",
            r#"{"model":"tts-1","input":"","voice":"alloy"}"#.into(),
        ),
    ];
    for (path, ct, body) in required_cases {
        let r = client
            .post(format!("{gw}{path}"))
            .bearer_auth(&restricted.key)
            .header("x-omniroute-provider", decoy)
            .header("content-type", ct)
            .body(body)
            .send().await.unwrap();
        assert_eq!(r.status(), 400, "missing required part served on {path}");
    }
    assert_eq!(seen_len(), before, "required-part refusal dispatched upstream");

    // R10: stock model-less files/uploads shapes need no provider
    // header — the sole eligible provider is the default, the body
    // forwards as declared, and spend labels the provider surface.
    let files_form = "--X\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nassistants\r\n--X\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.jsonl\"\r\n\r\nabc\r\n--X--\r\n";
    let r = client
        .post(format!("{gw}/v1/files"))
        .bearer_auth("test-key")
        .header("content-type", "multipart/form-data; boundary=X")
        .body(files_form)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "stock files shape refused without provider header");
    let file_hits = hits("/files");
    assert_eq!(file_hits.len(), 1, "{file_hits:?}");
    assert_eq!(file_hits[0].path, "/first/files", "{file_hits:?}");
    assert_eq!(
        file_hits[0].content_type.as_deref(),
        Some("multipart/form-data; boundary=X"),
        "{file_hits:?}"
    );
    assert!(file_hits[0].raw.contains("name=\"purpose\"\r\n\r\nassistants\r\n"), "{file_hits:?}");
    assert!(file_hits[0].raw.contains("name=\"file\"; filename=\"a.jsonl\""), "{file_hits:?}");
    let r = client
        .post(format!("{gw}/v1/uploads"))
        .bearer_auth("test-key")
        .json(&json!({
            "filename": "a.jsonl",
            "purpose": "batch",
            "bytes": 3,
            "mime_type": "application/jsonl"
        }))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "stock uploads shape refused without provider header");
    let upload_hits = hits("/uploads");
    assert_eq!(upload_hits.len(), 1, "{upload_hits:?}");
    assert_eq!(upload_hits[0].path, "/first/uploads", "{upload_hits:?}");
    assert_eq!(upload_hits[0].body["purpose"], "batch", "{upload_hits:?}");
    let rows = state.request_log_snapshot(20);
    let file_rows: Vec<_> = rows.iter().filter(|r| r.endpoint == "/v1/files").collect();
    assert_eq!(file_rows.len(), 1, "{rows:?}");
    assert_eq!(file_rows[0].model, "openai-compatible-mock/files", "{rows:?}");
    assert_eq!(
        file_rows[0].routed_model.as_deref(),
        Some("openai-compatible-mock/files"),
        "{rows:?}"
    );

    // R11: block mode refuses canary-bearing multipart text and
    // JSON content locally (no dispatch, no canary echoed), while
    // a clean multipart form still serves — block is not a blanket
    // raw-lane shutdown.
    set_redaction("block");
    let before = seen_len();
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "multipart/form-data; boundary=X")
        .body(form(&format!("use {canary} please")))
        .send().await.unwrap();
    assert_eq!(r.status(), 400, "block mode forwarded multipart canary");
    assert!(!r.text().await.unwrap().contains(&canary), "block error echoed canary");
    let r = client
        .post(format!("{gw}/v1/audio/speech"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .json(&json!({
            "model": "tts-1",
            "input": format!("say {canary} aloud"),
            "voice": "alloy"
        }))
        .send().await.unwrap();
    assert_eq!(r.status(), 400, "block mode forwarded JSON canary");
    assert!(!r.text().await.unwrap().contains(&canary), "block error echoed canary");
    assert_eq!(seen_len(), before, "block-mode refusal dispatched upstream");
    let clean = form("clean prompt").replace(&canary, "plainfilebytes");
    let r = client
        .post(format!("{gw}/v1/audio/transcriptions"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", decoy)
        .header("content-type", "multipart/form-data; boundary=X")
        .body(clean)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "block mode refused a clean multipart form");
    assert_eq!(seen_len(), before + 1, "clean block-mode form not dispatched");
}

#[tokio::test]
async fn restricted_key_nested_and_batch_decoys_cannot_widen_scope() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let restricted = state.api_keys.create(
        "scoped", "default", Some("restricted"),
        vec![
            "openai-compatible-mock/cheap".into(),
            "openrouter/cheap".into(),
        ],
        vec![],
        false, false, false, None, None, false, None,
    );
    let wildcard = state.api_keys.create(
        "wild", "default", Some("restricted"),
        vec!["openai-compatible-mock/*".into()], vec![],
        false, false, false, None, None, false, None,
    );
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("{gw}/v1/provider-connections"))
        .bearer_auth("test-key")
        .json(&json!({"provider": "openai-compatible-mock", "baseUrl": format!("{mock}/first"), "allowInternal": true, "apiKey": "key-first"}))
        .send().await.unwrap();
    assert_eq!(r.status(), 201);

    // S1: cheap top-level model, expensive nested OpenRouter targets.
    for extra in [
        json!({"models": ["anthropic/expensive"]}),
        json!({"models": ["cheap", "anthropic/expensive"]}),
        json!({"provider": {"order": ["anthropic"]}}),
        json!({"provider": {"only": ["anthropic"]}}),
        json!({"provider": {"ignore": ["cheap-host"]}}),
        json!({"route": "fallback"}),
        json!({"transforms": ["middle-out"]}),
        json!({"plugins": [{"id": "web"}]}),
    ] {
        let mut body = json!({"model": "openrouter/cheap", "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = client
            .post(format!("{gw}/v1/chat/completions"))
            .bearer_auth(&restricted.key)
            .json(&body)
            .send().await.unwrap();
        assert_eq!(r.status(), 403, "nested decoy {extra} widened scope");
    }
    // Control: nested list naming only the allowed model is not a
    // scope refusal (dispatch may fail later; no OpenRouter lane here).
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "openrouter/cheap", "models": ["cheap"], "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap();
    assert_ne!(r.status(), 403, "allowed nested model refused by scope");
    // Empty route/transforms/plugins spellings are no-ops, and a
    // provider-wide OpenRouter key may use the real fields.
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "openrouter/cheap", "route": "",
            "transforms": [], "plugins": [], "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap();
    assert_ne!(r.status(), 403, "empty routing fields refused by scope");
    let or_wildcard = state.api_keys.create(
        "or-wild", "default", Some("restricted"),
        vec!["openrouter/*".into()], vec![],
        false, false, false, None, None, false, None,
    );
    for extra in [
        json!({"route": "fallback"}),
        json!({"transforms": ["middle-out"]}),
        json!({"plugins": [{"id": "web"}]}),
    ] {
        let mut body = json!({"model": "openrouter/cheap", "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = client
            .post(format!("{gw}/v1/chat/completions"))
            .bearer_auth(&or_wildcard.key)
            .json(&body)
            .send().await.unwrap();
        assert_ne!(r.status(), 403, "provider-wide key refused {extra} by scope");
    }

    // Nested scope judges the dispatch provider, not hardcoded
    // OpenRouter: a provider-wide mock key may carry routing fields
    // on the mock lane (unsupported-param may still refuse later),
    // while the same fields on a model-restricted mock key refuse.
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth(&wildcard.key)
        .json(&json!({"model": "openai-compatible-mock/cheap", "route": "fallback",
            "models": ["anything"], "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap();
    assert_ne!(r.status(), 403, "dispatch-provider scope judged as openrouter");
    let r = client
        .post(format!("{gw}/v1/chat/completions"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "openai-compatible-mock/cheap", "route": "fallback",
            "max_tokens": 8, "messages": [{"role": "user", "content": "hi"}]}))
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "model-restricted dispatch lane widened by route");

    // S3: batch params hide behind a cheap decoy (header and body).
    let batch = |model: &str| json!({"model": "openai-compatible-mock/cheap",
        "requests": [{"custom_id": "a", "params": {"model": model, "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}]}}]});
    for use_header in [true, false] {
        let mut req = client
            .post(format!("{gw}/v1/batches"))
            .bearer_auth(&restricted.key)
            .json(&batch("expensive"));
        if use_header {
            req = req.header("x-omniroute-provider", "openai-compatible-mock/cheap");
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), 403, "batch params decoy header={use_header} widened scope");
    }
    // Batch params naming only the allowed model serve.
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&batch("cheap"))
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "allowed batch params refused");

    // S3 file-backed batch: file content is unjudgeable here, so a
    // single-model key is refused; provider-wide scope may proceed.
    let file_batch = json!({"model": "openai-compatible-mock/cheap",
        "input_file_id": "file-123", "endpoint": "/v1/chat/completions",
        "completion_window": "24h"});
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&file_batch)
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "file batch widened single-model scope");
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&wildcard.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&file_batch)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "wildcard file batch refused");

    // Both shapes at once: clean inline requests[] must not smuggle
    // an unjudged input_file_id past a single-model key.
    let mut combined = batch("cheap");
    combined.as_object_mut().unwrap().extend(
        json!({"input_file_id": "file-123", "endpoint": "/v1/chat/completions",
            "completion_window": "24h"})
        .as_object().unwrap().clone(),
    );
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&combined)
        .send().await.unwrap();
    assert_eq!(r.status(), 403, "clean requests smuggled file batch past scope");
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&wildcard.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&combined)
        .send().await.unwrap();
    assert_eq!(r.status(), 200, "wildcard combined batch refused");
    // Empty inline requests[] smuggle the file the same way.
    let mut empty = combined.clone();
    empty
        .as_object_mut()
        .unwrap()
        .insert("requests".into(), json!([]));
    let r = client
        .post(format!("{gw}/v1/batches"))
        .bearer_auth(&restricted.key)
        .header("x-omniroute-provider", "openai-compatible-mock/cheap")
        .json(&empty)
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        403,
        "empty requests smuggled file batch past scope"
    );

    let hits = seen.lock().unwrap();
    assert!(
        hits.iter().filter(|h| h.path.ends_with("/batches")).count() == 3,
        "only the three allowed batches dispatched: {hits:?}"
    );
}
