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

    async fn login(&self, password: &str) -> (u16, Value) {
        self.call(
            reqwest::Method::POST,
            "/v1/auth/login",
            None,
            Some(json!({ "password": password })),
        )
        .await
    }
}

#[tokio::test]
async fn failed_logins_lock_the_address_out() {
    let gw = spawn().await;
    for attempt in 1..=5 {
        let (status, _) = gw.login("wrong-password").await;
        assert_eq!(status, 401, "attempt {attempt}");
    }
    // The limiter must actually be fed: even the correct password is now
    // refused for the lock window.
    let (status, _) = gw.login("CHANGEME").await;
    assert_eq!(status, 429, "correct password refused while locked out");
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
    let session = body["token"].as_str().unwrap().to_string();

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
    let keeper = first["token"].as_str().unwrap().to_string();
    let other = second["token"].as_str().unwrap().to_string();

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
