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


async fn login_session(gw: &Gateway) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/auth/login", gw.base))
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("login sets the session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("omniroute_session=")
        .expect("session cookie carries the token")
        .to_string()
}

#[tokio::test]
async fn host_allowlist_blocks_rebinding_names_even_with_bearer_header() {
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

    // A syntactic Bearer header does not skip the guard: a rebinding
    // page can attach one, then log in with the default password.
    // API clients on arbitrary hostnames use the allowlist.
    let resp = client
        .get(format!("{}/v1/models", gw.base))
        .header("host", "api.somewhere.example")
        .bearer_auth("master-test-key")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "bearer header must not skip Host guard");
    let resp = client
        .get(format!("{}/v1/models", gw.base))
        .header("host", "gw.example.com")
        .bearer_auth("master-test-key")
        .send()
        .await
        .unwrap();
    assert_ne!(resp.status(), 403, "allowlisted Host passes for bearer clients");
}

#[tokio::test]
async fn cross_origin_mutation_is_refused_same_origin_passes() {
    let gw = spawn(vec![]).await;
    let client = reqwest::Client::new();
    let login_resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    let session = login_resp.headers()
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
    // CHANGEME is loopback-direct only: any proxy indication header
    // (X-Forwarded-Proto included) refuses it, so rotate to a real
    // password first — the Secure-cookie shape is about real
    // passwords behind an HTTPS proxy.
    let resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .header("x-forwarded-proto", "https")
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "CHANGEME behind a proxy indication is refused");
    let session = login_session(&gw).await;
    let resp = client
        .post(format!("{}/v1/auth/change-password", gw.base))
        .bearer_auth(&session)
        .json(&json!({ "current_password": "CHANGEME", "new_password": "real-password-123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .header("x-forwarded-proto", "https")
        .json(&json!({ "password": "real-password-123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "login response must not be cached"
    );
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
    // Cookie-only: the token must not also ride the JSON body.
    let body: Value = resp.json().await.unwrap();
    assert!(body.get("token").is_none(), "login body carried a token: {body}");
    assert_eq!(body["ok"], true, "{body}");

    // Logout behind the same HTTPS proxy clears with matching attributes:
    // a non-Secure clearing cookie cannot delete the Secure session cookie.
    let resp = client
        .post(format!("{}/v1/auth/logout", gw.base))
        .header("x-forwarded-proto", "https")
        .header("cookie", cookie.split(';').next().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "logout response must not be cached"
    );
    let cleared = resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(cleared.contains("HttpOnly"), "{cleared}");
    assert!(cleared.contains("SameSite=Strict"), "{cleared}");
    assert!(cleared.contains("Secure"), "{cleared}");
}
