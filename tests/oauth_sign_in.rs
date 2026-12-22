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
        _dir: dir,
    }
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
