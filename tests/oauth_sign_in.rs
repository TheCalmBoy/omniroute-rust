//! OAuth sign-in (authorization-code + PKCE) end to end over the real
//! router, against a mock token endpoint. Synthetic credentials only;
//! the mock verifies the PKCE verifier against the challenge the
//! gateway put in the authorize URL, like a real provider would.

use axum::{routing::post, Json, Router};
use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct MockToken {
    forms: Arc<Mutex<Vec<String>>>,
}

async fn token(
    axum::extract::State(mock): axum::extract::State<MockToken>,
    body: String,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    mock.forms.lock().unwrap().push(body.clone());
    if body.contains("code=slow-code") {
        // Hold the exchange open so a test can move the connection
        // across the operator-tier boundary mid-dispatch.
        tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    }
    if body.contains("code=bad-code") {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }
    Json(json!({
        "access_token": "signed-in-access",
        "refresh_token": "signed-in-refresh",
        "expires_in": 3600
    }))
    .into_response()
}

struct Gateway {
    base: String,
    session: String,
    mock: MockToken,
    idp_base: String,
    _dir: tempfile::TempDir,
}

async fn spawn() -> Gateway {
    // Mock identity provider (token endpoint only; the authorize leg
    // is a browser navigation the test simulates by calling back).
    let mock = MockToken::default();
    let idp = Router::new()
        .route("/token", post(token))
        .with_state(mock.clone());
    let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let idp_base = format!("http://{}", idp_listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(idp_listener, idp).await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        port,
        ..Default::default()
    };
    let state = Arc::new(AppState::new(config));
    let app = omniroute_rust::server::build_router(state);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/auth/login"))
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let session = resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("login sets the session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("omniroute_session=")
        .unwrap()
        .to_string();

    // A generic OAuth connection: operator-registered client against
    // the mock IdP. Internal URLs are explicit opt-ins, as in prod.
    let resp = client
        .post(format!("{base}/v1/provider-connections"))
        .bearer_auth(&session)
        .json(&json!({
            "id": "oauth-acct",
            "provider": "openai-compatible-example",
            "name": "OAuth example",
            "baseUrl": format!("{idp_base}/v1"),
            "allowInternal": true,
            "allowInternalTokenUrl": true,
            "models": ["example-model"],
            "oauth": { "providerSpecificData": {
                "authorizeUrl": format!("{idp_base}/authorize"),
                "tokenUrl": format!("{idp_base}/token"),
                "clientId": "test-client",
                "scope": "openid offline_access"
            }}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "{}", resp.text().await.unwrap());
    Gateway {
        base,
        session,
        mock,
        idp_base,
        _dir: dir,
    }
}

/// Another OAuth connection against the same mock IdP, for tests
/// that need several connections with pending flows at once.
async fn create_oauth_connection(gw: &Gateway, id: &str) {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/provider-connections", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({
            "id": id,
            "provider": "openai-compatible-example",
            "name": format!("OAuth example {id}"),
            "baseUrl": format!("{}/v1", gw.idp_base),
            "allowInternal": true,
            "allowInternalTokenUrl": true,
            "models": ["example-model"],
            "oauth": { "providerSpecificData": {
                "authorizeUrl": format!("{}/authorize", gw.idp_base),
                "tokenUrl": format!("{}/token", gw.idp_base),
                "clientId": "test-client",
                "scope": "openid offline_access"
            }}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "{}", resp.text().await.unwrap());
}

/// Start sign-in without asserting success: `(status, body)` for
/// bound/concurrency tests where some starts must be refused.
/// Takes owned strings so concurrent tasks can each hold a copy.
async fn start_status(base: String, session: String, connection_id: String) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/oauth/start"))
        .bearer_auth(&session)
        .json(&json!({ "connectionId": connection_id }))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.text().await.unwrap())
}

fn query_param(url: &str, key: &str) -> String {
    let query = url.split('?').nth(1).expect("authorize URL has a query");
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return omniroute_rust::percent_decode(v, true);
            }
        }
    }
    panic!("{key} missing from {url}");
}

async fn start(gw: &Gateway) -> Value {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/oauth/start", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // The authorize URL carries the single-use state capability, so
    // the POST response must not be cacheable.
    assert_eq!(resp.headers()["cache-control"], "no-store");
    resp.json().await.unwrap()
}

async fn status(gw: &Gateway) -> Value {
    let resp = reqwest::Client::new()
        .get(format!(
            "{}/v1/oauth/status?connectionId=oauth-acct",
            gw.base
        ))
        .bearer_auth(&gw.session)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

#[tokio::test]
async fn sign_in_flow_exchanges_code_with_pkce_and_stores_tokens() {
    let gw = spawn().await;
    let client = reqwest::Client::new();

    // Start is management-gated.
    let resp = client
        .post(format!("{}/v1/oauth/start", gw.base))
        .json(&json!({ "connectionId": "oauth-acct" }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_client_error(), "{}", resp.status());

    let started = start(&gw).await;
    let authorize_url = started["authorizeUrl"].as_str().unwrap();
    assert!(authorize_url.contains("/authorize?"));
    assert_eq!(query_param(authorize_url, "response_type"), "code");
    assert_eq!(query_param(authorize_url, "client_id"), "test-client");
    assert_eq!(query_param(authorize_url, "code_challenge_method"), "S256");
    let redirect_uri = started["redirectUri"].as_str().unwrap();
    assert_eq!(redirect_uri, format!("{}/v1/oauth/callback", gw.base));
    assert_eq!(query_param(authorize_url, "redirect_uri"), redirect_uri);
    let flow_state = query_param(authorize_url, "state");
    let challenge = query_param(authorize_url, "code_challenge");
    assert_eq!(status(&gw).await["pending"], true);

    // A forged state stores nothing and does not consume the real flow.
    let resp = client
        .get(format!(
            "{}/v1/oauth/callback?code=auth-code&state=forged",
            gw.base
        ))
        .send()
        .await
        .unwrap();
    assert!(resp.text().await.unwrap().contains("did not complete"));
    let st = status(&gw).await;
    assert_eq!(st["pending"], true);
    assert_eq!(st["hasAccessToken"], false);

    // The real callback exchanges the code and stores the tokens.
    let resp = client
        .get(format!(
            "{}/v1/oauth/callback?code=auth-code&state={flow_state}",
            gw.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.text().await.unwrap().contains("Signed in"));
    let st = status(&gw).await;
    assert_eq!(st["pending"], false);
    assert_eq!(st["hasAccessToken"], true);
    assert_eq!(st["hasRefreshToken"], true);
    assert!(st["tokenExpiresAt"].as_u64().is_some());

    // The token endpoint saw a PKCE-bound authorization-code grant.
    let forms = gw.mock.forms.lock().unwrap().clone();
    assert_eq!(forms.len(), 1);
    let form = &forms[0];
    assert!(form.contains("grant_type=authorization_code"), "{form}");
    assert!(form.contains("code=auth-code"), "{form}");
    assert!(form.contains("client_id=test-client"), "{form}");
    let verifier = form
        .split('&')
        .find_map(|pair| pair.strip_prefix("code_verifier="))
        .expect("code_verifier sent");
    use base64::Engine as _;
    use sha2::Digest as _;
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    assert_eq!(computed, challenge);

    // Replay of the same callback finds no pending flow.
    let resp = client
        .get(format!(
            "{}/v1/oauth/callback?code=auth-code&state={flow_state}",
            gw.base
        ))
        .send()
        .await
        .unwrap();
    assert!(resp.text().await.unwrap().contains("did not complete"));
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn sign_in_manual_paste_and_rejected_exchange() {
    let gw = spawn().await;
    let client = reqwest::Client::new();

    // Rejected exchange: nothing stored, flow consumed.
    let _ = start(&gw).await;
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct", "code": "bad-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let st = status(&gw).await;
    assert_eq!(st["pending"], false);
    assert_eq!(st["hasAccessToken"], false);

    // Paste leg completes a fresh flow; a second paste has no flow.
    let _ = start(&gw).await;
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct", "code": "auth-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(status(&gw).await["hasAccessToken"], true);
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct", "code": "auth-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn sign_in_start_names_missing_configuration() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    // A connection with no OAuth metadata at all: start must say what
    // to configure instead of minting a flow that can never complete.
    let resp = client
        .post(format!("{}/v1/provider-connections", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({
            "id": "bare-acct",
            "provider": "openai-compatible-bare",
            "name": "Bare",
            "baseUrl": "http://127.0.0.1:9/v1",
            "allowInternal": true,
            "models": ["m"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "{}", resp.text().await.unwrap());
    let resp = client
        .post(format!("{}/v1/oauth/start", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "bare-acct" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 422);
    let body: Value = resp.json().await.unwrap();
    let text = body.to_string();
    assert!(text.contains("authorizeUrl"), "{text}");

    let resp = client
        .post(format!("{}/v1/oauth/start", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "no-such" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

async fn start_state(gw: &Gateway) -> String {
    let started = start(gw).await;
    query_param(started["authorizeUrl"].as_str().unwrap(), "state")
}

async fn callback(gw: &Gateway, query: &str) -> String {
    let resp = reqwest::Client::new()
        .get(format!("{}/v1/oauth/callback?{query}", gw.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.text().await.unwrap()
}

/// Count durable audit rows for one action/ok pair. The callback is
/// unauthenticated, so its failure rows must exist iff a live flow
/// was removed — never for forged/malformed hits.
async fn audit_rows(gw: &Gateway, action: &str, ok: bool) -> usize {
    let resp = reqwest::Client::new()
        .get(format!("{}/v1/audit?limit=200", gw.base))
        .bearer_auth(&gw.session)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    body["audit"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == action && e["ok"] == ok)
        .count()
}

#[tokio::test]
async fn callback_truth_table_error_and_missing_code() {
    let gw = spawn().await;

    // Non-empty provider error + live state, no code: terminal.
    // Flow consumed, exactly one failure audit row, no exchange,
    // and a later code callback for the same state cannot revive it.
    let state = start_state(&gw).await;
    let page = callback(&gw, &format!("error=access_denied&state={state}")).await;
    assert!(page.contains("did not complete"));
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 1);
    let page = callback(&gw, &format!("code=auth-code&state={state}")).await;
    assert!(page.contains("did not complete"));
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 1);

    // Non-empty error wins over a code in the same callback.
    let state = start_state(&gw).await;
    let page = callback(
        &gw,
        &format!("error=access_denied&code=auth-code&state={state}"),
    )
    .await;
    assert!(page.contains("did not complete"));
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 2);

    // Forged state / missing state on an error callback: the real
    // flow is untouched and no audit row is forged.
    let state = start_state(&gw).await;
    for query in [
        "error=access_denied&state=forged".to_string(),
        "error=access_denied".to_string(),
        "error=access_denied&code=auth-code".to_string(),
    ] {
        let page = callback(&gw, &query).await;
        assert!(page.contains("did not complete"), "{query}");
        assert_eq!(status(&gw).await["pending"], true, "{query}");
    }
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 2);

    // Missing/empty code (error absent or empty) never consumes:
    // the flow survives every malformed row below.
    for query in [
        format!("state={state}"),
        format!("code=&state={state}"),
        format!("error=&state={state}"),
        format!("error=&code=&state={state}"),
        "code=auth-code".to_string(),
        String::new(),
    ] {
        let page = callback(&gw, &query).await;
        assert!(page.contains("did not complete"), "{query}");
        assert_eq!(status(&gw).await["pending"], true, "{query}");
    }
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 2);

    // Empty error with a real code+state is treated as absent.
    let page = callback(&gw, &format!("error=&code=auth-code&state={state}")).await;
    assert!(page.contains("Signed in"));
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 2);
}

#[tokio::test]
async fn callback_head_does_not_consume_or_audit() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let state = start_state(&gw).await;

    // Link-checkers/prefetchers issue HEAD on the redirect target;
    // it must not burn the single-use state.
    let resp = client
        .head(format!(
            "{}/v1/oauth/callback?code=auth-code&state={state}",
            gw.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 405);
    assert_eq!(status(&gw).await["pending"], true);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 0);

    // The real GET afterwards still completes.
    let page = callback(&gw, &format!("code=auth-code&state={state}")).await;
    assert!(page.contains("Signed in"));
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn callback_concurrent_replays_exchange_exactly_once() {
    let gw = spawn().await;
    let state = start_state(&gw).await;
    let url = format!("{}/v1/oauth/callback?code=auth-code&state={state}", gw.base);
    let client = reqwest::Client::new();
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let client = client.clone();
        let url = url.clone();
        tasks.push(tokio::spawn(async move {
            client.get(url).send().await.unwrap().text().await.unwrap()
        }));
    }
    let mut signed_in = 0;
    for task in tasks {
        if task.await.unwrap().contains("Signed in") {
            signed_in += 1;
        }
    }
    assert_eq!(signed_in, 1, "exactly one concurrent callback wins");
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 0);
}

#[tokio::test]
async fn manual_complete_empty_code_does_not_consume() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let _ = start(&gw).await;
    for code in ["", "   "] {
        let resp = client
            .post(format!("{}/v1/oauth/complete", gw.base))
            .bearer_auth(&gw.session)
            .json(&json!({ "connectionId": "oauth-acct", "code": code }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        assert_eq!(status(&gw).await["pending"], true);
    }
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 0);

    // The pending flow still completes with a real code.
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct", "code": "auth-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(status(&gw).await["hasAccessToken"], true);
}

#[tokio::test]
async fn bad_code_audits_once_and_replay_is_silent() {
    let gw = spawn().await;

    // Callback leg: a live flow exchanged with a code the provider
    // refuses is consumed and audited exactly once.
    let state = start_state(&gw).await;
    let page = callback(&gw, &format!("code=bad-code&state={state}")).await;
    assert!(page.contains("did not complete"));
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(status(&gw).await["hasAccessToken"], false);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 0);

    // Replaying the same state — bad code or good — is silent: no
    // second exchange, no second audit row.
    for code in ["bad-code", "auth-code"] {
        let page = callback(&gw, &format!("code={code}&state={state}")).await;
        assert!(page.contains("did not complete"), "{code}");
    }
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 0);

    // Manual-paste leg: same rule. One refused exchange, one audit
    // row; the retry finds no flow and adds nothing.
    let client = reqwest::Client::new();
    let _ = start(&gw).await;
    for expected in [401, 400] {
        let resp = client
            .post(format!("{}/v1/oauth/complete", gw.base))
            .bearer_auth(&gw.session)
            .json(&json!({ "connectionId": "oauth-acct", "code": "bad-code" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), expected);
    }
    assert_eq!(status(&gw).await["pending"], false);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 2);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 2);
}

#[tokio::test]
async fn forged_callback_flood_never_audits_or_consumes() {
    let gw = spawn().await;
    let state = start_state(&gw).await;

    // A concurrent flood of forged/malformed unauthenticated hits:
    // unknown states, provider errors naming no live flow, missing
    // codes. None may write an audit row, reach the token endpoint,
    // or disturb the real pending flow.
    let mut tasks = Vec::new();
    for i in 0..64 {
        let query = match i % 4 {
            0 => format!("code=auth-code&state=forged-{i}"),
            1 => format!("error=access_denied&state=forged-{i}"),
            2 => "error=access_denied".to_string(),
            _ => format!("state=forged-{i}"),
        };
        let base = gw.base.clone();
        tasks.push(tokio::spawn(async move {
            let resp = reqwest::Client::new()
                .get(format!("{base}/v1/oauth/callback?{query}"))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            resp.text().await.unwrap()
        }));
    }
    for task in tasks {
        assert!(task.await.unwrap().contains("did not complete"));
    }
    assert_eq!(status(&gw).await["pending"], true);
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 0);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 0);

    // The real callback still completes afterwards.
    let page = callback(&gw, &format!("code=auth-code&state={state}")).await;
    assert!(page.contains("Signed in"));
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 1);
}

#[tokio::test]
async fn concurrent_starts_for_one_connection_leave_one_live_flow() {
    let gw = spawn().await;

    // Racing restarts of the same connection all succeed (each
    // replaces the previous flow), but exactly one of the minted
    // states is still live afterwards.
    let mut tasks = Vec::new();
    for _ in 0..16 {
        tasks.push(tokio::spawn(start_status(
            gw.base.clone(),
            gw.session.clone(),
            "oauth-acct".to_string(),
        )));
    }
    let mut states = Vec::new();
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 200, "{body}");
        let started: Value = serde_json::from_str(&body).unwrap();
        states.push(query_param(
            started["authorizeUrl"].as_str().unwrap(),
            "state",
        ));
    }
    assert_eq!(status(&gw).await["pending"], true);

    let mut signed_in = 0;
    for state in &states {
        if callback(&gw, &format!("code=auth-code&state={state}"))
            .await
            .contains("Signed in")
        {
            signed_in += 1;
        }
    }
    assert_eq!(signed_in, 1, "exactly one minted state stays live");
    assert_eq!(gw.mock.forms.lock().unwrap().len(), 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", true).await, 1);
    assert_eq!(audit_rows(&gw, "oauth.sign_in", false).await, 0);
}

#[tokio::test]
async fn concurrent_starts_respect_pending_bound_exactly() {
    let gw = spawn().await;
    // 24 connections race to mint; the global bound admits exactly
    // 16 pending flows and refuses the rest, naming the bound.
    let mut ids = vec!["oauth-acct".to_string()];
    for i in 0..23 {
        let id = format!("oauth-acct-{i}");
        create_oauth_connection(&gw, &id).await;
        ids.push(id);
    }
    let mut tasks = Vec::new();
    for id in &ids {
        tasks.push(tokio::spawn(start_status(
            gw.base.clone(),
            gw.session.clone(),
            id.clone(),
        )));
    }
    let mut admitted = Vec::new();
    let mut refused = Vec::new();
    for (id, task) in ids.iter().zip(tasks) {
        let (status, body) = task.await.unwrap();
        match status {
            200 => admitted.push(id.clone()),
            429 => {
                assert!(body.contains("16 pending flows"), "{body}");
                refused.push(id.clone());
            }
            other => panic!("start for {id}: unexpected {other}: {body}"),
        }
    }
    assert_eq!(admitted.len(), 16);
    assert_eq!(refused.len(), 8);

    // At the bound, restarting an already-pending connection still
    // works (it replaces its own flow), while a connection with no
    // pending flow is still refused.
    let (status, body) =
        start_status(gw.base.clone(), gw.session.clone(), admitted[0].clone()).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) =
        start_status(gw.base.clone(), gw.session.clone(), refused[0].clone()).await;
    assert_eq!(status, 429, "{body}");
}

/// An admin key completing an operator-minted flow must not land
/// tokens if the row becomes operator-tier again while the token
/// dispatch is in flight: the handler gate passed while the row was
/// briefly public, so only the store-time recheck — keyed on the
/// caller's tier, not just the mint's — can refuse.
#[tokio::test]
async fn admin_complete_cannot_land_tokens_after_redesignation_mid_dispatch() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    // Operator mints while the row is internal-dial (loopback base).
    let _ = start(&gw).await;
    // Row briefly goes public: admin gate at complete will pass.
    // Every current endpoint must go public (the gate covers base,
    // token, and authorize URLs, not just the base); the pending
    // flow's snapshot still dials the mock IdP. Literal public IP:
    // a hostname would make the test depend on the runner's DNS
    // resolving it to a public address.
    let resp = client
        .patch(format!("{}/v1/provider-connections/oauth-acct", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({
            "baseUrl": "https://93.184.216.34/v1",
            "oauth": { "providerSpecificData": {
                "authorizeUrl": "https://93.184.216.34/authorize",
                "tokenUrl": "https://93.184.216.34/token"
            }}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    // Mint an admin key.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "name": "ops", "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    let admin_key = body["api_key"]["key"].as_str().unwrap().to_string();
    // Admin completes with a code whose exchange hangs in dispatch.
    let base = gw.base.clone();
    let complete = tokio::spawn(async move {
        let resp = reqwest::Client::new()
            .post(format!("{base}/v1/oauth/complete"))
            .bearer_auth(&admin_key)
            .json(&json!({ "connectionId": "oauth-acct", "code": "slow-code" }))
            .send()
            .await
            .unwrap();
        (resp.status().as_u16(), resp.text().await.unwrap())
    });
    // Wait until the dispatch is actually in flight (gate passed),
    // then the operator designates the row mid-exchange.
    for _ in 0..100 {
        if gw
            .mock
            .forms
            .lock()
            .unwrap()
            .iter()
            .any(|f| f.contains("code=slow-code"))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        gw.mock
            .forms
            .lock()
            .unwrap()
            .iter()
            .any(|f| f.contains("code=slow-code")),
        "exchange never dispatched; admin gate refused before dispatch"
    );
    let resp = client
        .patch(format!("{}/v1/provider-connections/oauth-acct", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "freeLaneAccount": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let (status_code, text) = complete.await.unwrap();
    assert_eq!(status_code, 403, "{text}");
    assert_eq!(status(&gw).await["hasAccessToken"], false);
}

/// A public base URL in front of a loopback token endpoint is still
/// operator tier for sign-in: the exchange dials the token endpoint
/// server-side, so an admin key must neither start nor complete a
/// flow against it. The operator path stays open.
#[tokio::test]
async fn admin_cannot_drive_sign_in_against_internal_token_endpoint() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    // Base goes public; authorize/token endpoints stay on the
    // loopback mock (operator-armed allowInternalTokenUrl).
    // Literal public IP: a hostname would make the test depend on
    // the runner's DNS resolving it to a public address (some
    // environments resolve example.com to a fake-IP range the
    // internal-endpoint guard correctly refuses).
    let resp = client
        .patch(format!("{}/v1/provider-connections/oauth-acct", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "baseUrl": "https://93.184.216.34/v1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "name": "ops", "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    let admin_key = body["api_key"]["key"].as_str().unwrap().to_string();
    // Admin start is refused and mints nothing.
    let resp = client
        .post(format!("{}/v1/oauth/start", gw.base))
        .bearer_auth(&admin_key)
        .json(&json!({ "connectionId": "oauth-acct" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "{}", resp.text().await.unwrap());
    assert_eq!(status(&gw).await["pending"], false);
    // Operator mints; admin complete is refused before any dispatch
    // to the loopback token endpoint, and the flow survives.
    let _ = start(&gw).await;
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&admin_key)
        .json(&json!({ "connectionId": "oauth-acct", "code": "auth-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "{}", resp.text().await.unwrap());
    assert!(gw.mock.forms.lock().unwrap().is_empty());
    let st = status(&gw).await;
    assert_eq!(st["pending"], true);
    assert_eq!(st["hasAccessToken"], false);
    // Operator complete still lands.
    let resp = client
        .post(format!("{}/v1/oauth/complete", gw.base))
        .bearer_auth(&gw.session)
        .json(&json!({ "connectionId": "oauth-acct", "code": "auth-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert_eq!(status(&gw).await["hasAccessToken"], true);
}
