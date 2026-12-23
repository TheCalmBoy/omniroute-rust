//! Search executors + generic OAuth refresh, against a local mock
//! upstream. No real provider keys.

use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: String,
    authorization: Option<String>,
    x_api_key: Option<String>,
    x_subscription_token: Option<String>,
    body: Value,
    raw_body: String,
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
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let query = req.uri().query().unwrap_or_default().to_string();
        let pick = |headers: &axum::http::HeaderMap, name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let authorization = pick(req.headers(), "authorization");
        let x_api_key = pick(req.headers(), "x-api-key");
        let x_subscription_token = pick(req.headers(), "x-subscription-token");
        let bytes = axum::body::to_bytes(req.into_body(), 1_000_000)
            .await
            .unwrap_or_default();
        let raw_body = String::from_utf8_lossy(&bytes).to_string();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        seen.lock().unwrap().push(Seen {
            method,
            path: path.clone(),
            query,
            authorization: authorization.clone(),
            x_api_key,
            x_subscription_token,
            body: body.clone(),
            raw_body: raw_body.clone(),
        });

        let (status, payload): (u16, Value) = match path.as_str() {
            "/tavily/search" => {
                if body.get("foo").is_some() {
                    // Provider-native body relayed by the legacy path.
                    (200, json!({"native": "tavily"}))
                } else {
                    (429, json!({"detail": "quota"}))
                }
            }
            "/exa/search" => (
                200,
                json!({"results": [{
                    "title": "Exa hit",
                    "url": "https://exa.example/a",
                    "highlights": ["relevant excerpt"],
                    "score": 0.87,
                    "publishedDate": "2026-01-02"
                }]}),
            ),
            "/brave/web/search" => (
                200,
                json!({"web": {"results": [{
                    "title": "Brave hit",
                    "url": "https://brave.example/b",
                    "description": "a <strong>brave</strong> snippet"
                }]}}),
            ),
            "/serper/search" => (
                200,
                json!({"organic": [{
                    "title": "Serper hit",
                    "link": "https://serper.example/c",
                    "snippet": "serper snippet",
                    "date": "2026-01-03"
                }]}),
            ),
            "/compat/search" => (200, json!({"native": true})),
            "/oauth/token" => {
                // Slow enough that concurrent refreshes would stampede
                // without single-flight.
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                if raw_body.contains("refresh_token=bad-refresh") {
                    (400, json!({"error": "invalid_grant"}))
                } else if raw_body.contains("refresh_token=stale-refresh") {
                    (
                        200,
                        json!({"access_token": "refreshed-access",
                               "refresh_token": "rotated-refresh",
                               "expires_in": 3600}),
                    )
                } else {
                    (
                        200,
                        json!({"access_token": "new-access",
                               "refresh_token": "new-refresh",
                               "expires_in": 3600}),
                    )
                }
            }
            _ if path.ends_with("/chat/completions") => {
                if authorization.as_deref() == Some("Bearer stale-access") {
                    (401, json!({"error": {"message": "expired"}}))
                } else {
                    (
                        200,
                        json!({
                            "id": "chatcmpl-mock",
                            "object": "chat.completion",
                            "created": 0,
                            "model": "mock-model",
                            "choices": [{
                                "index": 0,
                                "message": {"role": "assistant", "content": "hi"},
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1,
                                      "total_tokens": 2}
                        }),
                    )
                }
            }
            _ if path.ends_with("/models") => {
                (200, json!({"data": [{"id": "mock-model"}]}))
            }
            _ => (404, json!({"error": "mock: unknown path"})),
        };
        (
            axum::http::StatusCode::from_u16(status).unwrap(),
            axum::Json(payload),
        )
            .into_response()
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

fn hits(seen: &SeenLog, path: &str) -> Vec<Seen> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| s.path == path || s.path.ends_with(path))
        .cloned()
        .collect()
}

#[tokio::test]
async fn search_translation_failover_allowlist_and_back_compat() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // Configure search connections through the management API.
    for (provider, base, key) in [
        ("tavily", format!("{mock}/tavily"), "k-tavily"),
        ("exa", format!("{mock}/exa"), "k-exa"),
        ("brave", format!("{mock}/brave"), "k-brave"),
        ("serper", format!("{mock}/serper"), "k-serper"),
        ("mocksearch", format!("{mock}/compat"), "k-compat"),
    ] {
        let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
            .json(&json!({"provider": provider, "baseUrl": base, "apiKey": key, "allowInternal": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201, "create {provider}");
    }
    // Unknown search tag is rejected at write time.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({"provider": "openai-compatible-x", "searchProvider": "bogus"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown searchProvider rejected");

    // search/auto: tavily 429s, exa answers; shape is normalized.
    let r = mgmt(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "search/auto", "query": "rust gateway", "max_results": 5}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["object"], "search");
    assert_eq!(v["provider"], "exa");
    assert_eq!(v["model"], "exa/search");
    assert_eq!(v["results"][0]["title"], "Exa hit");
    assert_eq!(v["results"][0]["url"], "https://exa.example/a");
    assert_eq!(v["results"][0]["snippet"], "relevant excerpt");
    assert_eq!(v["results"][0]["score"], 0.87);

    let tavily = hits(&seen, "/tavily/search");
    assert_eq!(tavily.len(), 1);
    assert_eq!(tavily[0].authorization.as_deref(), Some("Bearer k-tavily"));
    assert_eq!(tavily[0].body["query"], "rust gateway");
    assert_eq!(tavily[0].body["max_results"], 5);
    let exa = hits(&seen, "/exa/search");
    assert_eq!(exa.len(), 1);
    assert_eq!(exa[0].x_api_key.as_deref(), Some("k-exa"));
    assert_eq!(exa[0].body["numResults"], 5);

    // Explicit brave: GET with subscription-token header, markup stripped.
    let r = mgmt(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "brave/search", "query": "hello world", "count": 3}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["provider"], "brave");
    assert_eq!(v["results"][0]["snippet"], "a brave snippet");
    let brave = hits(&seen, "/brave/web/search");
    assert_eq!(brave[0].method, "GET");
    assert_eq!(brave[0].x_subscription_token.as_deref(), Some("k-brave"));
    assert!(brave[0].query.contains("q=hello%20world"), "{}", brave[0].query);
    assert!(brave[0].query.contains("count=3"), "{}", brave[0].query);

    // Explicit serper: q/num translation, link -> url.
    let r = mgmt(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "serper/search", "query": "q2", "max_results": 2,
                      "country": "DE", "freshness": "week"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["results"][0]["url"], "https://serper.example/c");
    let serper = hits(&seen, "/serper/search");
    assert_eq!(serper[0].x_api_key.as_deref(), Some("k-serper"));
    assert_eq!(serper[0].body["q"], "q2");
    assert_eq!(serper[0].body["num"], 2);
    assert_eq!(serper[0].body["gl"], "de");
    assert_eq!(serper[0].body["tbs"], "qdr:w");

    // Unknown provider keeps the legacy passthrough, verbatim —
    // including provider-native fields the normalized shape does not
    // know (validating them here 400'd working legacy clients).
    let r = mgmt(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "mocksearch/whatever", "query": "x",
                      "native_filter": {"depth": 3}, "freshness": "hour"}))
        .send()
        .await
        .unwrap();
    let status = r.status();
    let text = r.text().await.unwrap();
    assert_eq!(status, 200, "legacy passthrough: {text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["native"], true);
    let compat = hits(&seen, "/compat/search");
    assert_eq!(compat[0].body["native_filter"]["depth"], 3);
    assert_eq!(compat[0].body["freshness"], "hour");

    // Query-less body to a search provider also keeps passthrough.
    let r = mgmt(client.post(format!("{gw}/v1/search")))
        .json(&json!({"model": "tavily/search", "foo": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["native"], "tavily");

    // Restricted key: search/auto is denied whole when any roster
    // member is outside the allowlist (Pedro deny-whole, never
    // silently narrowed); explicit admitted provider still works,
    // explicit unadmitted provider is refused before dispatch.
    let restricted = state.api_keys.create(
        "scoped",
        "default",
        Some("restricted"),
        vec!["exa/search".to_string()],
        Vec::new(),
        false,
        false,
        false,
        None,
        None,
        false,
        None,
    );
    let tavily_before = hits(&seen, "/tavily/search").len();
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "search/auto", "query": "scoped"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "search/auto denied whole for scoped key");
    assert_eq!(
        hits(&seen, "/tavily/search").len(),
        tavily_before,
        "restricted key must not dispatch to unadmitted tavily"
    );
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "exa/search", "query": "scoped"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "explicit admitted provider works");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["provider"], "exa");
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth(&restricted.key)
        .json(&json!({"model": "tavily/search", "query": "scoped"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "explicit unadmitted provider refused");

    // Bare `auto` names a chat model, never the search route: it
    // must not waive deny-whole for the roster (body or header).
    let bare_auto = state.api_keys.create(
        "bare-auto",
        "default",
        Some("restricted"),
        vec!["auto".to_string()],
        Vec::new(),
        false,
        false,
        false,
        None,
        None,
        false,
        None,
    );
    for model in ["search/auto", "search"] {
        let r = client
            .post(format!("{gw}/v1/search"))
            .bearer_auth(&bare_auto.key)
            .json(&json!({"model": model, "query": "scoped"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "bare auto must not admit {model}");
    }
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth(&bare_auto.key)
        .header("x-omniroute-provider", "search")
        .json(&json!({"query": "scoped"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        403,
        "bare auto must not admit header search route"
    );
    // An exact route grant still intersects the provider list.
    let route_scoped = state
        .api_keys
        .try_create_scoped(
            "route-scoped",
            "default",
            Some("restricted"),
            vec!["search/*".to_string()],
            Vec::new(),
            vec!["exa".to_string()],
            false,
            false,
            false,
            None,
            None,
            false,
            None,
        )
        .unwrap();
    let r = client
        .post(format!("{gw}/v1/search"))
        .bearer_auth(&route_scoped.key)
        .json(&json!({"model": "search/auto", "query": "scoped"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "search/* still provider-intersected");

    // Unauthenticated search is refused.
    let r = client
        .post(format!("{gw}/v1/search"))
        .json(&json!({"model": "search/auto", "query": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn generic_oauth_refresh_rotation_single_flight_and_recovery() {
    let (mock, seen) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn_gateway(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    // A generic OAuth connection: no API key, refresh token + token
    // endpoint metadata, access token already expired.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({
            "id": "conn-oauth",
            "provider": "openai-compatible-oauth",
            "baseUrl": format!("{mock}/compat"),
            "allowInternal": true,
            "allowInternalTokenUrl": true,
            "models": ["mock-model"],
            "oauth": {
                "access_token": "old-access",
                "refresh_token": "old-refresh",
                "expires_at": now_ms - 1000,
                "providerSpecificData": {
                    "tokenUrl": format!("{mock}/oauth/token"),
                    "clientId": "client-1",
                    "clientSecret": "secret-1"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "create oauth connection");
    let v: Value = r.json().await.unwrap();
    // Status is exposed, secrets are not.
    assert_eq!(v["connection"]["oauth"]["hasRefreshToken"], true);
    assert!(!v.to_string().contains("secret-1"), "{v}");
    assert!(!v.to_string().contains("old-refresh"), "{v}");

    let chat = |client: reqwest::Client, gw: String| async move {
        client
            .post(format!("{gw}/v1/chat/completions"))
            .bearer_auth("test-key")
            .json(&json!({
                "model": "openai-compatible-oauth/mock-model",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap()
    };

    // Concurrent requests on an expired token: exactly one refresh.
    let mut joins = Vec::new();
    for _ in 0..8 {
        joins.push(tokio::spawn(chat(client.clone(), gw.clone())));
    }
    for join in joins {
        let r = join.await.unwrap();
        let status = r.status();
        let text = r.text().await.unwrap();
        assert_eq!(status, 200, "concurrent chat: {text}");
    }
    let token_hits = hits(&seen, "/oauth/token");
    assert_eq!(token_hits.len(), 1, "single-flight refresh: {token_hits:?}");
    assert!(token_hits[0].raw_body.contains("grant_type=refresh_token"));
    assert!(token_hits[0].raw_body.contains("refresh_token=old-refresh"));
    assert!(token_hits[0].raw_body.contains("client_id=client-1"));
    assert!(token_hits[0].raw_body.contains("client_secret=secret-1"));
    let chat_hits = hits(&seen, "/chat/completions");
    assert!(chat_hits
        .iter()
        .all(|h| h.authorization.as_deref() == Some("Bearer new-access")));

    // Rotated refresh token persisted to disk.
    let stored = std::fs::read_to_string(dir.path().join("provider-connections.json"))
        .unwrap();
    assert!(stored.contains("new-refresh"), "rotation persisted");
    assert!(!stored.contains("old-refresh"), "old refresh replaced");

    // Expiry skew: a token expiring inside the skew window refreshes
    // before use instead of being sent to die.
    let r = mgmt(client.patch(format!("{gw}/v1/provider-connections/conn-oauth")))
        .json(&json!({"oauth": {"expires_at": now_ms + 30_000}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = chat(client.clone(), gw.clone()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(hits(&seen, "/oauth/token").len(), 2, "skew refresh");

    // 401 rejection: refresh once with the rejected token, retry once.
    let r = mgmt(client.patch(format!("{gw}/v1/provider-connections/conn-oauth")))
        .json(&json!({"oauth": {
            "access_token": "stale-access",
            "refresh_token": "stale-refresh",
            "expires_at": now_ms + 3_600_000
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let chat_before = hits(&seen, "/chat/completions").len();
    let r = chat(client.clone(), gw.clone()).await;
    assert_eq!(r.status(), 200, "401 refresh-and-retry");
    let chat_hits = hits(&seen, "/chat/completions");
    assert_eq!(chat_hits.len(), chat_before + 2, "one rejection + one retry");
    assert_eq!(
        chat_hits.last().unwrap().authorization.as_deref(),
        Some("Bearer refreshed-access")
    );

    // Refresh failure surfaces (no dispatch with the dead token, no
    // retry loop) and does not lock the account out: fixing the
    // refresh token makes the next request work.
    let r = mgmt(client.patch(format!("{gw}/v1/provider-connections/conn-oauth")))
        .json(&json!({"oauth": {
            "access_token": "dead-access",
            "refresh_token": "bad-refresh",
            "expires_at": now_ms - 1000
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let chat_before = hits(&seen, "/chat/completions").len();
    let token_before = hits(&seen, "/oauth/token").len();
    let r = chat(client.clone(), gw.clone()).await;
    assert_ne!(r.status(), 200, "refresh failure surfaces");
    assert_eq!(
        hits(&seen, "/chat/completions").len(),
        chat_before,
        "no dispatch with a dead token"
    );
    assert_eq!(
        hits(&seen, "/oauth/token").len(),
        token_before + 1,
        "exactly one refresh attempt, no loop"
    );

    // Recovery, this time with HTTP Basic client auth.
    let r = mgmt(client.patch(format!("{gw}/v1/provider-connections/conn-oauth")))
        .json(&json!({"oauth": {
            "refresh_token": "good-refresh",
            "providerSpecificData": {"tokenAuthMethod": "basic"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = chat(client.clone(), gw.clone()).await;
    let status = r.status();
    let text = r.text().await.unwrap();
    assert_eq!(status, 200, "recovery after refresh failure: {text}");
    let token_hits = hits(&seen, "/oauth/token");
    let last = token_hits.last().unwrap();
    // base64("client-1:secret-1")
    assert_eq!(
        last.authorization.as_deref(),
        Some("Basic Y2xpZW50LTE6c2VjcmV0LTE=")
    );
    assert!(
        !last.raw_body.contains("client_secret"),
        "basic auth keeps the secret out of the body: {}",
        last.raw_body
    );
}
