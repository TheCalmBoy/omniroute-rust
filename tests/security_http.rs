//! End-to-end tests for the auth hardening surface: login lockout wiring
//! and the operator-session tier on password change.
//!
//! Serves the real router over a loopback TCP listener (`connect_info`
//! included, which `/v1/auth/login` needs) and drives it with `reqwest`.
//! Every write lands in a `tempfile::TempDir`.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};

struct Gateway {
    base: String,
    _dir: tempfile::TempDir,
}

async fn spawn() -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().to_path_buf(),
        api_key: Some("master-test-key".into()),
        ..Default::default()
    };
    let state = std::sync::Arc::new(AppState::new(config));
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    Gateway {
        base: format!("http://127.0.0.1:{port}"),
        _dir: dir,
    }
}

impl Gateway {
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut req = reqwest::Client::new().request(method, format!("{}{path}", self.base));
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        let value = resp.json::<Value>().await.unwrap_or(Value::Null);
        (status, value)
    }

    /// Cookie-only login: returns the status and the session token taken
    /// from the HttpOnly `Set-Cookie` header (the body carries no token).
    async fn login(&self, password: &str) -> (u16, Option<String>) {
        let resp = reqwest::Client::new()
            .post(format!("{}/v1/auth/login", self.base))
            .json(&json!({ "password": password }))
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let session = resp
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|c| c.split(';').next())
            .and_then(|c| c.strip_prefix("omniroute_session="))
            .map(str::to_string);
        (status, session)
    }
}

#[tokio::test]
async fn failed_logins_lock_the_address_out() {
    let gw = spawn().await;
    // Direct loopback never locks (operator cannot DoS own login).
    for attempt in 1..=5 {
        let (status, _) = gw.login("wrong-password").await;
        assert_eq!(status, 401, "attempt {attempt}");
    }
    let (status, _) = gw.login("CHANGEME").await;
    assert_eq!(status, 200, "direct loopback is exempt from lockout");
    // The proxied/remote lane still locks: even the correct password
    // is refused for the lock window.
    let proxied = |password: &'static str| {
        let base = gw.base.clone();
        async move {
            reqwest::Client::new()
                .post(format!("{base}/v1/auth/login"))
                .header("x-forwarded-for", "198.51.100.23")
                .json(&json!({ "password": password }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    for attempt in 1..=5 {
        assert_eq!(proxied("wrong-password").await, 401, "attempt {attempt}");
    }
    assert_eq!(proxied("CHANGEME").await, 429, "correct password refused while locked out");
}

#[tokio::test]
async fn successful_login_resets_the_failure_counter() {
    let gw = spawn().await;
    for _ in 0..4 {
        assert_eq!(gw.login("wrong-password").await.0, 401);
    }
    assert_eq!(gw.login("CHANGEME").await.0, 200);
    for _ in 0..4 {
        assert_eq!(gw.login("wrong-password").await.0, 401);
    }
    assert_eq!(
        gw.login("CHANGEME").await.0,
        200,
        "four failures after a success must not lock"
    );
}

#[tokio::test]
async fn password_change_requires_an_operator_session() {
    let gw = spawn().await;
    let (status, body) = gw.login("CHANGEME").await;
    assert_eq!(status, 200);
    let session = body.expect("session cookie");

    // Mint an admin API key through the session.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/api-keys",
            Some(&session),
            Some(json!({ "name": "ops", "role": "admin" })),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let admin_key = body["api_key"]["key"].as_str().unwrap().to_string();

    // Neither the admin key nor the master key may rotate the password:
    // either would let its holder log in as the operator and through the
    // backup gate that excludes API keys.
    for credential in [&admin_key, "master-test-key"] {
        let (status, _) = gw
            .call(
                reqwest::Method::POST,
                "/v1/auth/change-password",
                Some(credential),
                Some(json!({ "current_password": "CHANGEME", "new_password": "rotated-password" })),
            )
            .await;
        assert_eq!(status, 403, "credential {credential} must not rotate the password");
    }
    // Password untouched by those attempts.
    assert_eq!(gw.login("CHANGEME").await.0, 200);
    assert_eq!(gw.login("rotated-password").await.0, 401);
}

#[tokio::test]
async fn password_change_revokes_other_sessions() {
    let gw = spawn().await;
    let (_, first) = gw.login("CHANGEME").await;
    let (_, second) = gw.login("CHANGEME").await;
    let keeper = first.expect("session cookie");
    let other = second.expect("session cookie");

    let (status, _) = gw
        .call(
            reqwest::Method::POST,
            "/v1/auth/change-password",
            Some(&keeper),
            Some(json!({ "current_password": "CHANGEME", "new_password": "rotated-password" })),
        )
        .await;
    assert_eq!(status, 200);

    let (_, me) = gw
        .call(reqwest::Method::GET, "/v1/auth/me", Some(&keeper), None)
        .await;
    assert_eq!(me["authenticated"], true, "changing session survives: {me}");
    let (_, me) = gw
        .call(reqwest::Method::GET, "/v1/auth/me", Some(&other), None)
        .await;
    assert_eq!(me["authenticated"], false, "other session revoked: {me}");
    assert_eq!(gw.login("CHANGEME").await.0, 401);
    assert_eq!(gw.login("rotated-password").await.0, 200);
}

// ── secret redaction ────────────────────────────────────────────────────────

type Seen = std::sync::Arc<std::sync::Mutex<Option<Value>>>;
type SeenRaw = std::sync::Arc<std::sync::Mutex<Option<String>>>;

/// Echo mock: records the upstream body and answers with the last user
/// message verbatim (so a masked label comes back and restore is visible).
/// Streaming splits the echoed text into small deltas, so labels arrive
/// split across chunks exactly as a real tokenizer would emit them.
async fn spawn_echo_mock() -> (String, Seen, SeenRaw) {
    use axum::response::IntoResponse;
    let seen: Seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen2 = seen.clone();
    let seen_raw: SeenRaw = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen_raw2 = seen_raw.clone();
    let app = axum::Router::new().route(
        "/beta/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let seen = seen2.clone();
            async move {
                *seen.lock().unwrap() = Some(body.clone());
                let text = body["messages"]
                    .as_array()
                    .and_then(|rows| rows.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("")
                    .to_string();
                if body["stream"].as_bool().unwrap_or(false) {
                    let (tx, rx) =
                        tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
                    tokio::spawn(async move {
                        let chars: Vec<char> = text.chars().collect();
                        for part in chars.chunks(4) {
                            let piece: String = part.iter().collect();
                            let chunk = json!({
                                "id": "chatcmpl-mock", "object": "chat.completion.chunk",
                                "created": 1, "model": "mock-model",
                                "choices": [{ "index": 0, "finish_reason": null,
                                    "delta": { "content": piece } }]
                            });
                            let _ = tx
                                .send(Ok(bytes::Bytes::from(format!("data: {chunk}\n\n"))))
                                .await;
                        }
                        let done = json!({
                            "id": "chatcmpl-mock", "object": "chat.completion.chunk",
                            "created": 1, "model": "mock-model",
                            "choices": [{ "index": 0, "finish_reason": "stop", "delta": {} }],
                            "usage": { "prompt_tokens": 3, "completion_tokens": 5 }
                        });
                        let _ = tx
                            .send(Ok(bytes::Bytes::from(format!("data: {done}\n\n"))))
                            .await;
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
                            "id": "chatcmpl-mock", "object": "chat.completion",
                            "created": 1, "model": "mock-model",
                            "choices": [{ "index": 0, "finish_reason": "stop",
                                "message": { "role": "assistant", "content": text } }],
                            "usage": { "prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8 }
                        })),
                    )
                        .into_response()
                }
            }
        }),
    );
    let app = app.route(
        "/beta/v1/embeddings",
        axum::routing::post(move |bytes: axum::body::Bytes| {
            let seen_raw = seen_raw2.clone();
            async move {
                *seen_raw.lock().unwrap() =
                    Some(String::from_utf8_lossy(&bytes).to_string());
                axum::Json(json!({
                    "object": "list", "model": "mock-model",
                    "data": [{ "object": "embedding", "index": 0, "embedding": [0.1] }],
                    "usage": { "prompt_tokens": 1, "total_tokens": 1 }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    (format!("http://127.0.0.1:{port}"), seen, seen_raw)
}

async fn spawn_with_mock() -> (Gateway, Seen, SeenRaw) {
    let (mock_base, seen, seen_raw) = spawn_echo_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().to_path_buf(),
        api_key: Some("master-test-key".into()),
        ..Default::default()
    };
    config.credentials.insert(
        "openai-compatible-beta".into(),
        omniroute_rust::config::ProviderCredentials {
            api_key: Some("beta-key".into()),
            base_url: Some(format!("{mock_base}/beta/v1")),
            model_list: vec!["mock-model".into()],
            ..Default::default()
        },
    );
    let state = std::sync::Arc::new(AppState::new(config));
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    (
        Gateway {
            base: format!("http://127.0.0.1:{port}"),
            _dir: dir,
        },
        seen,
        seen_raw,
    )
}

const SECRET: &str = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";

#[tokio::test]
async fn secret_redaction_masks_upstream_and_restores_answer() {
    let (gw, seen, _seen_raw) = spawn_with_mock().await;
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");

    // Default: off. The secret goes upstream verbatim.
    let (status, _) = gw
        .call(
            reqwest::Method::POST,
            "/v1/chat/completions",
            Some("master-test-key"),
            Some(json!({
                "model": "openai-compatible-beta/mock-model",
                "messages": [{ "role": "user", "content": format!("key {SECRET}") }]
            })),
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        seen.lock().unwrap().as_ref().unwrap().to_string().contains(SECRET),
        "disabled redaction must not touch the body"
    );

    // Enable vault mode through the panel contract.
    let (status, body) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "vault" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["enabled"], true);

    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/chat/completions",
            Some("master-test-key"),
            Some(json!({
                "model": "openai-compatible-beta/mock-model",
                "messages": [{ "role": "user", "content": format!("key {SECRET}") }]
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let upstream = seen.lock().unwrap().clone().unwrap();
    let upstream_text = upstream.to_string();
    assert!(!upstream_text.contains(SECRET), "secret leaked upstream: {upstream_text}");
    assert!(upstream_text.contains("[SECRET:openai:"), "{upstream_text}");
    assert!(
        upstream_text.contains("secret redaction"),
        "model note injected when detected: {upstream_text}"
    );
    // The echo comes back with the label; the client sees the real secret.
    let answer = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(answer.contains(SECRET), "answer restored: {answer}");

    // Counters recorded the detection.
    let (status, body) = gw
        .call(
            reqwest::Method::GET,
            "/v1/security/secret-redaction",
            Some(&session),
            None,
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["counters"]["openai"], 1, "{body}");
}

#[tokio::test]
async fn secret_redaction_streaming_restores_split_labels() {
    let (gw, seen, _seen_raw) = spawn_with_mock().await;
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");
    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "vault" })),
        )
        .await;
    assert_eq!(status, 200);

    let resp = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", gw.base))
        .bearer_auth("master-test-key")
        .json(&json!({
            "model": "openai-compatible-beta/mock-model",
            "stream": true,
            "messages": [{ "role": "user", "content": format!("key {SECRET} end") }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(
        !seen.lock().unwrap().as_ref().unwrap().to_string().contains(SECRET),
        "secret leaked upstream"
    );
    // Reassemble delta contents the way a client does.
    let mut answer = String::new();
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                if let Some(piece) = v["choices"][0]["delta"]["content"].as_str() {
                    answer.push_str(piece);
                }
            }
        }
    }
    assert!(answer.contains(SECRET), "streamed answer restored: {answer}");
    assert!(!answer.contains("[SECRET:"), "no label left: {answer}");
}

#[tokio::test]
async fn secret_redaction_block_and_placeholder_modes() {
    let (gw, seen, _seen_raw) = spawn_with_mock().await;
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");

    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "block" })),
        )
        .await;
    assert_eq!(status, 200);
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/chat/completions",
            Some("master-test-key"),
            Some(json!({
                "model": "openai-compatible-beta/mock-model",
                "messages": [{ "role": "user", "content": format!("key {SECRET}") }]
            })),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(!body.to_string().contains(SECRET), "block error must not echo the secret");
    assert!(seen.lock().unwrap().is_none(), "blocked request never dispatched");

    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "placeholder" })),
        )
        .await;
    assert_eq!(status, 200);
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/chat/completions",
            Some("master-test-key"),
            Some(json!({
                "model": "openai-compatible-beta/mock-model",
                "messages": [{ "role": "user", "content": format!("key {SECRET}") }]
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let answer = body["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(answer.contains("[SECRET:openai:"), "placeholder keeps label: {answer}");
    assert!(!answer.contains(SECRET));
}

#[tokio::test]
async fn secret_redaction_config_is_management_gated_and_validated() {
    let gw = spawn().await;
    // No credential: management surface stays closed.
    let (status, _) = gw
        .call(reqwest::Method::GET, "/v1/security/secret-redaction", None, None)
        .await;
    assert_eq!(status, 401);
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");
    // Encrypted storage is refused honestly, not silently downgraded.
    let (status, body) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "storage": "encrypted" })),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "mode": "sometimes" })),
        )
        .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn secret_redaction_wrong_typed_put_is_400_and_keeps_config() {
    let gw = spawn().await;
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");
    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "block" })),
        )
        .await;
    assert_eq!(status, 200);
    // A typo'd type must not silently reset the config to disabled.
    for patch in [
        json!({ "enabled": "yes" }),
        json!({ "categories": { "pii": "yes" } }),
    ] {
        let (status, body) = gw
            .call(
                reqwest::Method::PUT,
                "/v1/security/secret-redaction",
                Some(&session),
                Some(patch),
            )
            .await;
        assert_eq!(status, 400, "{body}");
    }
    let (status, body) = gw
        .call(
            reqwest::Method::GET,
            "/v1/security/secret-redaction",
            Some(&session),
            None,
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["enabled"], true, "config untouched: {body}");
    assert_eq!(body["mode"], "block", "config untouched: {body}");
}

#[tokio::test]
async fn passthrough_forwards_verbatim_until_masking_changes_body() {
    let (gw, _seen, seen_raw) = spawn_with_mock().await;
    let (_, body) = gw.login("CHANGEME").await;
    let session = body.expect("session cookie");
    // A >2^53 integer: reserialization would round it. Duplicate
    // top-level keys are refused outright (400) on inference.
    // Native model id + provider header: neither masking (off / no
    // detection) nor the native-model rewrite may touch the bytes.
    let raw = "{ \"model\": \"mock-model\", \"input\": [\"hello\"], \"n\": 9007199254740993 }";
    let send = |body: &'static str| {
        let base = gw.base.clone();
        async move {
            reqwest::Client::new()
                .post(format!("{base}/v1/embeddings"))
                .bearer_auth("master-test-key")
                .header("x-omniroute-provider", "openai-compatible-beta")
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    // Redaction off (default): byte-for-byte.
    assert_eq!(send(raw).await, 200);
    assert_eq!(seen_raw.lock().unwrap().as_deref(), Some(raw));
    // Duplicate top-level keys: refused, never forwarded.
    let dup = "{ \"model\": \"mock-model\", \"input\": [\"hello\"], \"n\": 1, \"n\": 2 }";
    assert_eq!(send(dup).await, 400);
    assert_eq!(seen_raw.lock().unwrap().as_deref(), Some(raw));
    // Redaction on but nothing detected: still byte-for-byte.
    let (status, _) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/security/secret-redaction",
            Some(&session),
            Some(json!({ "enabled": true, "mode": "vault" })),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(send(raw).await, 200);
    assert_eq!(seen_raw.lock().unwrap().as_deref(), Some(raw));
    // Secret in an embeddings input array: masked, and no system-message
    // object is injected into the array.
    let dirty: &'static str = Box::leak(
        format!(
            "{{\"model\":\"mock-model\",\"input\":[\"key {SECRET}\"]}}"
        )
        .into_boxed_str(),
    );
    assert_eq!(send(dirty).await, 200);
    let upstream: Value =
        serde_json::from_str(seen_raw.lock().unwrap().as_deref().unwrap()).unwrap();
    let input = upstream["input"].as_array().unwrap();
    assert_eq!(input.len(), 1, "no note object in embeddings input: {upstream}");
    let text = input[0].as_str().unwrap();
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("[SECRET:openai:"), "{text}");
}
