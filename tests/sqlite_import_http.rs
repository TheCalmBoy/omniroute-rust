//! End-to-end tests for `POST /v1/backup/import-sqlite`.
//!
//! A synthetic TS `storage.sqlite` (one encrypted credential, one plaintext
//! connection, one combo, one hash-only gateway key) is driven through the
//! real router: preview blocks without the key, apply is a 409, and with
//! `X-Omniroute-Storage-Key` the credential lands decrypted on disk.

use omniroute_rust::config::Config;
use omniroute_rust::state::AppState;
use serde_json::Value;

const SECRET: &str = "http-test-storage-secret";

fn enc_v1(plaintext: &str) -> String {
    use aes_gcm::aead::{Aead, KeyInit};
    type Aes256Gcm16 = aes_gcm::AesGcm<aes_gcm::aes::Aes256, aes_gcm::aead::consts::U16>;
    let params = scrypt::Params::new(14, 8, 1, 32).unwrap();
    let mut key = [0u8; 32];
    scrypt::scrypt(
        SECRET.as_bytes(),
        b"omniroute-field-encryption-v1",
        &params,
        &mut key,
    )
    .unwrap();
    let cipher = Aes256Gcm16::new_from_slice(&key).unwrap();
    let iv = [3u8; 16];
    let sealed = cipher
        .encrypt(aes_gcm::Nonce::from_slice(&iv), plaintext.as_bytes())
        .unwrap();
    let (ct, tag) = sealed.split_at(sealed.len() - 16);
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!("enc:v1:{}:{}:{}", hex(&iv), hex(ct), hex(tag))
}

fn fixture_db() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("storage.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE provider_connections (id TEXT PRIMARY KEY, provider TEXT NOT NULL,
           auth_type TEXT, name TEXT, priority INTEGER DEFAULT 0, is_active INTEGER DEFAULT 1,
           api_key TEXT, provider_specific_data TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, data TEXT NOT NULL,
           created_at TEXT, updated_at TEXT);
         CREATE TABLE api_keys (id TEXT PRIMARY KEY, name TEXT NOT NULL, key TEXT NOT NULL UNIQUE,
           key_hash TEXT, created_at TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO provider_connections (id,provider,name,is_active,api_key,created_at,updated_at)
         VALUES ('c1','openai','Main',1,?1,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        rusqlite::params![enc_v1("sk-http-imported-key")],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO combos VALUES ('cb1','daily',?1,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        rusqlite::params![serde_json::json!({"strategy":"priority","models":["openai/gpt-x"]}).to_string()],
    )
    .unwrap();
    let hash = "b".repeat(64);
    conn.execute(
        "INSERT INTO api_keys (id,name,key,key_hash,created_at) VALUES ('k1','old',?1,?1,'2026-01-01T00:00:00Z')",
        rusqlite::params![hash],
    )
    .unwrap();
    drop(conn);
    std::fs::read(&path).unwrap()
}

struct Gateway {
    base: String,
    dir: tempfile::TempDir,
}

async fn spawn() -> Gateway {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        port: 0,
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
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
        dir,
    }
}

impl Gateway {
    async fn login(&self) -> String {
        let res = reqwest::Client::new()
            .post(format!("{}/v1/auth/login", self.base))
            .json(&serde_json::json!({"password": "CHANGEME"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        res.headers()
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

    async fn import(
        &self,
        token: Option<&str>,
        query: &str,
        key: Option<&str>,
        body: Vec<u8>,
    ) -> (u16, Value) {
        let mut req = reqwest::Client::new()
            .post(format!("{}/v1/backup/import-sqlite?{query}", self.base))
            .header("content-type", "application/octet-stream")
            .body(body);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if let Some(key) = key {
            req = req.header("x-omniroute-storage-key", key);
        }
        let res = req.send().await.unwrap();
        let status = res.status().as_u16();
        let value: Value = res.json().await.unwrap_or(Value::Null);
        (status, value)
    }
}

#[tokio::test]
async fn sqlite_import_blocks_without_key_and_imports_with_it() {
    let gw = spawn().await;
    let bytes = fixture_db();

    // No session: refused before anything is read.
    let (status, _) = gw.import(None, "dry_run=1", None, bytes.clone()).await;
    assert!(status == 401 || status == 403, "got {status}");

    let token = gw.login().await;

    // Preview without the key: blocked, counts shown, nothing written.
    let (status, report) = gw
        .import(Some(&token), "dry_run=1&mode=merge", None, bytes.clone())
        .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["blocked"], true);
    assert_eq!(report["credentials"]["encrypted_fields"], 1);
    assert_eq!(report["credentials"]["undecryptable_fields"], 1);
    assert_eq!(report["counts"]["provider_connections"], 1);
    assert!(!gw.dir.path().join("provider-connections.json").exists());

    // Apply without the key: 409 with the report, still nothing written.
    let (status, report) = gw
        .import(Some(&token), "mode=merge", None, bytes.clone())
        .await;
    assert_eq!(status, 409, "{report}");
    assert_eq!(report["blocked"], true);
    assert!(!gw.dir.path().join("provider-connections.json").exists());

    // With the key: credential decrypts and lands; hash-only key skipped.
    let (status, report) = gw
        .import(Some(&token), "mode=merge", Some(SECRET), bytes)
        .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["blocked"], false);
    assert_eq!(report["credentials"]["decrypted_fields"], 1);
    assert_eq!(report["imported"]["provider_connections"], 1);
    assert_eq!(report["imported"]["combos"], 1);
    assert_eq!(report["imported"]["api_keys"], 0);
    assert_eq!(report["restart_required"], true);

    let conns = std::fs::read_to_string(gw.dir.path().join("provider-connections.json")).unwrap();
    assert!(conns.contains("sk-http-imported-key"), "{conns}");
    assert!(!conns.contains("enc:v1:"));
}

#[tokio::test]
async fn unified_restore_detects_sqlite_by_magic_and_cleans_temp() {
    // Pedro's TS database is 1 GB: the cap must clear it, and restore must
    // stream to disk rather than hold the body in RAM.
    assert!(omniroute_rust::server::sqlite_import::MAX_SQLITE_BYTES >= 16 * 1024 * 1024 * 1024);
    let gw = spawn().await;
    let token = gw.login().await;
    let res = reqwest::Client::new()
        .post(format!("{}/v1/backup/restore?dry_run=1&mode=merge", gw.base))
        .bearer_auth(&token)
        .header("content-type", "application/octet-stream")
        .body(fixture_db())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let report: Value = res.json().await.unwrap();
    assert_eq!(report["format"], "sqlite");
    assert_eq!(report["blocked"], true);
    let leftovers: Vec<_> = std::fs::read_dir(gw.dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".restore-upload-"))
        .collect();
    assert!(leftovers.is_empty(), "temp upload not cleaned: {leftovers:?}");
}
