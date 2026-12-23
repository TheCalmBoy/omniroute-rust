//! CORS allowlist + password re-confirmation, end to end over the real
//! router on a loopback listener. Writes land in a `tempfile::TempDir`.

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
        data_dir: dir.path().to_path_buf(),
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

async fn preflight(gw: &Gateway, origin: &str) -> Option<String> {
    let resp = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, format!("{}/v1/models", gw.base))
        .header("Origin", origin)
        .header("Access-Control-Request-Method", "GET")
        .send()
        .await
        .unwrap();
    resp.headers()
        .get("access-control-allow-origin")
        .map(|v| v.to_str().unwrap().to_string())
}

async fn login(gw: &Gateway) -> String {
    // Cookie-only login: the session token rides the HttpOnly cookie,
    // never the JSON body.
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
async fn cors_defaults_to_localhost_dev_only_and_allowlist_needs_password() {
    let gw = spawn().await;

    // No allow-any: an unlisted site gets no CORS grant, a local dev
    // origin does.
    assert_eq!(preflight(&gw, "https://evil.example").await, None);
    assert_eq!(
        preflight(&gw, "http://localhost:5173").await.as_deref(),
        Some("http://localhost:5173")
    );
    assert_eq!(
        preflight(&gw, "http://127.0.0.1:3000").await.as_deref(),
        Some("http://127.0.0.1:3000")
    );

    let token = login(&gw).await;
    let client = reqwest::Client::new();
    let patch = |body: Value| {
        client
            .patch(format!("{}/v1/settings", gw.base))
            .bearer_auth(&token)
            .json(&body)
    };

    // Widening the allowlist without the password: refused, nothing saved.
    let resp = patch(json!({
        "security": { "cors_allowed_origins": ["https://app.example.com"] }
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 401);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["password_confirmation_required"], true);
    assert_eq!(preflight(&gw, "https://app.example.com").await, None);

    // Wrong password: still refused.
    let resp = patch(json!({
        "security": { "cors_allowed_origins": ["https://app.example.com"] },
        "current_password": "not-the-password"
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 401);
    assert_eq!(preflight(&gw, "https://app.example.com").await, None);

    // Allow-any is not a value, even with the password.
    let resp = patch(json!({
        "security": { "cors_allowed_origins": ["*"] },
        "current_password": "CHANGEME"
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 400);

    // Correct password: saved and live without a restart.
    let resp = patch(json!({
        "security": { "cors_allowed_origins": ["https://app.example.com/"] },
        "current_password": "CHANGEME"
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    assert_eq!(
        preflight(&gw, "https://app.example.com").await.as_deref(),
        Some("https://app.example.com")
    );
    // Other origins stay out.
    assert_eq!(preflight(&gw, "https://evil.example").await, None);

    // An ordinary settings edit needs no password.
    let resp = patch(json!({ "ui": { "theme": "dark" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn login_throttling_locks_out_after_repeated_failures() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let attempt = |password: &'static str, proxied: bool| {
        let client = client.clone();
        let url = format!("{}/v1/auth/login", gw.base);
        async move {
            let mut req = client.post(url).json(&json!({ "password": password }));
            if proxied {
                req = req.header("x-forwarded-for", "198.51.100.23");
            }
            req.send().await.unwrap().status().as_u16()
        }
    };
    // Direct loopback never locks: the operator cannot DoS their own
    // login from the same machine (verify concurrency still bounds it).
    for _ in 0..5 {
        assert_eq!(attempt("wrong", false).await, 401);
    }
    assert_eq!(attempt("CHANGEME", false).await, 200);
    // The proxied/remote lane still locks after repeated failures,
    // and even the right password is refused while locked out.
    for _ in 0..5 {
        assert_eq!(attempt("wrong", true).await, 401);
    }
    assert_eq!(attempt("CHANGEME", true).await, 429);
}
