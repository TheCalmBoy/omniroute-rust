//! Critique-survivor hardening: Host allowlist (DNS rebinding), CSRF
//! origin guard, and the session cookie shape.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};

struct Gateway {
    base: String,
    _dir: tempfile::TempDir,
}

async fn spawn(allowed_hosts: Vec<String>) -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().to_path_buf(),
        api_key: Some("master-test-key".into()),
        allowed_hosts,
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

#[tokio::test]
async fn host_allowlist_blocks_rebinding_names_but_not_bearer_clients() {
    let gw = spawn(vec!["gw.example.com".into()]).await;
    let client = reqwest::Client::new();

    // Cookie/unauthenticated request under an attacker hostname: refused
    // before any handler runs.
    let resp = client
        .get(format!("{}/healthz", gw.base))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "rebinding Host must be refused");

    // Operator-allowlisted hostname passes.
    let resp = client
        .get(format!("{}/healthz", gw.base))
        .header("host", "gw.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "allowlisted Host passes");

    // Bearer clients skip the guard (cross-origin pages cannot attach
    // the header without a passing preflight).
    let resp = client
        .get(format!("{}/v1/models", gw.base))
        .header("host", "api.somewhere.example")
        .bearer_auth("master-test-key")
        .send()
        .await
        .unwrap();
    assert_ne!(resp.status(), 403, "bearer request is not Host-guarded");
}

#[tokio::test]
async fn cross_origin_mutation_is_refused_same_origin_passes() {
    let gw = spawn(vec![]).await;
    let client = reqwest::Client::new();
    let login: Value = client
        .post(format!("{}/v1/auth/login", gw.base))
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = login["token"].as_str().unwrap().to_string();

    // Cross-site page riding the cookie (no Bearer, foreign Origin).
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", "https://evil.example")
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "csrf" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "cross-origin mutation refused");

    // Same-origin dashboard shape passes the guard.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", gw.base.clone())
        .bearer_auth(&session)
        .json(&json!({ "name": "legit" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "same-origin mutation passes");
}

#[tokio::test]
async fn session_cookie_is_strict_and_secure_behind_https_proxy() {
    let gw = spawn(vec![]).await;
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .header("x-forwarded-proto", "https")
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let cookie = resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");
    assert!(cookie.contains("Secure"), "{cookie}");
}
