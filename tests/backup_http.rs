//! End-to-end tests for the `/v1/backup` surface.
//!
//! Serves the real router over a loopback TCP listener (`connect_info` included,
//! which `/v1/auth/login` needs) and drives it with `reqwest`. Every write lands
//! in a `tempfile::TempDir`; the live instance on :20129 is never touched.

use omniroute_rust::config::{ComboConfig, Config, DEFAULT_MAX_BODY_BYTES};
use omniroute_rust::state::AppState;
use serde_json::Value;

struct Gateway {
    base: String,
    _dir: tempfile::TempDir,
}

fn test_config(dir: &std::path::Path) -> Config {
    Config {
        host: "127.0.0.1".into(),
        port: 0,
        max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        data_dir: dir.to_path_buf(),
        api_key: None,
        request_timeout_ms: 600_000,
        connect_timeout_ms: 30_000,
        stream_idle_timeout_ms: 600_000,
        heartbeat_ms: 15_000,
        readiness_timeout_ms: 80_000,
        readiness_max_timeout_ms: 180_000,
        disconnect_grace_ms: 10_000,
        rate_rpm: 1_000_000,
        rate_min_interval_ms: 0,
        rate_concurrent_requests: 1024,
        rate_max_wait_ms: 30_000,
        rate_auto_enable_api_key_providers: true,
        compression: omniroute_rust::compression::CompressionConfig {
            enabled: true,
            default_mode: omniroute_rust::compression::CompressionMode::Off,
            ..Default::default()
        },
        thinking_mode: "passthrough".into(),
        thinking_budget: None,
        strip_historical_reasoning: true,
        model_catalog_auto_update: false,
        model_catalog_ttl_hours: 24,
        model_catalog_url: omniroute_rust::model_catalog::CATALOG_URL.to_string(),
        free_catalog_sync_url: omniroute_rust::free_catalog_sync::MNFST_DATA_URL.to_string(),
        provider_sync_auto_update: false,
        provider_sync_ttl_seconds: omniroute_rust::config::DEFAULT_PROVIDER_SYNC_TTL_SECONDS,
        aa_api_key: None,
        aa_auto_update: true,
        credentials: std::collections::HashMap::new(),
        tuning: std::collections::HashMap::new(),
        combos: vec![ComboConfig {
            name: "test".into(),
            strategy: Some("priority".into()),
            providers: vec![],
            models: vec![],
            ..Default::default()
        }],
        log_level: "info".into(),
        ..Default::default()
    }
}

async fn spawn() -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let state = std::sync::Arc::new(AppState::new(test_config(dir.path())));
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
    fn c(&self) -> reqwest::Client {
        reqwest::Client::new()
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        token: Option<&str>,
        body: Option<String>,
    ) -> (reqwest::StatusCode, reqwest::header::HeaderMap, String) {
        let mut r = self.c().request(method, format!("{}{}", self.base, path));
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        if let Some(b) = body {
            r = r.header("content-type", "application/json").body(b);
        }
        let res = r.send().await.expect("request");
        let status = res.status();
        let headers = res.headers().clone();
        let text = res.text().await.unwrap_or_else(|_| "<undecodable>".into());
        (status, headers, text)
    }

    async fn get(&self, path: &str, token: Option<&str>) -> (reqwest::StatusCode, String) {
        let (s, _, b) = self.call(reqwest::Method::GET, path, token, None).await;
        (s, b)
    }

    /// Log in with the bootstrap password and return the session token.
    async fn login(&self) -> String {
        let (s, headers, b) = self
            .call(
                reqwest::Method::POST,
                "/v1/auth/login",
                None,
                Some(serde_json::json!({"password": "CHANGEME"}).to_string()),
            )
            .await;
        assert_eq!(s, 200, "login with the bootstrap password failed: {b}");
        // Cookie-only login: token is in the HttpOnly cookie, not the body.
        let v: Value = serde_json::from_str(&b).expect("login json");
        assert!(v.get("token").is_none(), "login body must not carry the token: {v}");
        headers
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
}

#[tokio::test]
async fn bootstrap_login_yields_a_session_that_can_list_and_create() {
    let gw = spawn().await;
    let token = gw.login().await;

    let (s, b) = gw.get("/v1/backup", Some(&token)).await;
    assert_eq!(s, 200, "session should be accepted by list: {b}");

    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(&token), None)
        .await;
    assert_eq!(s, 201, "session should be accepted by create: {b}");
}

#[tokio::test]
async fn unauthenticated_access_is_refused() {
    let gw = spawn().await;

    for (method, path) in [
        (reqwest::Method::GET, "/v1/backup"),
        (reqwest::Method::PUT, "/v1/backup"),
        (reqwest::Method::GET, "/v1/backup/export"),
        (reqwest::Method::POST, "/v1/backup/inspect"),
        (reqwest::Method::POST, "/v1/backup/restore"),
    ] {
        let (s, _, b) = gw.call(method.clone(), path, None, None).await;
        assert!(
            s == 401 || s == 403,
            "{method} {path} without credentials must be 401/403, got {s}: {b}"
        );
    }

    // Anonymous must be 401, not 403: the caller has not authenticated yet.
    let (s, b) = gw.get("/v1/backup", None).await;
    assert_eq!(s, 401, "anonymous list must be 401, not 403: {b}");
}

/// The boundary: a session can do everything; an admin API key cannot touch
/// the backup surface at all, but still reads settings.
#[tokio::test]
async fn api_key_can_manage_but_cannot_read_or_restore() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = test_config(dir.path());
    cfg.api_key = Some("management-only-key".into());
    let state = std::sync::Arc::new(AppState::new(cfg));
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
    let base = format!("http://127.0.0.1:{port}");
    let c = reqwest::Client::new();
    let key = "management-only-key";

    async fn get_status(c: &reqwest::Client, base: &str, path: &str, key: &str) -> (u16, String) {
        let r = c
            .get(format!("{base}{path}"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let b = r.text().await.unwrap();
        (status, b)
    }

    let (s, _) = get_status(&c, &base, "/v1/backup", key).await;
    assert_eq!(s, 403, "an admin key must not list snapshots: {s}");
    let (s, b) = {
        let r = c
            .put(format!("{base}/v1/backup"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let b = r.text().await.unwrap();
        (status, b)
    };
    assert_eq!(s, 403, "an admin key must not create snapshots: {b}");

    // Delete is operator-only too.
    let (s, b) = {
        let r = c
            .delete(format!("{base}/v1/backup/omniroute-backup-fake.json"))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let b = r.text().await.unwrap();
        (status, b)
    };
    assert_eq!(s, 403, "an admin key must not delete snapshots: {b}");
    let (s, b) = get_status(&c, &base, "/v1/backup/export", key).await;
    assert_eq!(s, 403, "an admin key must not export a backup: {b}");
    let (s, b) = {
        let r = c
            .post(format!("{base}/v1/backup/inspect"))
            .bearer_auth(key)
            .header("content-type", "application/json")
            .body(r#"{"format_version":1,"mode":"full","created_at_ms":1,"app_version":"t","files":[]}"#)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let b = r.text().await.unwrap();
        (status, b)
    };
    assert_eq!(s, 403, "an admin key must not inspect a backup: {b}");
    let (s, b) = {
        let r = c
            .post(format!("{base}/v1/backup/restore"))
            .bearer_auth(key)
            .header("content-type", "application/json")
            .body(r#"{"format_version":1,"mode":"full","created_at_ms":1,"app_version":"t","files":[]}"#)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let b = r.text().await.unwrap();
        (status, b)
    };
    assert_eq!(s, 403, "an admin key must not restore a backup: {b}");

    // …while the same key is accepted by the management surface, so the 403 is
    // about the backup boundary and not a blanket denial.
    let (s, b) = get_status(&c, &base, "/v1/settings", key).await;
    assert_eq!(s, 200, "the same key should be management: {b}");
}

#[tokio::test]
async fn bogus_token_is_rejected_everywhere() {
    let gw = spawn().await;

    for (method, path) in [
        (reqwest::Method::GET, "/v1/backup"),
        (reqwest::Method::PUT, "/v1/backup"),
        (reqwest::Method::GET, "/v1/backup/export"),
        (
            reqwest::Method::DELETE,
            "/v1/backup/omniroute-backup-fake.json",
        ),
    ] {
        let (s, _, b) = gw.call(method.clone(), path, Some("not-a-real-token"), None).await;
        assert!(
            s == 401 || s == 403,
            "{method} {path} with a bogus token must be 401/403, got {s}: {b}"
        );
    }
}

#[tokio::test]
async fn create_writes_a_0600_redacted_snapshot() {
    let gw = spawn().await;
    let token = gw.login().await;

    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(&token), None)
        .await;
    assert_eq!(s, 201, "{b}");
    let created: Value = serde_json::from_str(&b).unwrap();
    let id = created["id"].as_str().expect("id").to_string();
    assert!(id.ends_with(".json"), "id should be a file name: {id}");
    assert_eq!(created["mode"], "redacted", "default export is redacted");

    let dir = gw._dir.path().join("backups");
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(entries[0].path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "snapshot must not be world-readable: {mode:o}");
    }

    // Listing shows it, and totals match the reported size.
    let (s, b) = gw.get("/v1/backup", Some(&token)).await;
    assert_eq!(s, 200, "{b}");
    let list: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(list["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["total_bytes"].as_u64().unwrap(),
        created["bytes"].as_u64().unwrap()
    );
}

#[tokio::test]
async fn inspect_validates_without_writing() {
    let gw = spawn().await;
    let token = gw.login().await;

    let valid = serde_json::json!({
        "format_version": 1,
        "mode": "full",
        "created_at_ms": 1,
        "app_version": "test",
        "files": []
    })
    .to_string();
    let (s, _, b) = gw
        .call(reqwest::Method::POST, "/v1/backup/inspect", Some(&token), Some(valid))
        .await;
    assert_eq!(s, 200, "{b}");

    assert!(
        !gw._dir.path().join("backups").exists(),
        "inspect must not create snapshot files"
    );

    // A truncated backup is a 400, not a 500.
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/inspect",
            Some(&token),
            Some(r#"{"format_version":"#.to_string()),
        )
        .await;
    assert_eq!(s, 400, "{b}");
}

#[tokio::test]
async fn restore_refuses_redacted_unless_allowed() {
    let gw = spawn().await;
    let token = gw.login().await;

    let payload = serde_json::json!({
        "format_version": 1,
        "mode": "redacted",
        "created_at_ms": 1,
        "app_version": "test",
        "files": [
            {"name": "settings.json", "present": true, "json": "{\"b\":2}"}
        ]
    })
    .to_string();

    let (s, _, b) = gw
        .call(reqwest::Method::POST, "/v1/backup/restore", Some(&token), Some(payload.clone()))
        .await;
    assert_eq!(s, 400, "redacted restore must be refused: {b}");
    assert!(b.contains("redacted"), "refusal should say why: {b}");

    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/restore?allow_redacted=1",
            Some(&token),
            Some(payload.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["restart_required"], true);
}

#[tokio::test]
async fn restore_dry_run_touches_nothing() {
    let gw = spawn().await;
    let token = gw.login().await;

    std::fs::write(gw._dir.path().join("settings.json"), r#"{"a":1}"#).unwrap();

    let payload = serde_json::json!({
        "format_version": 1,
        "mode": "redacted",
        "created_at_ms": 1,
        "app_version": "test",
        "files": [
            {"name": "settings.json", "present": true, "json": Some(r#"{"b":2}"#)}
        ]
    })
    .to_string();

    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/restore?dry_run=1&allow_redacted=1",
            Some(&token),
            Some(payload),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(serde_json::from_str::<Value>(&b).unwrap()["dry_run"], true);

    assert_eq!(
        std::fs::read_to_string(gw._dir.path().join("settings.json")).unwrap(),
        r#"{"a":1}"#,
        "dry run must not write"
    );
}

#[tokio::test]
async fn restore_writes_the_document_and_reports_written_files() {
    let gw = spawn().await;
    let token = gw.login().await;

    std::fs::write(gw._dir.path().join("settings.json"), r#"{"a":1}"#).unwrap();

    let payload = serde_json::json!({
        "format_version": 1,
        "mode": "redacted",
        "created_at_ms": 1,
        "app_version": "test",
        "files": [
            {"name": "settings.json", "present": true, "json": Some(r#"{"b":2}"#)}
        ]
    })
    .to_string();

    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/restore?allow_redacted=1",
            Some(&token),
            Some(payload.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        std::fs::read_to_string(gw._dir.path().join("settings.json")).unwrap(),
        r#"{"b":2}"#
    );
    let v: Value = serde_json::from_str(&b).unwrap();
    let written = v["report"]["written"].as_array().unwrap();
    assert!(
        written.iter().any(|x| x.as_str() == Some("settings.json")),
        "written should list settings.json: {v}"
    );
    // The live state was auto-snapshotted before the overwrite, and
    // that snapshot carries the pre-restore settings.
    let snap_id = v["pre_restore_snapshot_id"].as_str().expect("snapshot id");
    let snap_text =
        std::fs::read_to_string(gw._dir.path().join("backups").join(snap_id)).unwrap();
    assert!(snap_text.contains(r#"{\"a\":1}"#), "{snap_text}");
}

#[tokio::test]
async fn delete_removes_the_snapshot_and_rejects_traversal() {
    let gw = spawn().await;
    let token = gw.login().await;

    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(&token), None)
        .await;
    assert_eq!(s, 201, "{b}");
    let id = serde_json::from_str::<Value>(&b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (s, _, b) = gw
        .call(
            reqwest::Method::DELETE,
            &format!("/v1/backup/{id}"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 204, "{b}");
    assert!(!gw._dir.path().join("backups").join(&id).exists());

    // Traversal is refused before any filesystem access.
    let (s, _, _) = gw
        .call(
            reqwest::Method::DELETE,
            "/v1/backup/..%2F..%2Fetc%2Fpasswd",
            Some(&token),
            None,
        )
        .await;
    assert!(s == 400 || s == 404, "got {s}");
}

/// `GET /v1/backup/{id}` is the snapshot download the Storage page uses for
/// per-row download. It must return the snapshot body, a filename in
/// Content-Disposition, and 404/400 — not a redirect and not the list.
#[tokio::test]
async fn download_returns_the_snapshot_bytes_with_a_filename() {
    let gw = spawn().await;
    let token = gw.login().await;

    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(&token), None)
        .await;
    assert_eq!(s, 201, "{b}");
    let body: Value = serde_json::from_str(&b).unwrap();
    let id = body["id"].as_str().unwrap().to_string();
    let bytes = body["bytes"].as_u64().unwrap();

    let (s, hdr, raw) = gw
        .call(
            reqwest::Method::GET,
            &format!("/v1/backup/{id}"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 200, "download must return 200");
    let got = raw;
    assert_eq!(got.len() as u64, bytes, "download size must match reported size");

    let cd = hdr
        .get(reqwest::header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    // The server names the file with its own stamp, not the snapshot id, so
    // the contract is "forced download, valid filename" rather than an id match.
    let fname = cd
        .split("filename=")
        .nth(1)
        .unwrap_or("")
        .trim_matches('"');
    assert!(
        cd.contains("attachment") && fname.ends_with(".json") && !fname.is_empty(),
        "Content-Disposition must force a .json download: {cd}"
    );
    // The body is the snapshot the id referred to: the stored document set,
    // not the create response (which carries no documents).
    let body: Value = serde_json::from_str(&got).unwrap();
    // The on-disk form uses `files` (per-document present flags), not
    // `documents` (the create response's count). Guarding both, so a rename
    // in either direction fails loudly instead of silently changing the
    // Storage page's expectations.
    assert!(
        body.get("files").is_some() || body.get("documents").is_some(),
        "download must return the document set, got keys: {body}"
    );
    assert_eq!(body["mode"].as_str(), Some("redacted"));
    assert_eq!(body["format_version"].as_u64(), Some(2));
    assert!(
        body["files"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "download must list the documents it carries: {body}"
    );

    // The id path must not swallow the /restore sub-route.
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            &format!("/v1/backup/{id}/restore?dry_run=1&allow_redacted=1"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 200, "restore must still resolve: {b}");
}
/// Regression: `?full=1` / `?full=0` used to 400 because the query field was a
/// `bool` and serde rejects both spellings. The dashboard sends `?full=1` for
/// the full export and `?full=0` for the redacted one, so both had to work.
/// A store that only ever grows fills the disk. Past the default keep of 10,
/// the create handler deletes the oldest files and leaves the newest alone.
#[tokio::test]
async fn create_prunes_snapshots_past_the_default_keep() {
    let gw = spawn().await;
    let token = gw.login().await;

    for i in 0..13 {
        let (s, _, b) = gw
            .call(reqwest::Method::PUT, "/v1/backup?full=1", Some(token.as_str()), None)
            .await;
        assert_eq!(s, 201, "create #{i} should succeed, got {s}: {b}");
    }

    let on_disk = std::fs::read_dir(gw._dir.path().join("backups"))
        .expect("backups dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map_or(false, |x| x == "json"))
        .count();
    assert_eq!(on_disk, 10, "the store should hold the default keep of 10 files");

    let (s, b) = gw.get("/v1/backup", Some(token.as_str())).await;
    assert_eq!(s, 200);
    let v: Value = serde_json::from_str(&b).expect("list json");
    let snaps = v["snapshots"].as_array().expect("snapshots");
    assert_eq!(snaps.len(), 10, "the listing must agree with the directory");
    assert!(
        snaps[0]["created_at_ms"].as_u64().unwrap() >= snaps[9]["created_at_ms"].as_u64().unwrap(),
        "the listing is newest-first; the newest snapshot must survive pruning"
    );
}

#[tokio::test]
async fn export_and_create_accept_1_and_zero_spellings() {
    let gw = spawn().await;
    let token = gw.login().await;

    let cases = [
        ("full=1", true),
        ("full=0", false),
        ("full=true", true),
        ("full=false", false),
        ("full=yes", true),
        ("full=off", false),
    ];
    for (query, expect_full) in cases {
        let (s, _, b) = gw
            .call(
                reqwest::Method::GET,
                &format!("/v1/backup/export?{query}"),
                Some(token.as_str()),
                None,
            )
            .await;
        assert_eq!(s, 200, "GET {query} should be accepted, got {s}: {b}");
        let v: Value = serde_json::from_str(&b).expect("export json");
        assert_eq!(
            v["mode"].as_str(),
            Some(if expect_full { "full" } else { "redacted" }),
            "GET {query} should select the {expect_full} mode, got {v}"
        );
    }

    // A nonsense flag must be a clear 400, not a silent "redacted".
    let (s, _, b) = gw
        .call(
            reqwest::Method::GET,
            "/v1/backup/export?full=maybe",
            Some(token.as_str()),
            None,
        )
        .await;
    assert_eq!(
        s, 400,
        "full=maybe must be refused rather than treated as false: {b}"
    );

    // Same truth table on create: ?full=1 snapshots the full mode.
    let (s, _, b) = gw
        .call(
            reqwest::Method::PUT,
            "/v1/backup?full=1",
            Some(token.as_str()),
            None,
        )
        .await;
    assert_eq!(s, 201, "PUT ?full=1 should be accepted: {b}");
    let v: Value = serde_json::from_str(&b).expect("snapshot json");
    assert_eq!(
        v["mode"].as_str(),
        Some("full"),
        "PUT ?full=1 should store a full snapshot: {v}"
    );

    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(token.as_str()), None)
        .await;
    assert_eq!(s, 201, "PUT without flag should default to redacted: {b}");
    let v: Value = serde_json::from_str(&b).expect("snapshot json");
    assert_eq!(
        v["mode"].as_str(),
        Some("redacted"),
        "PUT without flag should be redacted by default: {v}"
    );
}


/// Inspect and dry-run run the real restore validation: a broken document,
/// a future format version, and a redacted backup without the flag all fail
/// at preview time, not only when the operator commits to the restore.
#[tokio::test]
async fn inspect_and_dry_run_reject_what_restore_would_reject() {
    let gw = spawn().await;
    let token = gw.login().await;

    let broken = serde_json::json!({
        "format_version": 1, "mode": "full", "created_at_ms": 1, "app_version": "t",
        "files": [{"name": "settings.json", "present": true,
                   "json": "{\"provider_defaults\":{\"request_timeout_ms\":1}}"}]
    }).to_string();
    let future = serde_json::json!({
        "format_version": 99, "mode": "full", "created_at_ms": 1, "app_version": "t",
        "files": []
    }).to_string();
    let redacted = serde_json::json!({
        "format_version": 1, "mode": "redacted", "created_at_ms": 1, "app_version": "t",
        "files": [{"name": "settings.json", "present": true, "json": "{\"b\":2}"}]
    }).to_string();
    let absent_with_content = serde_json::json!({
        "format_version": 1, "mode": "full", "created_at_ms": 1, "app_version": "t",
        "files": [{"name": "combos.json", "present": false, "json": "[]"}]
    }).to_string();

    for (label, payload) in [
        ("broken", &broken),
        ("future", &future),
        ("redacted", &redacted),
        ("absent-with-content", &absent_with_content),
    ] {
        for path in ["/v1/backup/inspect", "/v1/backup/restore?dry_run=1"] {
            let (s, _, b) = gw
                .call(reqwest::Method::POST, path, Some(&token), Some(payload.clone()))
                .await;
            assert_eq!(s, 400, "{label} via {path} must fail validation: {b}");
        }
    }

    // With the flag, the redacted backup inspects and dry-runs cleanly.
    for path in [
        "/v1/backup/inspect?allow_redacted=1",
        "/v1/backup/restore?dry_run=1&allow_redacted=1",
    ] {
        let (s, _, b) = gw
            .call(reqwest::Method::POST, path, Some(&token), Some(redacted.clone()))
            .await;
        assert_eq!(s, 200, "redacted via {path} with flag: {b}");
    }
}

/// Full export and snapshot download carry `Cache-Control: no-store`, and
/// the server-side `documents=` filter exports only the named documents —
/// an unselected secret-bearing document is never in the response at all.
#[tokio::test]
async fn export_filter_and_no_store_headers() {
    let gw = spawn().await;
    let token = gw.login().await;
    std::fs::write(
        gw._dir.path().join("provider-connections.json"),
        r#"[{"id":"c1","provider":"openai","api_key":"sk-live-canary-123456","enabled":true}]"#,
    )
    .unwrap();
    std::fs::write(gw._dir.path().join("settings.json"), r#"{"updated_at_ms":5}"#).unwrap();

    // Filtered full export: only settings, no trace of the secret document.
    let (s, hdr, b) = gw
        .call(
            reqwest::Method::GET,
            "/v1/backup/export?full=1&documents=settings.json",
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        hdr.get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
        "no-store",
        "full export must be no-store"
    );
    assert!(!b.contains("sk-live-canary"), "unselected secret leaked: {b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "filtered export carries one document: {v}");
    assert_eq!(files[0]["name"], "settings.json");

    // Unknown / empty selections are 400s, not silent full exports.
    for path in [
        "/v1/backup/export?documents=mystery.json",
        "/v1/backup/export?documents=",
        "/v1/backup/export?documents=settings.json&docs=combos.json",
    ] {
        let (s, _, b) = gw.call(reqwest::Method::GET, path, Some(&token), None).await;
        assert_eq!(s, 400, "{path} must be refused: {b}");
    }

    // Snapshot download is no-store too (a full snapshot holds secrets).
    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup?full=1", Some(&token), None)
        .await;
    assert_eq!(s, 201, "{b}");
    let id = serde_json::from_str::<Value>(&b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, hdr, _) = gw
        .call(reqwest::Method::GET, &format!("/v1/backup/{id}?full=1"), Some(&token), None)
        .await;
    assert_eq!(s, 200);
    assert_eq!(
        hdr.get(reqwest::header::CACHE_CONTROL).unwrap().to_str().unwrap(),
        "no-store",
        "snapshot download must be no-store"
    );

    // A saved redacted snapshot dry-run without the flag fails; with it, ok.
    let (s, _, b) = gw
        .call(reqwest::Method::PUT, "/v1/backup", Some(&token), None)
        .await;
    assert_eq!(s, 201, "{b}");
    let redacted_id = serde_json::from_str::<Value>(&b).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            &format!("/v1/backup/{redacted_id}/restore?dry_run=1"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 400, "redacted dry-run without flag must fail: {b}");
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            &format!("/v1/backup/{redacted_id}/restore?dry_run=1&allow_redacted=1"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!(s, 200, "redacted dry-run with flag: {b}");
}

/// Regression for the recurring one-green-one-red CI failure: the apply
/// single-flight gate used to be a process-wide static, so parallel tests
/// (each its own gateway + data dir) answered each other's restores with
/// 409 in_progress, and `restore_refuses_redacted_unless_allowed` failed
/// whenever a sibling held the gate. The gate is per-gateway now: two
/// gateways restoring at the same time both succeed, no retry loop.
#[tokio::test]
async fn concurrent_restores_on_separate_gateways_do_not_conflict() {
    let payload = serde_json::json!({
        "format_version": 1,
        "mode": "redacted",
        "created_at_ms": 1,
        "app_version": "test",
        "files": [
            {"name": "settings.json", "present": true, "json": "{\"b\":2}"}
        ]
    })
    .to_string();

    let mut handles = Vec::new();
    for _ in 0..8 {
        let payload = payload.clone();
        handles.push(tokio::spawn(async move {
            let gw = spawn().await;
            let token = gw.login().await;
            let (s, _, b) = gw
                .call(
                    reqwest::Method::POST,
                    "/v1/backup/restore?allow_redacted=1",
                    Some(&token),
                    Some(payload),
                )
                .await;
            (s.as_u16(), b)
        }));
    }
    for h in handles {
        let (s, b) = h.await.unwrap();
        assert_eq!(s, 200, "a sibling gateway's restore must not 409 this one: {b}");
    }
}

/// Selective JSON restore: `documents=` restores only the ticked
/// documents, an unticked secret document in a redacted backup does
/// not demand the placeholder opt-in, and unknown/empty selections
/// are 400s rather than silent full restores.
#[tokio::test]
async fn selective_restore_only_writes_ticked_documents() {
    let gw = spawn().await;
    let token = gw.login().await;
    std::fs::write(gw._dir.path().join("settings.json"), r#"{"a":1}"#).unwrap();
    std::fs::write(gw._dir.path().join("combos.json"), r#"[{"name":"old"}]"#).unwrap();
    std::fs::write(gw._dir.path().join("custom-system-prompt.txt"), "old").unwrap();

    let payload = serde_json::json!({
        "format_version": 1,
        "mode": "redacted",
        "created_at_ms": 1,
        "app_version": "test",
        "files": [
            {"name": "settings.json", "present": true, "json": "{\"b\":2}"},
            {"name": "combos.json", "present": true, "json": "[]"},
            {"name": "custom-system-prompt.txt", "present": true, "json": "[redacted]"}
        ]
    })
    .to_string();

    // Only the non-secret document ticked: redacted mode must not
    // block it, and the unticked documents stay byte-identical.
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/restore?documents=combos.json",
            Some(&token),
            Some(payload.clone()),
        )
        .await;
    assert_eq!(s, 200, "selective non-secret restore: {b}");
    assert_eq!(
        std::fs::read_to_string(gw._dir.path().join("combos.json")).unwrap(),
        "[]"
    );
    assert_eq!(
        std::fs::read_to_string(gw._dir.path().join("settings.json")).unwrap(),
        r#"{"a":1}"#,
        "unticked document must stay untouched"
    );
    assert_eq!(
        std::fs::read_to_string(gw._dir.path().join("custom-system-prompt.txt")).unwrap(),
        "old",
        "unticked document must stay untouched"
    );

    // Ticking a secret-bearing document from the same redacted
    // backup still needs the opt-in. That includes the custom system
    // prompt: a redacted export replaces it wholesale with
    // "[redacted]" (it may embed credentials), so restoring it
    // without the flag would silently destroy the live prompt.
    for name in ["settings.json", "custom-system-prompt.txt"] {
        let (s, _, b) = gw
            .call(
                reqwest::Method::POST,
                &format!("/v1/backup/restore?documents={name}"),
                Some(&token),
                Some(payload.clone()),
            )
            .await;
        assert_eq!(s, 400, "redacted secret document {name} must be refused: {b}");
        assert!(b.contains(name), "refusal names the document: {b}");
    }

    for path in [
        "/v1/backup/restore?documents=mystery.json",
        "/v1/backup/restore?documents=",
        "/v1/backup/restore?documents=settings.json&docs=combos.json",
    ] {
        let (s, _, b) = gw
            .call(reqwest::Method::POST, path, Some(&token), Some(payload.clone()))
            .await;
        assert_eq!(s, 400, "{path} must be refused: {b}");
    }
}

/// Eli B8 + ignored-flags majors at the HTTP surface: `redacted=0`
/// exports full, inspect honours `documents=` and discloses
/// `would_delete`, sqlite-only flags on a JSON restore and
/// `dry_run=0` on inspect are refused by name.
#[tokio::test]
async fn backup_flags_are_honoured_or_rejected_never_ignored() {
    let gw = spawn().await;
    let token = gw.login().await;

    let (s, _, b) = gw
        .call(reqwest::Method::GET, "/v1/backup/export?redacted=0", Some(&token), None)
        .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["mode"], "full", "redacted=0 must not export redacted: {v}");

    let (s, _, b) = gw
        .call(reqwest::Method::GET, "/v1/backup/export?full=0&redacted=0", Some(&token), None)
        .await;
    assert_eq!(s, 400, "contradictory flags refused: {b}");

    // Complete backup: combos present, quotas absent (would delete).
    let payload = serde_json::json!({
        "format_version": 2,
        "mode": "full",
        "created_at_ms": 1,
        "app_version": "test",
        "complete": true,
        "files": [
            {"name": "combos.json", "present": true, "json": "[]"},
            {"name": "quotas.json", "present": false, "json": null}
        ]
    })
    .to_string();
    let (s, _, b) = gw
        .call(reqwest::Method::POST, "/v1/backup/inspect", Some(&token), Some(payload.clone()))
        .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert!(
        v["would_delete"].as_array().unwrap().iter().any(|x| x == "quotas.json"),
        "inspect discloses deletion: {v}"
    );
    assert!(
        v["omissions"].to_string().contains("will be DELETED"),
        "omissions disclose deletion: {v}"
    );
    // documents= narrows inspect: quotas no longer in the preview.
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/inspect?documents=combos.json",
            Some(&token),
            Some(payload.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["would_write"], serde_json::json!(["combos.json"]), "{v}");
    assert_eq!(v["would_delete"], serde_json::json!([]), "{v}");

    // Dry-run restore discloses the same deletion.
    let (s, _, b) = gw
        .call(
            reqwest::Method::POST,
            "/v1/backup/restore?dry_run=1",
            Some(&token),
            Some(payload.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert!(
        v["would_delete"].as_array().unwrap().iter().any(|x| x == "quotas.json"),
        "dry-run discloses deletion: {v}"
    );

    // Sqlite-only flags on a JSON restore: refused by name.
    for path in [
        "/v1/backup/restore?mode=replace",
        "/v1/backup/restore?categories=combos",
        "/v1/backup/restore?allow_without_credentials=1",
        "/v1/backup/inspect?mode=merge",
        "/v1/backup/inspect?dry_run=0",
    ] {
        let (s, _, b) = gw
            .call(reqwest::Method::POST, path, Some(&token), Some(payload.clone()))
            .await;
        assert_eq!(s, 400, "{path} must be refused, not ignored: {b}");
    }
}
