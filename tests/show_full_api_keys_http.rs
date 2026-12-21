//! Show-full-API-keys setting, end to end over the real router:
//! masked by default, enabling needs an operator session, and even
//! when on, only an operator session receives full keys.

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

async fn listed_key(gw: &Gateway, bearer: &str) -> Value {
    let body: Value = reqwest::Client::new()
        .get(format!("{}/v1/provider-connections", gw.base))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    body["connections"][0].clone()
}

#[tokio::test]
async fn full_keys_need_the_setting_and_an_operator_session() {
    let gw = spawn().await;
    let token = login(&gw).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{}/v1/provider-connections", gw.base))
        .bearer_auth(&token)
        .json(&json!({
            "id": "or-1", "provider": "openrouter", "name": "main",
            "api_key": "sk-or-full-secret-value", "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{:?}", resp.text().await);

    // Default: masked even for the operator.
    let conn = listed_key(&gw, &token).await;
    assert_ne!(conn["api_key"], "sk-or-full-secret-value");
    assert_eq!(conn["apiKeyFull"], false);

    // The master key cannot turn the setting on.
    let resp = client
        .patch(format!("{}/v1/settings", gw.base))
        .bearer_auth("master-test-key")
        .json(&json!({ "security": { "show_full_api_keys": true } }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert_eq!(listed_key(&gw, &token).await["apiKeyFull"], false);

    // The operator can; then the operator list carries the full key.
    let resp = client
        .patch(format!("{}/v1/settings", gw.base))
        .bearer_auth(&token)
        .json(&json!({ "security": { "show_full_api_keys": true } }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{:?}", resp.text().await);
    let conn = listed_key(&gw, &token).await;
    assert_eq!(conn["api_key"], "sk-or-full-secret-value");
    assert_eq!(conn["apiKeyFull"], true);

    // The master key still sees only the masked value.
    let conn = listed_key(&gw, "master-test-key").await;
    assert_ne!(conn["api_key"], "sk-or-full-secret-value");
    assert_eq!(conn["apiKeyFull"], false);

    // Turning it back off masks again immediately.
    let resp = client
        .patch(format!("{}/v1/settings", gw.base))
        .bearer_auth(&token)
        .json(&json!({ "security": { "show_full_api_keys": false } }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(listed_key(&gw, &token).await["apiKeyFull"], false);
}
