//! Ledger P0 surface: proxy distribute-by-id, masked proxy_url refusal,
//! combo duplicate-step metadata + probe restrictions, filtered backup.
//! Real router over loopback; every write lands in a temp dir.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

struct Gateway {
    base: String,
    dir: tempfile::TempDir,
    state: Arc<AppState>,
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
    let app = omniroute_rust::server::build_router(state.clone());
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
        dir,
        state,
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
        let text = resp.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, value)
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

    async fn make_proxy(&self, token: &str, id: &str, url: &str) {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/v1/proxies",
                Some(token),
                Some(json!({ "id": id, "kind": "http", "url": url })),
            )
            .await;
        assert_eq!(status, 201, "{body}");
        assert!(!body.to_string().contains("canary"), "masked view: {body}");
    }

    async fn make_conn(&self, token: &str, id: &str, enabled: bool) {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/v1/provider-connections",
                Some(token),
                Some(json!({
                    "id": id,
                    "provider": "openai",
                    "name": id,
                    "api_key": "sk-test",
                    "baseUrl": "http://127.0.0.1:9/v1",
                    "allowInternal": true,
                    "enabled": enabled,
                })),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }
}

#[tokio::test]
async fn distribute_by_id_stores_real_url_and_masked_patch_is_refused() {
    let gw = spawn().await;
    let token = gw.login().await;
    gw.make_proxy(&token, "proxy-a", "http://user:canary-a@127.0.0.1:3128")
        .await;
    gw.make_proxy(&token, "proxy-b", "http://user:canary-b@127.0.0.1:3129")
        .await;
    for id in ["conn-1", "conn-2", "conn-3"] {
        gw.make_conn(&token, id, false).await;
    }

    // Unknown ids fail before anything is written.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/proxies/distribute",
            Some(&token),
            Some(json!({ "connection_ids": ["conn-1"], "proxy_ids": ["proxy-nope"] })),
        )
        .await;
    assert_eq!(status, 404, "{body}");

    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/proxies/distribute",
            Some(&token),
            Some(json!({
                "connection_ids": ["conn-1", "conn-2", "conn-3"],
                "proxy_ids": ["proxy-a", "proxy-b"],
                "rotate": true,
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["assigned"], 3);
    let assigned: Vec<&str> = body["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["proxy_id"].as_str().unwrap())
        .collect();
    assert_eq!(assigned, ["proxy-a", "proxy-b", "proxy-a"]);
    assert!(
        !body.to_string().contains("canary"),
        "response must stay masked: {body}"
    );

    // The stored document carries the real dial URLs, resolved server-side.
    let stored = std::fs::read_to_string(
        gw.dir.path().join("provider-connections.json"),
    )
    .unwrap();
    assert!(stored.contains("canary-a"), "{stored}");
    assert!(stored.contains("canary-b"), "{stored}");

    // PATCHing a masked display value back is refused, stored value intact.
    for masked in [
        "http://user:****@127.0.0.1:3128",
        "http://127.0.*.*:3128",
        "http://p***.example.com:3128",
    ] {
        let (status, body) = gw
            .call(
                reqwest::Method::PATCH,
                "/v1/provider-connections/conn-1",
                Some(&token),
                Some(json!({ "proxy_url": masked })),
            )
            .await;
        assert_eq!(status, 400, "{masked}: {body}");
    }
    let stored = std::fs::read_to_string(
        gw.dir.path().join("provider-connections.json"),
    )
    .unwrap();
    assert!(stored.contains("canary-a"), "unchanged after refused PATCH");
}

#[tokio::test]
async fn combo_probe_honours_pin_subset_quota_and_duplicate_metadata() {
    let gw = spawn().await;
    let token = gw.login().await;
    gw.make_conn(&token, "conn-1", true).await;
    gw.make_conn(&token, "conn-2", false).await;

    let combo = json!({
        "name": "dup-test",
        "strategy": "priority",
        "targets": [
            { "target": "openai/gpt-4o-mini", "label": "first", "connection_id": "conn-1" },
            { "target": "openai/gpt-4o-mini", "label": "second", "allowed_connection_ids": ["conn-2"] },
            { "target": "openai/gpt-4o-mini", "label": "reserve", "fallback_only_on_quota_exhaustion": true },
        ],
    });

    // Dry-run: duplicate steps keep positional metadata.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/combos/test",
            Some(&token),
            Some(json!({ "combo": combo })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let candidates = body["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 3, "{body}");
    assert_eq!(candidates[0]["label"], "first");
    assert_eq!(candidates[0]["pinnedConnectionId"], "conn-1");
    assert_eq!(candidates[1]["label"], "second");
    assert_eq!(candidates[1]["allowedConnectionIds"], json!(["conn-2"]));
    assert_eq!(candidates[2]["quotaOnly"], true);

    // Exhaust conn-1's quota: the pinned probe must skip, not dispatch;
    // the subset step's only account is disabled; the reserve is held.
    let mut limits = omniroute_rust::router::quota::QuotaLimits::default();
    limits.accounts.insert(
        "conn-1".to_string(),
        omniroute_rust::router::quota::LimitSet {
            rpm: Some(1),
            ..Default::default()
        },
    );
    gw.state.quota.set_limits(limits);
    let permit = gw
        .state
        .quota
        .try_acquire("openai", "conn-1", omniroute_rust::router::quota::now_ms())
        .expect("first acquire allowed");
    drop(permit);

    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/combos/test",
            Some(&token),
            Some(json!({ "combo": combo, "execute": true })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let candidates = body["candidates"].as_array().unwrap();
    assert_eq!(candidates[0]["tested"], false, "{body}");
    assert_eq!(candidates[0]["skipped"], true);
    assert!(
        candidates[0]["attempts"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("quota exhausted"),
        "{body}"
    );
    assert_eq!(candidates[1]["tested"], false, "{body}");
    assert_eq!(candidates[1]["accountsAvailable"], 0);
    assert_eq!(candidates[2]["tested"], false, "{body}");
    assert_eq!(body["summary"]["skipped"], 3, "{body}");
    assert_eq!(body["summary"]["total"], 0, "{body}");
}

#[tokio::test]
async fn backup_filter_is_server_side_and_typo_fails_closed() {
    let gw = spawn().await;
    let token = gw.login().await;
    std::fs::write(
        gw.dir.path().join("provider-connections.json"),
        r#"[{"id":"c1","provider":"openai","api_key":"canary-secret","enabled":true}]"#,
    )
    .unwrap();
    std::fs::write(gw.dir.path().join("settings.json"), r#"{"updated_at_ms":5}"#).unwrap();

    // Typo'd filter name: 400, never a silent full export.
    let (status, body) = gw
        .call(
            reqwest::Method::GET,
            "/v1/backup/export?full=1&document=settings.json",
            Some(&token),
            None,
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert!(!body.to_string().contains("canary-secret"));

    // Snapshot created full, downloaded filtered: unselected secret and
    // history stay server-side.
    let (status, body) = gw
        .call(reqwest::Method::PUT, "/v1/backup?full=1", Some(&token), None)
        .await;
    assert_eq!(status, 201, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    let (status, body) = gw
        .call(
            reqwest::Method::GET,
            &format!("/v1/backup/{id}?full=1&documents=settings.json"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains("canary-secret"), "{body}");
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
    assert!(body.get("history_db").is_none(), "{body}");

    let (status, _) = gw
        .call(
            reqwest::Method::GET,
            &format!("/v1/backup/{id}?documents=mystery.json"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn distribute_only_hands_out_alive_proxies_and_names_skips() {
    let gw = spawn().await;
    let token = gw.login().await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // One dead (last verdict failed), one recently ok, one never tested.
    for (id, url, extra) in [
        (
            "proxy-dead",
            "http://user:canary-dead@127.0.0.1:3128",
            json!({ "last_error": "connection refused" }),
        ),
        (
            "proxy-alive",
            "http://user:canary-alive@127.0.0.1:3129",
            json!({ "last_ok_ms": now_ms }),
        ),
        ("proxy-untested", "http://user:canary-new@127.0.0.1:3130", json!({})),
    ] {
        let mut body = json!({ "id": id, "kind": "http", "url": url });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (status, resp) = gw
            .call(reqwest::Method::POST, "/v1/proxies", Some(&token), Some(body))
            .await;
        assert_eq!(status, 201, "{resp}");
    }
    for id in ["conn-1", "conn-2"] {
        gw.make_conn(&token, id, true).await;
    }

    // Pool distribute: only the recently-ok exit is handed out; the dead
    // and untested ones are skipped and counted in the response.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/proxies/distribute",
            Some(&token),
            Some(json!({ "connection_ids": ["conn-1", "conn-2"], "rotate": true })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["selection"], "recently_ok");
    assert_eq!(body["skipped"]["total"], 2);
    assert_eq!(body["skipped"]["dead"], 1);
    assert_eq!(body["skipped"]["untested"], 1);
    let assigned: Vec<&str> = body["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["proxy_id"].as_str().unwrap())
        .collect();
    assert_eq!(assigned, ["proxy-alive", "proxy-alive"]);

    // Naming only a dead proxy is an honest error, nothing assigned.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/proxies/distribute",
            Some(&token),
            Some(json!({ "connection_ids": ["conn-1"], "proxy_ids": ["proxy-dead"] })),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    let message = body.to_string();
    assert!(message.contains("no alive proxies"), "{body}");
    assert!(message.contains("1 dead"), "{body}");
    let stored = std::fs::read_to_string(gw.dir.path().join("provider-connections.json")).unwrap();
    assert!(!stored.contains("canary-dead"), "dead exit never assigned: {stored}");
    assert!(stored.contains("canary-alive"), "{stored}");

    // No recently-ok candidate named: the untested exit is used (not known
    // dead), the dead one still skipped, and the fallback is named.
    let (status, body) = gw
        .call(
            reqwest::Method::POST,
            "/v1/proxies/distribute",
            Some(&token),
            Some(json!({
                "connection_ids": ["conn-1"],
                "proxy_ids": ["proxy-untested", "proxy-dead"],
            })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["selection"], "not_known_dead");
    assert_eq!(body["skipped"]["dead"], 1);
    assert_eq!(body["assignments"][0]["proxy_id"], "proxy-untested");
}
