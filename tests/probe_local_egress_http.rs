//! Real-user probe truthfulness: a stored connection pointing at a local
//! upstream (vLLM/Ollama shape) with a provider-assigned proxy must probe
//! reachable, and the models stage must leave through that proxy like real
//! traffic — not be rejected as internal, and not dial direct.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

async fn spawn_upstream(seen_via: Arc<Mutex<Vec<String>>>) -> String {
    let seen = seen_via.clone();
    let app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(
                        headers
                            .get("x-via")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("direct")
                            .to_string(),
                    );
                    axum::Json(json!({ "data": [{ "id": "m-fast" }] }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "id": "chatcmpl-x",
                    "object": "chat.completion",
                    "model": "m-fast",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": "hi" },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://127.0.0.1:{port}")
}

/// Minimal CONNECT proxy: records each tunnel target, then splices bytes.
/// The recorded targets are the evidence traffic left through the proxy
/// (inside a tunnel the upstream cannot see a stamp).
async fn spawn_proxy(connects: Arc<Mutex<Vec<String>>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let connects = connects.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
                if parts.next() != Some("CONNECT") {
                    let _ = socket
                        .write_all(b"HTTP/1.1 405 X\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    return;
                }
                let target = parts.next().unwrap_or_default().to_string();
                connects.lock().unwrap().push(target.clone());
                let Ok(mut upstream) = tokio::net::TcpStream::connect(&target).await else {
                    let _ = socket
                        .write_all(b"HTTP/1.1 502 X\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    return;
                };
                if socket
                    .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn probe_of_local_upstream_is_reachable_and_leaves_through_assigned_proxy() {
    let seen_via = Arc::new(Mutex::new(Vec::new()));
    let upstream = spawn_upstream(seen_via.clone()).await;
    let connects = Arc::new(Mutex::new(Vec::new()));
    let proxy = spawn_proxy(connects.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().to_path_buf(),
        ..Default::default()
    };
    let state = Arc::new(AppState::new(config));
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });

    let client = reqwest::Client::new();
    let call = |method: reqwest::Method, path: String, token: Option<String>, body: Option<Value>| {
        let client = client.clone();
        let gw = gw.clone();
        async move {
            let mut req = client.request(method, format!("{gw}{path}"));
            if let Some(token) = token {
                req = req.bearer_auth(token);
            }
            if let Some(body) = body {
                req = req.json(&body);
            }
            let resp = req.send().await.unwrap();
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            (status, serde_json::from_str(&text).unwrap_or(Value::Null))
        }
    };

    let login_resp = client
        .post(format!("{gw}/v1/auth/login"))
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status().as_u16(), 200);
    let token = login_resp.headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("login sets the session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("omniroute_session=")
        .expect("session cookie carries the token")
        .to_string();

    let (status, body) = call(
        reqwest::Method::POST,
        "/v1/proxies".into(),
        Some(token.clone()),
        Some(json!({ "id": "px-test", "kind": "http", "url": proxy })),
    )
    .await;
    assert_eq!(status, 201, "{body}");

    let (status, body) = call(
        reqwest::Method::POST,
        "/v1/provider-connections".into(),
        Some(token.clone()),
        Some(json!({
            "id": "conn-local",
            "provider": "alpha",
            "custom_kind": "openai",
            "name": "alpha-local",
            "api_key": "sk-test",
            "base_url": format!("{upstream}/v1"),
            "allowInternal": true,
            "models": ["m-fast"],
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");

    let (status, body) = call(
        reqwest::Method::PUT,
        "/v1/providers/alpha/proxy".into(),
        Some(token.clone()),
        Some(json!({ "proxy_id": "px-test" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // Creating the connection spawns an immediate model sync; let it land
    // so its (already proxied) hit cannot satisfy the assertion below.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    seen_via.lock().unwrap().clear();
    connects.lock().unwrap().clear();

    let (status, verdict) = call(
        reqwest::Method::POST,
        "/v1/provider-connections/conn-local/probe".into(),
        Some(token),
        Some(json!({ "chat": true, "model": "m-fast" })),
    )
    .await;
    assert_eq!(status, 200, "{verdict}");
    assert_eq!(verdict["reachable"], true, "local upstream verdict: {verdict}");
    assert_eq!(verdict["model_count"], 1, "{verdict}");
    assert_eq!(verdict["chat"]["ok"], true, "{verdict}");
    let upstream_host = upstream.trim_start_matches("http://").to_string();
    let tunnels = connects.lock().unwrap().clone();
    assert!(
        !tunnels.is_empty() && tunnels.iter().all(|t| t == &upstream_host),
        "probe must tunnel through the assigned proxy to {upstream_host}, got {tunnels:?}"
    );
    assert_eq!(
        seen_via.lock().unwrap().len(),
        1,
        "models stage reached the upstream exactly once"
    );
}

#[test]
fn concurrent_connection_upserts_do_not_drop_rows() {
    // Every dashboard create spawns an immediate model sync that upserts
    // the same store; snapshot-swap writers used to drop each other's
    // rows, so a just-added account intermittently vanished.
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        omniroute_rust::server::providers_admin::ProviderConnectionStore::new(dir.path()),
    );
    let mut handles = Vec::new();
    for i in 0..50 {
        let store = store.clone();
        handles.push(std::thread::spawn(move || {
            let conn = omniroute_rust::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                id: format!("conn-{i}"),
                provider: "alpha".into(),
                name: format!("alpha-{i}"),
                ..Default::default()
            };
            store.upsert(conn).unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(store.all_unmasked().len(), 50);
}
