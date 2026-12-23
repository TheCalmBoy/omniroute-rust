//! Batch-2 G4 contract sweep: CORS read vs CSRF state-change vs
//! Bearer vs session-cookie trust lanes, Sec-Fetch, proxy-header
//! CHANGEME coverage, lockout identity buckets, and Host loopback
//! spellings — over the real router on a loopback listener.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};

struct Gateway {
    base: String,
    port: u16,
    _dir: tempfile::TempDir,
}

async fn spawn() -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().to_path_buf(),
        api_key: Some("master-test-key".into()),
        cors_allowed_origins: vec!["https://app.example.com".into()],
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
        port,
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
    assert_eq!(resp.status(), 200, "plain loopback CHANGEME login");
    resp.headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("omniroute_session=")
        .unwrap()
        .to_string()
}

async fn preflight(
    gw: &Gateway,
    origin: &str,
    method: &str,
    request_headers: Option<&str>,
) -> Option<String> {
    let mut req = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, format!("{}/v1/models", gw.base))
        .header("Origin", origin)
        .header("Access-Control-Request-Method", method);
    if let Some(headers) = request_headers {
        req = req.header("Access-Control-Request-Headers", headers);
    }
    let resp = req.send().await.unwrap();
    resp.headers()
        .get("access-control-allow-origin")
        .map(|v| v.to_str().unwrap().to_string())
}

#[tokio::test]
async fn origin_lanes_cors_read_bearer_mutation_session_refused() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let session = login_session(&gw).await;

    // Preflight promises exactly what the actual request may do.
    assert_eq!(
        preflight(&gw, "http://localhost:5173", "GET", None)
            .await
            .as_deref(),
        Some("http://localhost:5173"),
        "loopback dev read"
    );
    assert_eq!(
        preflight(
            &gw,
            "http://localhost:5173",
            "POST",
            Some("authorization, content-type")
        )
        .await
        .as_deref(),
        Some("http://localhost:5173"),
        "loopback dev credentialed mutation"
    );
    assert_eq!(
        preflight(&gw, "http://localhost:5173", "POST", Some("content-type")).await,
        None,
        "loopback dev cookie-only mutation is not promised"
    );
    assert_eq!(
        preflight(&gw, "https://evil.example", "GET", None).await,
        None
    );
    assert_eq!(
        preflight(&gw, "https://app.example.com", "POST", Some("content-type"))
            .await
            .as_deref(),
        Some("https://app.example.com"),
        "explicit allowlist mutation"
    );

    // Bearer mutation from a loopback dev origin passes (the F1
    // breakage), including the Tauri shell origin.
    for (i, origin) in [
        "http://localhost:5173",
        "http://127.0.0.1:5173",
        "http://tauri.localhost",
    ]
    .iter()
    .enumerate()
    {
        let resp = client
            .post(format!("{}/v1/api-keys", gw.base))
            .header("origin", *origin)
            .bearer_auth("master-test-key")
            .json(&json!({ "name": format!("dev-bearer-{i}") }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201, "Bearer mutation from {origin}");
    }

    // Session-cookie mutation from a dev origin is refused, and
    // the 403 names the allowlist knob.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", "http://localhost:5173")
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "dev-cookie" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body.to_string().contains("OMNIROUTE_CORS_ALLOWED_ORIGINS"),
        "403 must name the env var: {body}"
    );

    // A merely-present invalid credential must not let the cookie
    // ride behind it: cookie is stripped, Bearer judged alone.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", "http://localhost:5173")
        .header("cookie", format!("omniroute_session={session}"))
        .bearer_auth("not-a-key")
        .json(&json!({ "name": "dev-ride" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "cookie must not ride behind invalid Bearer"
    );

    // Evil origin is refused even with a valid Bearer.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", "https://evil.example")
        .bearer_auth("master-test-key")
        .json(&json!({ "name": "evil" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // Explicitly allowlisted origin may mutate on the cookie,
    // Sec-Fetch cross-site attestation included (operator consent).
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", "https://app.example.com")
        .header("sec-fetch-site", "cross-site")
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "explicit" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "explicit allowlist cookie mutation");
}

#[tokio::test]
async fn sec_fetch_cross_site_without_origin_refused_curl_unaffected() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    let session = login_session(&gw).await;

    // Browser-attested cross-site, no Origin: refused.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("sec-fetch-site", "cross-site")
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "sec-fetch" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // Curl shape: no Origin, no Sec-Fetch — unaffected.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "curl" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    // Same-origin dashboard shape with matching fetch metadata.
    let resp = client
        .post(format!("{}/v1/api-keys", gw.base))
        .header("origin", gw.base.clone())
        .header("sec-fetch-site", "same-origin")
        .header("cookie", format!("omniroute_session={session}"))
        .json(&json!({ "name": "dashboard" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn changeme_refused_behind_any_proxy_indication() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    for (name, value) in [
        ("cf-connecting-ip", "203.0.113.20"),
        ("true-client-ip", "203.0.113.21"),
        ("x-cluster-client-ip", "203.0.113.22"),
        ("via", "1.1 proxy.example"),
        ("x-forwarded-host", "evil.example"),
        ("x-forwarded-proto", "https"),
        ("x-forwarded-port", "443"),
        ("x-forwarded-for", "127.0.0.1"),
    ] {
        let resp = client
            .post(format!("{}/v1/auth/login", gw.base))
            .header(name, value)
            .json(&json!({ "password": "CHANGEME" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "CHANGEME with {name} must be refused");
    }
    // Operator recovery: direct loopback still logs in afterwards
    // (none of those buckets is the operator's).
    let _ = login_session(&gw).await;
}

#[tokio::test]
async fn garbage_xff_locks_its_bucket_not_the_operator() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    for i in 0..5 {
        let resp = client
            .post(format!("{}/v1/auth/login", gw.base))
            .header("x-forwarded-for", format!("garbage-{i}"))
            .json(&json!({ "password": "wrong" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "garbage attempt {i}");
    }
    let resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .header("x-forwarded-for", "garbage-again")
        .json(&json!({ "password": "CHANGEME" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429, "garbage bucket locked");
    // The operator's plain loopback lane is untouched.
    let _ = login_session(&gw).await;
}

#[tokio::test]
async fn rotating_xff_hits_global_ceiling_operator_exempt() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    for i in 0..20 {
        let resp = client
            .post(format!("{}/v1/auth/login", gw.base))
            .header("x-forwarded-for", format!("198.51.100.{}", i + 1))
            .json(&json!({ "password": "wrong" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "rotating attempt {i}");
    }
    let resp = client
        .post(format!("{}/v1/auth/login", gw.base))
        .header("x-forwarded-for", "198.51.101.1")
        .json(&json!({ "password": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429, "global ceiling stops rotation");
    assert!(resp.headers().contains_key(reqwest::header::RETRY_AFTER));
    let _ = login_session(&gw).await;
}

#[tokio::test]
async fn host_loopback_spellings_pass() {
    let gw = spawn().await;
    let client = reqwest::Client::new();
    for host in [
        format!("127.0.0.2:{}", gw.port),
        format!("[::ffff:127.0.0.1]:{}", gw.port),
        format!("[::1]:{}", gw.port),
        format!("localhost:{}", gw.port),
    ] {
        let resp = client
            .get(format!("{}/healthz", gw.base))
            .header("host", &host)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "Host {host}");
    }
    let resp = client
        .get(format!("{}/healthz", gw.base))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}
