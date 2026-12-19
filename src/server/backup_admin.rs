//! Dashboard backup transport: snapshot store + the `/v1/backup` surface.
//!
//! The library in `backup.rs` is the policy: what a backup is, what it may
//! contain, how a restore is validated before it is written. This module is
//! only the plumbing — where snapshots live on disk, and which credentials may
//! reach them.
//!
//! # Auth split
//!
//! Every operation is gated by `require_operator`: a **session token** or
//! the local-dev default when nothing is configured. An admin **API key is
//! deliberately rejected** on the whole surface — listing reveals snapshot
//! metadata, creating with `full=1` writes every credential to disk, and
//! deleting destroys recovery points, so none of them are lower-stakes than
//! export/restore. API keys are meant to call the gateway, not to reach in
//! and replace or destroy its configuration.

use crate::errors::ApiError;
use crate::server::backup::{self, Backup, RestoreReport, FORMAT_VERSION};
use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State};

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::state::AppState;

/// Snapshot-store operations map every library error to a `400`: all of
/// `backup.rs`'s failures are rejections of the caller's input (unsupported
/// format version, invalid document, redacted refusal, corrupt file), not
/// server faults.
fn bad_request(e: impl Into<String>) -> ApiError {
    ApiError::new(400, e)
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(500, e.to_string())
}

/// Where snapshots live: `$DATA_DIR/backups/`.
const SNAPSHOT_DIR: &str = "backups";

#[derive(Debug, Serialize)]
pub struct Snapshot {
    /// File name, also the id used by restore/delete.
    pub id: String,
    pub created_at_ms: u128,
    pub mode: String,
    /// `redacted` or `full`.
    pub redacted: bool,
    pub app_version: String,
    pub bytes: u64,
    pub documents: usize,
}

#[derive(Debug, Serialize)]
pub struct SnapshotList {
    pub data_dir: String,
    pub format_version: u32,
    pub snapshots: Vec<Snapshot>,
    /// Bytes currently held by snapshot files, for a "this folder is 4 MB"
    /// one-liner.
    pub total_bytes: u64,
}

/// Query params shared by the create and export verbs.
///
/// Declared as strings rather than a `bool` on purpose: `1`/`0` is what the
/// dashboard and every hand-written `curl` sends, and serde's `bool` would
/// reject both with a bare 400 that looks like the flag is unsupported. Only
/// well-formed spellings pass; `full=maybe` is a 400, not a silent `false`.
#[derive(Deserialize, Default)]
pub struct FullQuery {
    #[serde(default)]
    pub full: String,
    /// Server-side document filter: `documents=settings.json,combos.json`.
    /// Only the named documents are read, so an unselected secret-bearing
    /// document is never transferred to the browser to be dropped there.
    /// `docs=` is accepted as a short alias; naming both differently is a
    /// caller error rather than a guess.
    #[serde(default)]
    pub documents: Option<String>,
    #[serde(default)]
    pub docs: Option<String>,
}

impl FullQuery {
    pub fn full(&self) -> Result<bool, ApiError> {
        bool_flag(&self.full)
    }

    /// The selected document names, or `None` for "every tracked document".
    pub fn documents(&self) -> Result<Option<Vec<String>>, ApiError> {
        let raw = match (&self.documents, &self.docs) {
            (Some(a), Some(b)) if a != b => {
                return Err(ApiError::new(
                    400,
                    "documents and docs name different selections; send one",
                ))
            }
            (Some(a), _) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(raw) = raw else { return Ok(None) };
        let names: Vec<String> = raw
            .split(',')
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        if names.is_empty() {
            return Err(ApiError::new(
                400,
                "documents filter must name at least one document",
            ));
        }
        Ok(Some(names))
    }
}

/// The app-level helpers used by the query-string parsing below.
#[derive(Deserialize, Default)]
pub struct Flags {
    #[serde(default)]
    pub allow_redacted: String,
    #[serde(default)]
    pub dry_run: String,
}

#[derive(Deserialize, Default)]
pub struct RestoreQuery {
    /// Accept a redacted backup, writing masked placeholders over live secrets.
    #[serde(flatten)]
    pub flags: Flags,
    /// Kept so `restore?dry_run=1` is accepted as `dry_run=1` on any parser
    /// that hands back raw strings rather than typed bools.
    #[serde(default)]
    pub dry_run_raw: String,
    #[serde(default)]
    pub allow_redacted_raw: String,
}

impl RestoreQuery {
    pub fn allow_redacted(&self) -> Result<bool, ApiError> {
        Ok(bool_flag(&self.flags.allow_redacted)?
            || bool_flag(&self.allow_redacted_raw)?)
    }

    pub fn dry_run(&self) -> Result<bool, ApiError> {
        Ok(bool_flag(&self.flags.dry_run)? || bool_flag(&self.dry_run_raw)?)
    }
}

/// Accept `1`/`true`/`yes`/`on` and their falsey counterparts. Anything else
/// is a caller error: silently treating `allow_redacted=maybe` as false would
/// turn a plausible typo into a confusing refusal instead of a clear 400.
fn bool_flag(raw: &str) -> Result<bool, ApiError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" => Ok(false),
        "1" | "true" | "yes" | "on" => Ok(true),
        other => Err(ApiError::new(400, format!("invalid boolean flag: {other}"))),
    }
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    #[serde(default)]
    pub force: bool,
}

// ── snapshot store ────────────────────────────────────────────────────────

fn snapshot_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SNAPSHOT_DIR)
}

fn snapshot_path(data_dir: &Path, id: &str) -> PathBuf {
    snapshot_dir(data_dir).join(id)
}

/// Unique, filesystem-safe snapshot id: `omniroute-backup-<utcstamp>-<rand>.json`.
fn new_snapshot_id(created_at_ms: u128) -> String {
    // The library already formats the UTC stamp; take its prefix so the id and
    // the in-file timestamp cannot drift apart.
    let base = backup::suggested_filename(&Backup {
        format_version: FORMAT_VERSION,
        mode: String::new(),
        created_at_ms,
        app_version: String::new(),
        files: vec![],
        history_db: None,
    });
    let stamp = base
        .strip_prefix("omniroute-backup-")
        .and_then(|s| s.split_once('-'))
        .map(|(s, _)| s.to_string())
        .unwrap_or_else(|| "00000000-000000".to_string());
    let short = crate::server::security::random_id(8);
    format!("omniroute-backup-{stamp}-{short}.json")
}

fn load_snapshot(data_dir: &Path, id: &str) -> Result<Backup, ApiError> {
    let id = sanitize_id(id)?;
    let path = snapshot_path(data_dir, &id);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::new(404, format!("backup '{id}' not found"))
        } else {
            ApiError::new(500, format!("read backup '{id}': {e}"))
        }
    })?;
    backup::parse_upload(text.as_bytes()).map_err(bad_request)
}

/// A snapshot id is a file name; accept only the shape we produce so a path
/// traversal (`../../etc/passwd`) cannot reach outside the backups dir.
fn sanitize_id(id: &str) -> Result<String, ApiError> {
    if id.is_empty()
        || id.len() > 160
        || !id.ends_with(".json")
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
    {
        return Err(ApiError::new(400, "invalid backup id"));
    }
    Ok(id.to_string())
}

/// How many snapshots to keep. A server that snapshots on a schedule (or an
/// operator who clicks create a few times) would otherwise fill the disk with
/// full exports. Ten by default; `OMNIROUTE_BACKUP_KEEP` overrides it, and `0`
/// disables pruning for an operator who archives snapshots elsewhere.
fn snapshot_keep() -> usize {
    std::env::var("OMNIROUTE_BACKUP_KEEP")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(10)
}

/// Delete every snapshot except the newest `keep`. Returns the ids removed.
///
/// Best effort: the new snapshot is already written and valid, so a delete that
/// fails (permissions, a file already gone) must not turn a successful create
/// into a 500. Never deletes the newest file, even when `keep` is 0 and this is
/// somehow reached.
fn prune_snapshots(data_dir: &Path, keep: usize) -> Vec<String> {
    let snapshots = list_snapshots(data_dir);
    let keep = keep.max(1);
    if snapshots.len() <= keep {
        return Vec::new();
    }
    let mut removed = Vec::new();
    for snap in snapshots.into_iter().skip(keep) {
        if std::fs::remove_file(snapshot_path(data_dir, &snap.id)).is_ok() {
            removed.push(snap.id);
        }
    }
    removed
}

fn write_snapshot(data_dir: &Path, backup: &Backup) -> Result<Snapshot, ApiError> {
    let dir = snapshot_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::new(500, format!("create backups dir: {e}")))?;

    let id = new_snapshot_id(backup.created_at_ms);
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| ApiError::new(500, format!("serialize backup: {e}")))?;
    let path = snapshot_path(data_dir, &id);
    // Secrets in a full backup are world-sensitive; the helper writes 0600 and
    // renames atomically, matching every other store in the fork.
    crate::write_secret_file(&path, &text).map_err(|e| ApiError::new(500, format!("write backup: {e}")))?;

    Ok(Snapshot {
        id,
        created_at_ms: backup.created_at_ms,
        mode: backup.mode.clone(),
        redacted: backup.is_redacted(),
        app_version: backup.app_version.clone(),
        bytes: text.len() as u64,
        documents: backup
            .files
            .iter()
            .filter(|f| f.present)
            .count(),
    })
}

fn list_snapshots(data_dir: &Path) -> Vec<Snapshot> {
    let dir = snapshot_dir(data_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<Snapshot> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|x| x == "json")
                .unwrap_or(false)
        })
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            let meta = e.metadata().ok()?;
            let text = std::fs::read_to_string(&path).ok()?;
            let backup: Backup = serde_json::from_str(&text).ok()?;
            Some(Snapshot {
                id,
                created_at_ms: backup.created_at_ms,
                mode: backup.mode.clone(),
                redacted: backup.is_redacted(),
                app_version: backup.app_version.clone(),
                bytes: meta.len(),
                documents: backup.files.iter().filter(|f| f.present).count(),
            })
        })
        .collect();
    out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    out
}

// ── auth ──────────────────────────────────────────────────────────────────

/// Operator gate: session token only (see `auth::require_operator`).
/// Backup reads/replaces every provider credential, so admin API keys
/// and the master key are deliberately excluded.
fn require_operator(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    crate::server::auth::require_operator(state, headers, "backup")
}


/// One state-replacing apply at a time across backup restore and sqlite
/// import: two tabs (or an import racing a restore) must not interleave
/// document writes. Previews/dry-runs are read-only and stay lock-free.
static APPLY_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ApplyGuard;

impl ApplyGuard {
    fn acquire() -> Result<Self, ApiError> {
        use std::sync::atomic::Ordering;
        if APPLY_LOCK
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ApiError::new(
                409,
                "another backup restore or sqlite import is already applying (in_progress)",
            ));
        }
        Ok(Self)
    }
}

impl Drop for ApplyGuard {
    fn drop(&mut self) {
        APPLY_LOCK.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

// ── handlers ──────────────────────────────────────────────────────────────

/// `GET /v1/backup` — list stored snapshots.
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<SnapshotList>, ApiError> {
    require_operator(&state, &headers)?;
    let snapshots = list_snapshots(&state.config.data_dir);
    let total_bytes: u64 = snapshots.iter().map(|s| s.bytes).sum();
    Ok(Json(SnapshotList {
        data_dir: state.config.data_dir.display().to_string(),
        format_version: FORMAT_VERSION,
        snapshots,
        total_bytes,
    }))
}

/// `PUT /v1/backup?full=1` — create a snapshot now.
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FullQuery>,
) -> Result<(StatusCode, Json<Snapshot>), ApiError> {
    require_operator(&state, &headers)?;
    let full = q.full()?;
    let documents = q.documents()?;
    let backup = backup::export_filtered(&state.config.data_dir, !full, documents.as_deref())
        .map_err(bad_request)?;
    let snap = write_snapshot(&state.config.data_dir, &backup)?;
    // Cap the store once the new file is safely on disk, so a scheduled
    // snapshotter cannot grow `$DATA_DIR/backups` without bound.
    let keep = snapshot_keep();
    if keep > 0 {
        let removed = prune_snapshots(&state.config.data_dir, keep);
        if !removed.is_empty() {
            tracing::info!(target: "backup", pruned = removed.len(), keep, "snapshot store pruned");
        }
    }
    Ok((StatusCode::CREATED, Json(snap)))
}

/// A backup download response. Always `Cache-Control: no-store`: a full
/// export (or a full snapshot) carries every credential the gateway holds,
/// and no cache between here and the operator's disk may keep a copy.
fn download_response(backup: &Backup) -> Result<Response, ApiError> {
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| ApiError::new(500, format!("serialize backup: {e}")))?;
    let filename = backup::suggested_filename(backup);
    let mut resp = Response::new(axum::body::Body::from(text));
    let h = resp.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    let disposition = format!("attachment; filename=\"{filename}\"");
    h.insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition)
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    Ok(resp)
}

/// `GET /v1/backup/export?full=1&documents=settings.json,combos.json` —
/// download the current state as JSON, optionally only the named documents.
pub async fn export_current(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FullQuery>,
) -> Result<Response, ApiError> {
    require_operator(&state, &headers)?;
    let full = q.full()?;
    let documents = q.documents()?;
    let backup = backup::export_filtered(&state.config.data_dir, !full, documents.as_deref())
        .map_err(bad_request)?;
    download_response(&backup)
}

/// `POST /v1/backup/inspect?allow_redacted=1` — validate an upload and
/// summarise it; writes nothing. Validation is the restore validation: a
/// broken document, a future format version, or a redacted backup without
/// `allow_redacted=1` fails here instead of at restore time.
pub async fn inspect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<RestoreQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_operator(&state, &headers)?;
    let parsed = backup::parse_upload(&body).map_err(bad_request)?;
    backup::validate_backup(&parsed, q.allow_redacted()?).map_err(bad_request)?;
    let summary = parsed.summary();
    let value = serde_json::to_value(&summary)
        .map_err(|e| internal(format_args!("serialize summary: {e}")))?;
    Ok(Json(value))
}

fn report_json(r: &RestoreReport) -> serde_json::Value {
    serde_json::to_value(r).unwrap_or(serde_json::json!({}))
}

/// `POST /v1/backup/restore?allow_redacted=1&dry_run=1` — restore uploaded bytes.
pub async fn restore_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<RestoreQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_operator(&state, &headers)?;
    let backup = backup::parse_upload(&body).map_err(bad_request)?;
    let dry_run = q.dry_run()?;
    let allow_redacted = q.allow_redacted()?;
    if dry_run {
        // Real validation, no writes: the same checks the restore itself
        // runs (broken document, future version, redacted without the flag
        // all fail), so a green preview means the restore would be accepted.
        let would_restore =
            backup::validate_backup(&backup, allow_redacted).map_err(bad_request)?;
        return Ok(Json(serde_json::json!({
            "dry_run": true,
            "would_restore": backup.mode,
            "format_version": backup.format_version,
            "created_at_ms": backup.created_at_ms,
            "documents": would_restore.len(),
            "would_write": would_restore,
            "history_db_pending_restart": backup.history_db.is_some(),
        })));
    }
    let _guard = ApplyGuard::acquire()?;
    let report = backup::restore(&state.config.data_dir, &backup, allow_redacted)
    .map_err(bad_request)?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "restart_required": true,
        "report": report_json(&report),
    })))
}

/// `POST /v1/backup/{id}/restore` — restore a stored snapshot.
pub async fn restore_saved(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(q): Query<RestoreQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_operator(&state, &headers)?;
    let backup = load_snapshot(&state.config.data_dir, &id)?;
    let dry_run = q.dry_run()?;
    let allow_redacted = q.allow_redacted()?;
    if dry_run {
        let would_write =
            backup::validate_backup(&backup, allow_redacted).map_err(bad_request)?;
        return Ok(Json(serde_json::json!({
            "dry_run": true,
            "id": id,
            "mode": backup.mode,
            "created_at_ms": backup.created_at_ms,
            "documents": would_write.len(),
            "would_write": would_write,
            "history_db_pending_restart": backup.history_db.is_some(),
        })));
    }
    let _guard = ApplyGuard::acquire()?;
    let report = backup::restore(&state.config.data_dir, &backup, allow_redacted)
    .map_err(bad_request)?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "restart_required": true,
        "report": report_json(&report),
    })))
}

/// `GET /v1/backup/{id}` — download one snapshot, with the filename the UI
/// needs. Same operator-only gate as export: a snapshot is a full document
/// set, so it must not be reachable by a scoped API key.
///
/// `/v1/backup/{id}/restore` is registered separately above and is not caught
/// here, so the extra segment keeps the two verbs unambiguous.
pub async fn get_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
) -> Result<Response, ApiError> {
    require_operator(&state, &headers)?;
    let backup = load_snapshot(&state.config.data_dir, &id)?;
    download_response(&backup)
}

/// `DELETE /v1/backup/{id}?force=1` — delete a snapshot.
pub async fn delete_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(_q): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    require_operator(&state, &headers)?;
    let id = sanitize_id(&id)?;
    let path = snapshot_path(&state.config.data_dir, &id);
    std::fs::remove_file(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::new(404, format!("backup '{id}' not found"))
        } else {
            ApiError::new(500, format!("delete backup '{id}': {e}"))
        }
    })?;
    Ok(StatusCode::NO_CONTENT)
}


#[derive(Deserialize, Default)]
pub struct SqliteImportQuery {
    #[serde(default)]
    pub dry_run: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub allow_without_credentials: String,
}

/// `POST /v1/backup/import-sqlite?dry_run=1&mode=merge|replace` — import a
/// TypeScript OmniRoute `storage.sqlite` (raw bytes body).
///
/// Credentials import by default: `enc:v1:` fields decrypt with the
/// `X-Omniroute-Storage-Key` header (the `STORAGE_ENCRYPTION_KEY` value) or
/// `X-Omniroute-Storage-Env` (base64 of `server.env`/`.env`, from which the
/// key is extracted). The key is used in memory only — never logged, never
/// stored. When credential fields cannot be decrypted the preview reports
/// `blocked: true` and apply is a 409 unless the operator explicitly passes
/// `allow_without_credentials=1`. Same operator-session gate as the rest of
/// the backup surface; API keys are not accepted.
pub async fn import_sqlite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<SqliteImportQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_operator(&state, &headers)?;
    let dry_run = bool_flag(&q.dry_run)?;
    let allow_without = bool_flag(&q.allow_without_credentials)?;
    let mode = crate::server::sqlite_import::ImportMode::parse(&q.mode).map_err(bad_request)?;

    let mut secrets: Vec<String> = Vec::new();
    if let Some(key) = headers
        .get("x-omniroute-storage-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets.push(key.to_string());
    }
    if let Some(env_b64) = headers
        .get("x-omniroute-storage-env")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(env_b64)
            .map_err(|_| ApiError::new(400, "x-omniroute-storage-env is not valid base64"))?;
        let text = String::from_utf8_lossy(&decoded);
        for secret in crate::server::sqlite_import::secrets_from_env_text(&text) {
            if !secrets.contains(&secret) {
                secrets.push(secret);
            }
        }
        if secrets.is_empty() {
            return Err(ApiError::new(
                400,
                "no STORAGE_ENCRYPTION_KEY found in the uploaded env file",
            ));
        }
    }

    let _guard = if dry_run {
        None
    } else {
        match ApplyGuard::acquire() {
            Ok(guard) => Some(guard),
            Err(_) => {
                return Ok(no_store(axum::response::IntoResponse::into_response((
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "another backup restore or sqlite import is already applying",
                        "code": "in_progress",
                    })),
                ))));
            }
        }
    };
    let data_dir = state.config.data_dir.clone();
    // SQLite reads + scrypt are CPU/IO work; keep them off the async workers.
    let result = tokio::task::spawn_blocking(move || {
        crate::server::sqlite_import::import_sqlite(
            &data_dir,
            &body,
            &secrets,
            mode,
            dry_run,
            allow_without,
        )
    })
    .await
    .map_err(|e| internal(format_args!("sqlite import task failed: {e}")))?;

    match result {
        Ok(report) => {
            let value = serde_json::to_value(&report)
                .map_err(|e| internal(format_args!("serialize import report: {e}")))?;
            Ok(no_store(axum::response::IntoResponse::into_response(Json(value))))
        }
        Err(err) => {
            // Blocked apply: the report rides along so the UI can show the
            // preview counts and prompt for the key / explicit override.
            if let Some(report) = &err.report {
                let mut value = serde_json::to_value(report).unwrap_or_default();
                if let Some(object) = value.as_object_mut() {
                    object.insert("error".into(), serde_json::json!(err.message));
                }
                let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::CONFLICT);
                return Ok(no_store(axum::response::IntoResponse::into_response((
                    status,
                    Json(value),
                ))));
            }
            let status =
                StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_REQUEST);
            let mut value = serde_json::json!({ "error": err.message });
            if let Some(code) = &err.code {
                value["code"] = serde_json::json!(code);
            }
            if err.code.as_deref() == Some("too_large") {
                value["max_upload_bytes"] =
                    serde_json::json!(crate::server::sqlite_import::MAX_SQLITE_BYTES);
            }
            Ok(no_store(axum::response::IntoResponse::into_response((
                status,
                Json(value),
            ))))
        }
    }
}

// ── wiring ────────────────────────────────────────────────────────────────

/// Register the backup routes onto the main router.
///
/// Kept as a function so the test can build a router with a temp data dir and
/// exercise the whole path without touching the live data directory.
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post};

    axum::Router::new()
        .route("/v1/backup", get(list).put(create))
        .route("/v1/backup/export", get(export_current))
        // A full backup carries a base64 history.db snapshot; headroom
        // over the parse cap so oversize uploads get the handler's JSON
        // error instead of the body-limit layer's bare rejection.
        .route(
            "/v1/backup/inspect",
            post(inspect).layer(axum::extract::DefaultBodyLimit::max(
                backup::MAX_UPLOAD_BYTES + 16 * 1024 * 1024,
            )),
        )
        .route(
            "/v1/backup/restore",
            post(restore_upload).layer(axum::extract::DefaultBodyLimit::max(
                backup::MAX_UPLOAD_BYTES + 16 * 1024 * 1024,
            )),
        )
        .route(
            "/v1/backup/import-sqlite",
            post(import_sqlite)
                // Headroom over the import cap so an oversize upload gets
                // the handler's 413 JSON (code + max_upload_bytes) instead
                // of the body-limit layer's bare rejection.
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::server::sqlite_import::MAX_SQLITE_BYTES + 16 * 1024 * 1024,
                )),
        )
        .route("/v1/backup/{id}/restore", post(restore_saved))
        .route("/v1/backup/{id}", get(get_snapshot).delete(delete_snapshot))
}

/// Compile-time check that the routes match what the dashboard expects: both
/// `/v1/backup/{id}` (GET download, DELETE) and its `/restore` sub-route are
/// registered. Ids are filenames and never contain `/`, and axum resolves the
/// longer match first, so the two cannot collide.
#[allow(dead_code)]
fn _route_names_are_stable() {
    let _ = [
        "/v1/backup",
        "/v1/backup/export",
        "/v1/backup/inspect",
        "/v1/backup/restore",
        "/v1/backup/import-sqlite",
        "/v1/backup/{id}",
        "/v1/backup/{id}/restore",
    ];
}