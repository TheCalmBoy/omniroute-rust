//! Real-user swarm regressions (providers/accounts): deleting one
//! account must not unregister its dynamic provider while siblings
//! remain, PATCH accepts the camelCase aliases create accepts, and a
//! blank api_type clears instead of storing "".

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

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
        ..Default::default()
    };
    let state = Arc::new(AppState::new(config));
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
    async fn call(&self, method: reqwest::Method, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = reqwest::Client::new()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn login(&self) -> String {
        let resp = reqwest::Client::new()
            .post(format!("{}/v1/auth/login", self.base))
            .json(&json!({ "password": "CHANGEME" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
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

    async fn make_account(&self, token: &str, id: &str) {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/v1/provider-connections",
                token,
                Some(json!({
                    "id": id,
                    "provider": "mockgw",
                    "custom_kind": "openai",
                    "name": id,
                    "api_key": "sk-test",
                    "base_url": "http://127.0.0.1:9/v1",
                    "allowInternal": true,
                    "models": ["alpha-1"],
                    "enabled": true,
                })),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }

    async fn model_ids(&self, token: &str) -> Vec<String> {
        let (status, body) = self.call(reqwest::Method::GET, "/v1/models", token, None).await;
        assert_eq!(status, 200, "{body}");
        body["data"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn deleting_one_account_keeps_siblings_routable() {
    let gw = spawn().await;
    let token = gw.login().await;
    gw.make_account(&token, "conn-a").await;
    gw.make_account(&token, "conn-b").await;
    assert!(
        gw.model_ids(&token).await.iter().any(|m| m == "mockgw/alpha-1"),
        "custom provider model routable before delete"
    );

    let (status, body) = gw
        .call(reqwest::Method::DELETE, "/v1/provider-connections/conn-b", &token, None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        gw.model_ids(&token).await.iter().any(|m| m == "mockgw/alpha-1"),
        "sibling account must stay routable after deleting one account"
    );

    // Deleting the last account does unregister the dynamic provider.
    let (status, _) = gw
        .call(reqwest::Method::DELETE, "/v1/provider-connections/conn-a", &token, None)
        .await;
    assert_eq!(status, 200);
    assert!(
        !gw.model_ids(&token).await.iter().any(|m| m.starts_with("mockgw/")),
        "provider unregisters once its last account is gone"
    );
}

#[tokio::test]
async fn patch_accepts_camel_aliases_and_blank_api_type_clears() {
    let gw = spawn().await;
    let token = gw.login().await;
    gw.make_account(&token, "conn-a").await;

    let (status, body) = gw
        .call(
            reqwest::Method::PATCH,
            "/v1/provider-connections/conn-a",
            &token,
            Some(json!({ "apiKey": "sk-rotated", "apiType": "responses", "base_url": "http://127.0.0.1:10/v1", "allowInternal": true })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let conn = &body["connection"];
    assert_eq!(conn["apiType"], "responses", "{body}");
    assert_eq!(conn["baseUrl"], "http://127.0.0.1:10/v1", "{body}");
    assert!(
        conn["api_key"].as_str().unwrap_or_default().contains("ated"),
        "camelCase apiKey must rotate the key: {body}"
    );

    let (status, body) = gw
        .call(
            reqwest::Method::PATCH,
            "/v1/provider-connections/conn-a",
            &token,
            Some(json!({ "api_type": "" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body["connection"]["apiType"].is_null(), "blank api_type clears: {body}");
}

#[tokio::test]
async fn concurrent_account_creates_all_survive() {
    // Background model syncs upsert while accounts are being added;
    // the store must not lose concurrently created rows.
    let gw = spawn().await;
    let token = gw.login().await;
    let mut handles = Vec::new();
    for i in 0..24 {
        let base = gw.base.clone();
        let token = token.clone();
        handles.push(tokio::spawn(async move {
            let resp = reqwest::Client::new()
                .post(format!("{base}/v1/provider-connections"))
                .bearer_auth(token)
                .json(&json!({
                    "id": format!("conn-{i}"),
                    "provider": "mockgw",
                    "custom_kind": "openai",
                    "name": format!("acct {i}"),
                    "api_key": "sk-test",
                    "base_url": "http://127.0.0.1:9/v1",
                    "allowInternal": true,
                    "models": ["alpha-1"],
                    "enabled": true,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 201);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let (status, body) = gw
        .call(reqwest::Method::GET, "/v1/provider-connections", &token, None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["connections"].as_array().map(|c| c.len()),
        Some(24),
        "every concurrently created account survives: {body}"
    );
}
