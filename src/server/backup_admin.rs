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
#[allow(clippy::result_large_err)]
fn bad_request(e: impl Into<String>) -> ApiError {
    ApiError::new(400, e)
}

#[allow(clippy::result_large_err)]
fn export_error(e: String) -> ApiError {
    let lower = e.to_ascii_lowercase();
    if lower.contains("no space") || lower.contains("disk full") {
        ApiError::new(507, e)
    } else if lower.contains("could not be read")
        || lower.contains("history.db could not")
        || lower.contains("history.db snapshot")
        || lower.contains("refusing export")
        || lower.contains("refusing to export")
        || lower.contains("is not valid json")
    {
        ApiError::new(500, e)
    } else {
        ApiError::new(400, e)
    }
}

fn restore_space_required(declared: u64) -> u64 {
    declared
        .saturating_mul(2)
        .saturating_add(1024 * 1024)
}

#[cfg(test)]
fn upload_stream_limit(available: Option<u64>) -> u64 {
    upload_stream_limit_for(available, false)
}

/// Inspect/dry-run write only the upload temp, so they need temp
/// headroom only — not the apply headroom (documents + snapshot)
/// that made a small dry-run impossible under 256MiB free (GAP6 G1).
fn upload_stream_limit_for(available: Option<u64>, preview_only: bool) -> u64 {
    match available {
        Some(avail) if preview_only => avail
            .saturating_sub(1024 * 1024)
            .min(16 * 1024 * 1024 * 1024),
        Some(avail) => avail
            .saturating_sub(1024 * 1024)
            .saturating_div(2)
            .min(16 * 1024 * 1024 * 1024),
        None => 16 * 1024 * 1024 * 1024,
    }
}

#[allow(clippy::result_large_err)]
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
    /// Declared mode named as declared, beside the effective
    /// verdict: a stored snapshot whose mode was flipped to
    /// `full` over masked documents lists as effectively
    /// redacted, never as full (Eli BLOCK4 B5/B6).
    pub declared_mode: String,
    pub effectively_redacted: bool,
    /// `redacted` or `full` (effective; kept for existing clients).
    pub redacted: bool,
    /// Unfiltered export or not, whether history rides along, and
    /// what it omits — list/create must name completeness instead
    /// of leaving `complete` to be guessed from the mode.
    pub complete: bool,
    pub history_included: bool,
    pub omissions: Vec<String>,
    pub secret_documents: Vec<String>,
    pub app_version: String,
    pub bytes: u64,
    pub documents: usize,
}

/// One snapshot row from a parsed backup, shared by create and
/// list so the two surfaces can never disagree on provenance.
fn snapshot_of(id: String, backup: &Backup, bytes: u64) -> Snapshot {
    Snapshot {
        id,
        created_at_ms: backup.created_at_ms,
        mode: backup.mode.clone(),
        declared_mode: backup.mode.clone(),
        effectively_redacted: backup.effectively_redacted(),
        redacted: backup.effectively_redacted(),
        complete: backup.complete,
        history_included: backup.history_db.is_some(),
        omissions: backup.omissions(),
        secret_documents: backup::secret_document_names(),
        app_version: backup.app_version.clone(),
        bytes,
        documents: backup.files.iter().filter(|f| f.present).count(),
    }
}

#[derive(Debug, Serialize)]
pub struct InvalidSnapshot {
    pub id: String,
    pub bytes: u64,
    pub error: String,
}

#[derive(Debug, Serialize)]
pub struct SnapshotList {
    pub data_dir: String,
    pub format_version: u32,
    pub snapshots: Vec<Snapshot>,
    /// Snapshot-shaped files that do not parse (corrupt, wrong
    /// shape, symlink). Listed, counted in total_bytes, and reaped
    /// by prune instead of invisible and immortal (GAP6 G7).
    pub invalid_snapshots: Vec<InvalidSnapshot>,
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
/// Unknown params are rejected, not ignored: a typo'd filter
/// (`document=settings.json`) must fail closed with a 400 instead of
/// silently exporting every document, secrets and history included.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FullQuery {
    // Option, not String: `?full=` (present, empty) is a caller
    // error, not the same as no flag at all.
    #[serde(default)]
    pub full: Option<String>,
    #[serde(default)]
    pub redacted: Option<String>,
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
    /// The requested mode, presence-aware: `Some(true)` = full,
    /// `Some(false)` = redacted, `None` = caller default. An explicit
    /// `redacted=0` is a request for a full export, never silently
    /// ignored into a redacted one (Eli major); `full=0` alone keeps
    /// the redacted default. Contradictions are a 400.
    #[allow(clippy::result_large_err)]
    pub fn requested_full(&self) -> Result<Option<bool>, ApiError> {
        match (bool_flag_opt(&self.full)?, bool_flag_opt(&self.redacted)?) {
            (Some(true), Some(true)) => Err(ApiError::new(
                400,
                "full=1 and redacted=1 conflict; pass only one",
            )),
            (Some(false), Some(false)) => Err(ApiError::new(
                400,
                "full=0 and redacted=0 conflict; pass full=1 for a full export or redacted=1 for a redacted one",
            )),
            (Some(full), _) => Ok(Some(full)),
            (None, Some(redacted)) => Ok(Some(!redacted)),
            (None, None) => Ok(None),
        }
    }

    /// Create/export mode: full only when explicitly requested,
    /// redacted by default.
    #[allow(clippy::result_large_err)]
    pub fn full_redacted(&self) -> Result<bool, ApiError> {
        Ok(self.requested_full()?.unwrap_or(false))
    }

    /// The selected document names, or `None` for "every tracked document".
    #[allow(clippy::result_large_err)]
    pub fn documents(&self) -> Result<Option<Vec<String>>, ApiError> {
        parse_documents(&self.documents, &self.docs)
    }
}

/// Shared `documents=`/`docs=` selection parsing for export, snapshot
/// download, and selective restore: absent = every document, present
/// must name at least one, and the two spellings must agree.
#[allow(clippy::result_large_err)]
fn parse_documents(
    documents: &Option<String>,
    docs: &Option<String>,
) -> Result<Option<Vec<String>>, ApiError> {
    let raw = match (documents, docs) {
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

/// The app-level helpers used by the query-string parsing below.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RestoreQuery {
    // Option throughout: a present-but-empty flag (`?mode=`,
    // `?allow_redacted=`) is a 400, never silently the default.
    #[serde(default)]
    pub allow_redacted: Option<String>,
    #[serde(default)]
    pub dry_run: Option<String>,
    /// Sqlite restore only: merge|replace. Rejected by name on a
    /// JSON backup instead of silently ignored.
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub allow_without_credentials: Option<String>,
    #[serde(default)]
    pub categories: Option<String>,
    #[serde(default)]
    pub documents: Option<String>,
    #[serde(default)]
    pub docs: Option<String>,
}

impl RestoreQuery {
    #[allow(clippy::result_large_err)]
    pub fn allow_redacted(&self) -> Result<bool, ApiError> {
        bool_flag(&self.allow_redacted)
    }

    #[allow(clippy::result_large_err)]
    pub fn dry_run(&self) -> Result<bool, ApiError> {
        bool_flag(&self.dry_run)
    }

    #[allow(clippy::result_large_err)]
    pub fn documents(&self) -> Result<Option<Vec<String>>, ApiError> {
        parse_documents(&self.documents, &self.docs)
    }

    /// Flags that only a sqlite import honours. On a JSON backup
    /// they must fail closed by name, never ride along ignored
    /// while the operator believes a merge/category selection
    /// applied (Eli major). `allow_without_credentials=0` is the
    /// default and stays accepted; `=1` is a real request JSON
    /// cannot honour.
    #[allow(clippy::result_large_err)]
    pub fn reject_sqlite_only_flags(&self) -> Result<(), ApiError> {
        reject_empty_flag("mode", &self.mode)?;
        reject_empty_flag("categories", &self.categories)?;
        if self.mode.is_some() {
            return Err(ApiError::new(
                400,
                "mode applies to sqlite imports only; this is a JSON backup",
            ));
        }
        if self.categories.is_some() {
            return Err(ApiError::new(
                400,
                "categories applies to sqlite imports only; use documents= to select JSON backup documents",
            ));
        }
        if bool_flag(&self.allow_without_credentials)? {
            return Err(ApiError::new(
                400,
                "allow_without_credentials applies to sqlite imports only; this is a JSON backup",
            ));
        }
        Ok(())
    }

    /// Flags that only a JSON backup honours, rejected by name on a
    /// sqlite import (`documents=` selection is `categories=` there).
    #[allow(clippy::result_large_err)]
    pub fn reject_json_only_flags(&self) -> Result<(), ApiError> {
        if self.allow_redacted()? {
            return Err(ApiError::new(
                400,
                "allow_redacted applies to JSON backups only; this is a sqlite import",
            ));
        }
        if self.documents.is_some() || self.docs.is_some() {
            return Err(ApiError::new(
                400,
                "documents applies to JSON backups only; use categories= to select sqlite import categories",
            ));
        }
        Ok(())
    }
}

/// Endpoints that take no query options at all: unknown params are
/// a 400, not silently ignored.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EmptyQuery {}

/// Is a staged history restore pending on this host? Preview
/// truth includes its fate (clear/retain/replace), which the
/// uploaded backup alone cannot say.
fn pending_history_present(data_dir: &Path) -> bool {
    std::fs::symlink_metadata(data_dir.join(crate::history::PENDING_RESTORE_FILE)).is_ok()
}

/// Narrow a JSON backup to the operator's document selection, if any.
/// Selection errors (unknown/empty) are 400s before anything is read
/// or written, matching the export filter.
#[allow(clippy::result_large_err)]
fn select_documents(backup: Backup, q: &RestoreQuery) -> Result<Backup, ApiError> {
    match q.documents()? {
        Some(documents) => backup.filtered(&documents).map_err(bad_request),
        None => Ok(backup),
    }
}

/// A present-but-empty flag is a caller error: `?full=` used to
/// read as "no opinion" and `?allow_redacted=` as false, silently
/// turning a truncated URL into a different operation.
#[allow(clippy::result_large_err)]
fn reject_empty_flag(name: &str, raw: &Option<String>) -> Result<(), ApiError> {
    if raw.as_deref().is_some_and(|v| v.trim().is_empty()) {
        return Err(ApiError::new(
            400,
            format!("empty flag: {name}= (pass a value or omit it)"),
        ));
    }
    Ok(())
}

/// Accept `1`/`true`/`yes`/`on` and their falsey counterparts. Anything else
/// is a caller error: silently treating `allow_redacted=maybe` as false would
/// turn a plausible typo into a confusing refusal instead of a clear 400.
/// Absent is false; present-but-empty is an error.
#[allow(clippy::result_large_err)]
fn bool_flag(raw: &Option<String>) -> Result<bool, ApiError> {
    match raw.as_deref().map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("0" | "false" | "no" | "off") => Ok(false),
        Some("1" | "true" | "yes" | "on") => Ok(true),
        Some("") => Err(ApiError::new(400, "empty boolean flag")),
        Some(other) => Err(ApiError::new(400, format!("invalid boolean flag: {other}"))),
    }
}

/// Presence-aware form: absent is `None`, an explicit falsey
/// spelling is `Some(false)` — the difference between "no opinion"
/// and "`redacted=0`, I mean it". Present-but-empty is an error.
#[allow(clippy::result_large_err)]
fn bool_flag_opt(raw: &Option<String>) -> Result<Option<bool>, ApiError> {
    if raw.is_none() {
        Ok(None)
    } else {
        bool_flag(raw).map(Some)
    }
}

/// Snapshot delete takes no options. `force` used to be parsed and
/// discarded, so `?force=0` (or any typo'd param) deleted anyway
/// while looking like a guard; unknown params are now a 400 and
/// `force` itself is refused by name instead of silently ignored.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteQuery {
    #[serde(default)]
    pub force: Option<String>,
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
        complete: false,
        envelope_warnings: Vec::new(),
    });
    let stamp = base
        .strip_prefix("omniroute-backup-")
        .and_then(|s| s.split_once('-'))
        .map(|(s, _)| s.to_string())
        .unwrap_or_else(|| "00000000-000000".to_string());
    let short = crate::server::security::random_id(8);
    format!("omniroute-backup-{stamp}-{short}.json")
}

/// Read a backup file with memory bounded by the upload cap: refuse
/// from metadata before allocating, and cap the read itself so a file
/// that grows between stat and read still cannot exceed the bound.
fn read_backup_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let cap = backup::MAX_UPLOAD_BYTES as u64;
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "backup path is not a regular file",
        ));
    }
    if meta.len() > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("backup file is over the {cap}-byte limit"),
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(cap + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("backup file is over the {cap}-byte limit"),
        ));
    }
    Ok(bytes)
}

#[allow(clippy::result_large_err)]
fn load_snapshot(data_dir: &Path, id: &str) -> Result<Backup, ApiError> {
    let id = sanitize_id(id)?;
    let path = snapshot_path(data_dir, &id);
    let bytes = read_backup_capped(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::new(404, format!("backup '{id}' not found"))
        } else if e.kind() == std::io::ErrorKind::InvalidData {
            ApiError::new(413, format!("backup '{id}': {e}"))
        } else {
            ApiError::new(500, format!("read backup '{id}': {e}"))
        }
    })?;
    let backup = backup::parse_upload(&bytes).map_err(bad_request)?;
    // Same provenance gate as list/restore, at the shared load:
    // a provenance-invalid snapshot (unknown mode, future
    // format, unknown/duplicate/inconsistent documents) must
    // not be downloadable verbatim just because the download
    // path never narrowed or redacted it.
    backup.check_provenance().map_err(bad_request)?;
    Ok(backup)
}

/// A snapshot id is a file name; accept only the shape we produce so a path
/// traversal (`../../etc/passwd`) cannot reach outside the backups dir.
#[allow(clippy::result_large_err)]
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
    let (snapshots, invalid) = list_snapshots_detailed(data_dir);
    let keep = keep.max(1);
    let mut removed = Vec::new();
    // Corrupt/symlink snapshots are reaped by prune: they can never
    // be restored, and leaving them made the store grow invisibly.
    // remove_file on a symlink removes the link, not its target.
    // Only files this store produced are reaped: a foreign .json
    // dropped in backups/ is listed, never deleted, and a snapshot
    // from a newer format_version is kept for the build that can
    // read it instead of being mistaken for corruption.
    for snap in invalid {
        if !snap.id.starts_with("omniroute-backup-") {
            continue;
        }
        let path = snapshot_path(data_dir, &snap.id);
        let future_format = std::fs::symlink_metadata(&path)
            .map(|meta| {
                !meta.file_type().is_symlink() && meta.len() <= backup::MAX_UPLOAD_BYTES as u64
            })
            .unwrap_or(false)
            && read_backup_capped(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value.get("format_version").and_then(|v| v.as_u64()))
                .is_some_and(|version| version > u64::from(FORMAT_VERSION));
        if future_format {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed.push(snap.id);
        }
    }
    // Foreign files that happen to parse as a backup are not this
    // store's to prune either, and must not consume keep slots.
    let owned: Vec<Snapshot> = snapshots
        .into_iter()
        .filter(|snap| snap.id.starts_with("omniroute-backup-"))
        .collect();
    if owned.len() <= keep {
        return removed;
    }
    for snap in owned.into_iter().skip(keep) {
        if std::fs::remove_file(snapshot_path(data_dir, &snap.id)).is_ok() {
            removed.push(snap.id);
        }
    }
    removed
}

#[allow(clippy::result_large_err)]
fn write_snapshot(data_dir: &Path, backup: &Backup) -> Result<Snapshot, ApiError> {
    write_snapshot_with_cap(data_dir, backup, backup::MAX_UPLOAD_BYTES)
}

/// The snapshot store must never mint a backup its own restore
/// path refuses: reads are capped at `MAX_UPLOAD_BYTES`, so a
/// snapshot written over that cap is unrestorable success (and
/// the create handler would then prune older, good snapshots
/// behind it). Serialize and judge the exact bytes first;
/// refusal happens before the directory, file, or any prune.
#[allow(clippy::result_large_err)]
fn write_snapshot_with_cap(
    data_dir: &Path,
    backup: &Backup,
    cap: usize,
) -> Result<Snapshot, ApiError> {
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| ApiError::new(500, format!("serialize backup: {e}")))?;
    if text.len() > cap {
        return Err(ApiError::new(
            413,
            format!(
                "backup snapshot is {} bytes, over the {cap}-byte restore limit; \
                 refusing to write an unrestorable snapshot",
                text.len()
            ),
        ));
    }
    let dir = snapshot_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::new(500, format!("create backups dir: {e}")))?;
    // Snapshots can carry full credentials: the directory itself is
    // owner+group only (0770), never world-traversable, even if an
    // earlier build or a loose umask created it wider. Snapshot
    // files themselves stay 0600 via `write_secret_file`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770))
            .map_err(|e| ApiError::new(500, format!("restrict backups dir permissions: {e}")))?;
    }

    let id = new_snapshot_id(backup.created_at_ms);
    let path = snapshot_path(data_dir, &id);
    // Secrets in a full backup are world-sensitive; the helper writes 0600 and
    // renames atomically, matching every other store in the fork.
    crate::write_secret_file(&path, &text).map_err(|e| ApiError::new(500, format!("write backup: {e}")))?;

    Ok(snapshot_of(id, backup, text.len() as u64))
}

fn list_snapshots_detailed(data_dir: &Path) -> (Vec<Snapshot>, Vec<InvalidSnapshot>) {
    let dir = snapshot_dir(data_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let mut out: Vec<Snapshot> = Vec::new();
    let mut invalid: Vec<InvalidSnapshot> = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        if entry.path().extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        // symlink_metadata: never follow a planted symlink out of
        // the snapshot store (its target must not be read or sized).
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) => {
                invalid.push(InvalidSnapshot { id, bytes: 0, error: format!("unreadable: {e}") });
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            invalid.push(InvalidSnapshot {
                id,
                bytes: meta.len(),
                error: "symlink; target not followed".to_string(),
            });
            continue;
        }
        let bytes = match read_backup_capped(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                invalid.push(InvalidSnapshot {
                    id,
                    bytes: meta.len(),
                    error: format!("unreadable: {e}"),
                });
                continue;
            }
        };
        if bytes.len() > backup::MAX_UPLOAD_BYTES {
            invalid.push(InvalidSnapshot {
                id,
                bytes: meta.len(),
                error: format!(
                    "oversize snapshot: grew past the {}-byte limit while reading",
                    backup::MAX_UPLOAD_BYTES
                ),
            });
            continue;
        }
        // Same provenance gate as restore: unknown/duplicate
        // documents, inconsistent present/absent, unknown mode
        // and future format list as invalid, not as restorable
        // snapshots that only fail when clicked.
        match backup::parse_upload(&bytes)
            .and_then(|backup| backup.check_provenance().map(|_| backup))
        {
            Ok(backup) => out.push(snapshot_of(id, &backup, meta.len())),
            Err(e) => invalid.push(InvalidSnapshot {
                id,
                bytes: meta.len(),
                error: format!("corrupt snapshot: {e}"),
            }),
        }
    }
    out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    invalid.sort_by(|a, b| a.id.cmp(&b.id));
    (out, invalid)
}

// ── auth ──────────────────────────────────────────────────────────────────

/// Operator gate: session token only (see `auth::require_operator`).
/// Backup reads/replaces every provider credential, so admin API keys
/// and the master key are deliberately excluded.
#[allow(clippy::result_large_err)]
fn require_operator(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    crate::server::auth::require_operator(state, headers, "backup")
}

/// Stale operator proof (Eli BLOCK8): the session was evicted
/// (or the open-dev default closed) by a restore/rotation that
/// landed while this request streamed its upload or waited on
/// the writer gate. Nothing was written; log in and retry.
#[allow(clippy::result_large_err)]
fn stale_operator_proof() -> ApiError {
    ApiError::new(
        401,
        "operator session is no longer current; log in again and retry",
    )
}


/// One state-replacing apply at a time across backup restore and sqlite
/// import: two tabs (or an import racing a restore) must not interleave
/// document writes. Previews/dry-runs are read-only and stay lock-free.
///
/// The gate lives on the `AppState`, not in a process-wide static: each
/// gateway instance owns its data dir, so an apply on one instance must
/// never answer another instance's restore with 409. (The static version
/// did exactly that to parallel tests, each with its own gateway —
/// the recurring one-green-one-red CI failure.)
struct ApplyGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl ApplyGuard {
    #[allow(clippy::result_large_err)]
    fn acquire(
        gate: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self, ApiError> {
        use std::sync::atomic::Ordering;
        if gate
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ApiError::new(
                409,
                "another backup restore or sqlite import is already applying (in_progress)",
            ));
        }
        Ok(Self(gate.clone()))
    }
}

impl Drop for ApplyGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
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
#[allow(clippy::result_large_err)]
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(_q): Query<EmptyQuery>,
) -> Result<Json<SnapshotList>, ApiError> {
    require_operator(&state, &headers)?;
    let (snapshots, invalid_snapshots) = list_snapshots_detailed(&state.config.data_dir);
    let total_bytes: u64 = snapshots.iter().map(|s| s.bytes).sum::<u64>()
        + invalid_snapshots.iter().map(|s| s.bytes).sum::<u64>();
    Ok(Json(SnapshotList {
        data_dir: state.config.data_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        format_version: FORMAT_VERSION,
        snapshots,
        invalid_snapshots,
        total_bytes,
    }))
}

/// `PUT /v1/backup?full=1` — create a snapshot now.
#[allow(clippy::result_large_err)]
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FullQuery>,
) -> Result<(StatusCode, Json<Snapshot>), ApiError> {
    // Proof captured before authorization (Eli BLOCK8): the
    // flush below waits on the writer gate, so the proof is
    // rechecked inside that gate and held across flush +
    // export + write — a session evicted by the restore it
    // waited out must not snapshot the restored credentials.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    let full = q.full_redacted()?;
    let documents = q.documents()?;
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        return Err(stale_operator_proof());
    };
    // Same unflushed-counter rule as the pre-restore snapshot:
    // a manual snapshot is an undo point too.
    state.flush_persisted_state();
    let backup = backup::export_filtered_with_session_file(&state.config.data_dir, !full, documents.as_deref(), Some(&state.config.opencode_free_session_memo_file))
        .map_err(export_error)?;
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
    drop(writer_gate);
    state.audit(
        "backup.create",
        format!("id={} mode={} full={full}", snap.id, snap.mode),
        true,
    );
    Ok((StatusCode::CREATED, Json(snap)))
}

/// A backup download response. Always `Cache-Control: no-store`: a full
/// export (or a full snapshot) carries every credential the gateway holds,
/// and no cache between here and the operator's disk may keep a copy.
#[allow(clippy::result_large_err)]
fn download_response(backup: &Backup) -> Result<Response, ApiError> {
    download_response_with_cap(backup, backup::MAX_UPLOAD_BYTES)
}

/// Same honesty gate as `write_snapshot`: every download variant
/// (current export and snapshot download, full/redacted/filtered)
/// hands out a restorable-format file, so a download over the
/// restore cap is an unrestorable backup reported as success.
/// Serialize and judge the exact bytes; refuse by name instead.
#[allow(clippy::result_large_err)]
fn download_response_with_cap(backup: &Backup, cap: usize) -> Result<Response, ApiError> {
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| ApiError::new(500, format!("serialize backup: {e}")))?;
    if text.len() > cap {
        return Err(ApiError::new(
            413,
            format!(
                "backup download is {} bytes, over the {cap}-byte restore limit; \
                 refusing to download an unrestorable backup",
                text.len()
            ),
        ));
    }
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
    // Provenance headers: a download names completeness, declared
    // vs effective redaction, history inclusion and omission
    // count without parsing the body (the omissions themselves
    // are in the inspect/summary surface; header text stays
    // bounded and ASCII-safe).
    let provenance: [(&str, String); 5] = [
        ("x-omniroute-backup-complete", backup.complete.to_string()),
        ("x-omniroute-backup-declared-mode", backup.mode.clone()),
        (
            "x-omniroute-backup-effectively-redacted",
            backup.effectively_redacted().to_string(),
        ),
        (
            "x-omniroute-backup-history-included",
            backup.history_db.is_some().to_string(),
        ),
        (
            "x-omniroute-backup-omissions-count",
            backup.omissions().len().to_string(),
        ),
    ];
    for (name, value) in provenance {
        if let Ok(value) = HeaderValue::from_str(&value) {
            h.insert(name, value);
        }
    }
    Ok(resp)
}

/// `GET /v1/backup/export?full=1&documents=settings.json,combos.json` —
/// download the current state as JSON, optionally only the named documents.
#[allow(clippy::result_large_err)]
pub async fn export_current(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FullQuery>,
) -> Result<Response, ApiError> {
    // Proof captured before authorization, rechecked inside
    // the writer gate across flush + export (Eli BLOCK8; see
    // create): a stale session must not download the restored
    // credentials after waiting out a restore in the flush.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    let full = q.full_redacted()?;
    let documents = q.documents()?;
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        return Err(stale_operator_proof());
    };
    state.flush_persisted_state();
    let backup = backup::export_filtered_with_session_file(&state.config.data_dir, !full, documents.as_deref(), Some(&state.config.opencode_free_session_memo_file))
        .map_err(export_error)?;
    drop(writer_gate);
    // A full export carries every credential: the read itself is
    // audited, like a key reveal. Audit only a download that
    // actually happens (an over-cap refusal hands out nothing).
    let resp = download_response(&backup)?;
    state.audit("backup.export", format!("full={full}"), true);
    Ok(resp)
}


/// Streamed upload on disk. A TS database is legitimately gigabytes, so
/// restore never holds the body in RAM: chunks land in a temp file under
/// the data dir (same filesystem, 0600-ish via create_new), sniffed by
/// magic, then dispatched. Deleted on drop, success or failure.
struct UploadTemp {
    path: PathBuf,
    head: Vec<u8>,
    bytes: u64,
}
impl Drop for UploadTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Opening a WAL database read-only creates -shm/-wal sidecars
        // next to it; remove them too or every import orphans files.
        for suffix in ["-shm", "-wal", "-journal"] {
            let mut sidecar = self.path.clone().into_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(sidecar);
        }
    }
}
impl UploadTemp {
    fn is_sqlite(&self) -> bool {
        self.head.len() >= 16 && &self.head[..16] == b"SQLite format 3\0"
    }
}

fn available_disk_bytes(dir: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .args(["-Pk", &dir.to_string_lossy()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let avail_kb: u64 = text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()?;
    Some(avail_kb * 1024)
}

#[allow(clippy::result_large_err)]
async fn stream_upload_for(
    data_dir: &Path,
    headers: &HeaderMap,
    body: axum::body::Body,
    preview_only: bool,
) -> Result<UploadTemp, ApiError> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    std::fs::create_dir_all(data_dir)
        .map_err(|e| internal(format_args!("create data dir: {e}")))?;
    let path = data_dir.join(format!(
        ".restore-upload-{}",
        crate::server::security::random_id(12)
    ));
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(&path)
        .await
        .map_err(|e| internal(format_args!("create upload temp file: {e}")))?;
    let mut upload = UploadTemp { path, head: Vec::new(), bytes: 0 };
    // Streaming cap: backups reach gigabytes, so the bound is free
    // disk minus a reserve (16 GiB hard ceiling when free space is
    // unknown) — enforced during streaming, so a chunked body with no
    // declared length cannot fill the disk.
    let upload_limit = upload_stream_limit_for(available_disk_bytes(data_dir), preview_only);
    if let Some(declared) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
    {
        if let Some(avail) = available_disk_bytes(data_dir) {
            let required = if preview_only {
                declared.saturating_add(1024 * 1024)
            } else {
                restore_space_required(declared)
            };
            if required > avail {
                return Err(ApiError::new(
                    507,
                    format!(
                        "not enough disk space: upload is {declared} bytes, {avail} available; restore needs about {required} bytes free (upload temp file plus applied documents plus 1MiB margin)"
                    ),
                ));
            }
        }
    }
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            ApiError::new(400, format!("upload interrupted after {} bytes: {e}", upload.bytes))
        })?;
        upload.bytes += chunk.len() as u64;
        if upload.bytes > upload_limit {
            return Err(ApiError::new(
                507,
                format!(
                    "upload exceeds the {upload_limit}-byte streaming limit (half of free disk after a 1MiB margin, so applied documents still fit); refusing to fill the disk"
                ),
            ));
        }
        if upload.head.len() < 100 {
            let take = (100 - upload.head.len()).min(chunk.len());
            upload.head.extend_from_slice(&chunk[..take]);
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| internal(format_args!("write upload temp file (disk full?): {e}")))?;
    }
    file.flush()
        .await
        .map_err(|e| internal(format_args!("flush upload temp file: {e}")))?;
    Ok(upload)
}

#[allow(clippy::result_large_err)]
fn storage_secrets(headers: &HeaderMap) -> Result<Vec<String>, ApiError> {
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
    Ok(secrets)
}

/// Did a sqlite import land writes that in-memory stores must
/// reload? Success always; failure only for the two post-write
/// stages (config documents already written, then compression
/// or usage history failed). Reloading after a no-write failure
/// would discard dirty in-memory counters for nothing.
fn sqlite_import_landed_writes<T>(
    result: &Result<T, crate::server::sqlite_import::ImportError>,
) -> bool {
    match result {
        Ok(_) => true,
        Err(err) => matches!(
            err.code.as_deref(),
            Some("compression_import_failed" | "usage_import_failed")
        ),
    }
}

#[allow(clippy::result_large_err)]
async fn sqlite_restore(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    q: &RestoreQuery,
    upload: UploadTemp,
    dry_run: bool,
    guard: Option<ApplyGuard>,
    proof: Option<crate::server::auth::CredentialProof>,
) -> Result<Response, ApiError> {
    q.reject_json_only_flags()?;
    let allow_without = bool_flag(&q.allow_without_credentials)?;
    reject_empty_flag("mode", &q.mode)?;
    reject_empty_flag("categories", &q.categories)?;
    let mode = crate::server::sqlite_import::ImportMode::parse(
        q.mode.as_deref().unwrap_or_default(),
    )
    .map_err(bad_request)?;
    let categories = match &q.categories {
        None => None,
        Some(raw) => Some(
            crate::server::sqlite_import::ImportCategory::parse(raw)
                .map_err(bad_request)?,
        ),
    };
    let secrets = storage_secrets(headers)?;
    let data_dir = state.config.data_dir.clone();
    let task_state = Arc::clone(state);
    // Apply guard + temp file move into the blocking task: if the
    // client disconnects, the handler future is cancelled but the
    // import keeps running — it must keep holding the guard and
    // its temp file. The writer gate is acquired inside the task
    // (MutexGuard is not Send) before the pre-restore snapshot
    // and held across import + reload, the same gated section as
    // the JSON restore paths, merge and replace alike: without
    // it a debounced saver resurrects pre-import counters over
    // imported documents, and stale in-memory stores overwrite
    // the import on next mutation (imported keys/connections/
    // combos never go live). Reload also runs inside the task
    // so cancellation cannot skip it after writes landed.
    let (pre_restore_snapshot_id, result) = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        // Proof recheck (Eli BLOCK8): the operator check ran
        // before the streamed upload; a session evicted during
        // the upload or the gate wait must not import. Apply
        // rechecks inside the writer gate, before the
        // pre-restore snapshot; dry-run rechecks before the
        // preview reads live state.
        let _writer_gate = if dry_run {
            if !proof
                .as_ref()
                .is_some_and(|proof| proof.still_current(&task_state))
            {
                return Err(stale_operator_proof());
            }
            None
        } else {
            match proof
                .as_ref()
                .and_then(|proof| proof.acquire_writer_gate(&task_state))
            {
                Some(guard) => Some(guard),
                None => return Err(stale_operator_proof()),
            }
        };
        // Generation captured at gate acquisition, before the
        // snapshot/import (Eli BLOCK7; see reload_after_restore).
        let generation_at_gate = task_state.auth.record_generation();
        let pre_restore_snapshot_id = if dry_run {
            None
        } else {
            Some(pre_restore_snapshot(&task_state)?)
        };
        // Panic/rollback reload guard: armed before the import,
        // disarmed only once the outcome is known and any
        // landed writes have been reloaded explicitly. A
        // no-write failure disarms without reloading, so dirty
        // in-memory counters are not discarded for nothing.
        let mut reload_guard = if dry_run {
            None
        } else {
            Some(reload_guard(&task_state, generation_at_gate))
        };
        let path = upload.path.clone();
        let result = crate::server::sqlite_import::import_sqlite_path_selected(
            &data_dir,
            &path,
            &secrets,
            mode,
            dry_run,
            allow_without,
            categories.as_ref(),
        );
        drop(upload);
        if !dry_run && sqlite_import_landed_writes(&result) {
            reload_after_restore(&task_state, generation_at_gate);
        }
        if let Some(guard) = &mut reload_guard {
            guard.disarm();
        }
        Ok::<_, ApiError>((pre_restore_snapshot_id, result))
    })
    .await
    .map_err(|e| internal(format_args!("sqlite restore task failed: {e}")))??;
    match result {
        Ok(report) => {
            if !dry_run {
                state.audit(
                    "backup.restore_sqlite",
                    format!("mode={mode:?}"),
                    true,
                );
            }
            let mut value = serde_json::to_value(&report)
                .map_err(|e| internal(format_args!("serialize import report: {e}")))?;
            value["format"] = serde_json::json!("sqlite");
            value["pre_restore_snapshot_id"] =
                serde_json::json!(pre_restore_snapshot_id);
            Ok(no_store(axum::response::IntoResponse::into_response(Json(value))))
        }
        Err(err) => {
            if !dry_run {
                state.audit(
                    "backup.restore_sqlite",
                    format!("mode={mode:?} failed status={}", err.status),
                    false,
                );
            }
            if let Some(report) = &err.report {
                let mut value = serde_json::to_value(report).unwrap_or_default();
                if let Some(object) = value.as_object_mut() {
                    object.insert("error".into(), serde_json::json!(err.message));
                    object.insert("format".into(), serde_json::json!("sqlite"));
                }
                let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::CONFLICT);
                return Ok(no_store(axum::response::IntoResponse::into_response((status, Json(value)))));
            }
            let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_REQUEST);
            let mut value = serde_json::json!({ "error": err.message, "format": "sqlite" });
            if let Some(code) = &err.code {
                value["code"] = serde_json::json!(code);
            }
            if err.code.as_deref() == Some("too_large") {
                value["max_upload_bytes"] =
                    serde_json::json!(crate::server::sqlite_import::MAX_SQLITE_BYTES);
            }
            Ok(no_store(axum::response::IntoResponse::into_response((status, Json(value)))))
        }
    }
}

#[allow(clippy::result_large_err)]
fn json_upload_bytes(upload: &UploadTemp) -> Result<Vec<u8>, ApiError> {
    const MAX_JSON_BYTES: u64 = backup::MAX_UPLOAD_BYTES as u64;
    if upload.bytes > MAX_JSON_BYTES {
        return Err(ApiError::new(
            413,
            "file is neither a SQLite database nor a JSON backup within the size limit; \
             check the file (a TypeScript storage.sqlite is detected automatically)",
        ));
    }
    read_backup_capped(&upload.path)
        .map_err(|e| internal(format_args!("read upload temp file: {e}")))
}

/// `POST /v1/backup/inspect` — validate an upload and summarise it;
/// writes nothing. Format is detected by magic: a SQLite database gets a
/// dry-run import report, anything else is parsed as a JSON backup.
#[allow(clippy::result_large_err)]
pub async fn inspect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<RestoreQuery>,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    // Proof captured before authorization + streamed upload
    // (Eli BLOCK8), rechecked before the preview reads live
    // state.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    // Inspect never writes: an explicit dry_run=0 asks for an apply
    // this endpoint cannot do, so it is refused by name.
    if bool_flag_opt(&q.dry_run)? == Some(false) {
        return Err(ApiError::new(
            400,
            "inspect is preview-only; dry_run=0 cannot apply here, use POST /v1/backup/restore",
        ));
    }
    let upload = stream_upload_for(&state.config.data_dir, &headers, body, true).await?;
    if upload.is_sqlite() {
        return sqlite_restore(&state, &headers, &q, upload, true, None, proof).await;
    }
    q.reject_sqlite_only_flags()?;
    let bytes = json_upload_bytes(&upload)?;
    // documents= narrows the inspected backup exactly like a
    // selective restore would, instead of being ignored (Eli major).
    let parsed = select_documents(backup::parse_upload(&bytes).map_err(bad_request)?, &q)?;
    if !proof
        .as_ref()
        .is_some_and(|proof| proof.still_current(&state))
    {
        return Err(stale_operator_proof());
    }
    let preview = backup::preview_backup_with_host(
        &parsed,
        q.allow_redacted()?,
        pending_history_present(&state.config.data_dir),
        host_auth_state(&state),
    )
    .map_err(bad_request)?;
    let mut value = serde_json::to_value(parsed.summary())
        .map_err(|e| internal(format_args!("serialize summary: {e}")))?;
    value["format"] = serde_json::json!("json");
    value["would_write"] = serde_json::json!(preview.would_write);
    value["would_delete"] = serde_json::json!(preview.would_delete);
    value["skipped_absent"] = serde_json::json!(preview.skipped_absent);
    value["missing_documents"] = serde_json::json!(preview.missing_documents);
    value["history_action"] = serde_json::json!(preview.history_action);
    value["pending_history_present"] =
        serde_json::json!(preview.pending_history_present);
    value["history_db_pending_restart"] =
        serde_json::json!(parsed.history_change_pending_restart());
    value["warnings"] = serde_json::json!(preview.warnings);
    // Declared vs effective, named at top level beside the
    // summary's own fields, so no client has to guess which
    // `mode` it is looking at.
    value["declared_mode"] = serde_json::json!(parsed.mode);
    value["effectively_redacted"] = serde_json::json!(parsed.effectively_redacted());
    Ok(no_store(axum::response::IntoResponse::into_response(Json(value))))
}

/// This host's auth state for preview/restore warnings: what
/// login actually falls back to if the backup deletes or
/// replaces the password record (Eli BLOCK6 B1).
fn host_auth_state(state: &Arc<AppState>) -> backup::HostAuthState {
    backup::HostAuthState::for_data_dir(
        &state.config.data_dir,
        state.config.admin_password.is_some(),
    )
}

/// Reload-on-drop guard for restore paths (Eli BLOCK6 major):
/// a restore that fails after rollback, or panics mid-apply,
/// must still reload in-memory stores from whatever is on disk
/// — otherwise stale pre-restore state stays live and the next
/// mutation overwrites the (rolled-back or partially applied)
/// documents. Explicit success reload disarms it. The reload
/// itself is panic-caught so a failing reload during unwind
/// cannot abort the process.
struct ReloadGuard<F: FnOnce()> {
    action: Option<F>,
}

impl<F: FnOnce()> ReloadGuard<F> {
    fn arm(action: F) -> Self {
        Self {
            action: Some(action),
        }
    }

    fn disarm(&mut self) {
        self.action = None;
    }
}

impl<F: FnOnce()> Drop for ReloadGuard<F> {
    fn drop(&mut self) {
        if let Some(action) = self.action.take() {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(action)).is_err() {
                tracing::error!("reload after failed/panicked restore also panicked");
            }
        }
    }
}

fn reload_guard(
    state: &Arc<AppState>,
    generation_at_gate: u64,
) -> ReloadGuard<impl FnOnce()> {
    let state = Arc::clone(state);
    ReloadGuard::arm(move || reload_after_restore(&state, generation_at_gate))
}

/// Reload in-memory stores after a restore so restored keys/connections/
/// combos/settings are live immediately and the next mutation cannot
/// overwrite the restore with stale state. History still needs restart.
///
/// `generation_at_gate` is the auth record generation captured
/// when the restore's gated section began, before the snapshot
/// and before any document write (Eli BLOCK7): capturing it
/// here, at reload time, let a request that adopted the
/// restored record between the write and the reload move the
/// generation first, so the vault-lock comparison below saw no
/// move and left the vault unlocked. Adoption is gated now
/// too, but the early capture is the invariant: any generation
/// move across the whole gated section locks the vault.
fn reload_after_restore(state: &Arc<AppState>, generation_at_gate: u64) {
    // Vault lock on auth generation move (Eli BLOCK6 B3): a
    // restore that replaces/deletes the password record must
    // force-lock the redaction vault exactly like a password
    // change does, or the unlocked key rides through to the
    // next login under a different (or CHANGEME) password. The
    // guard runs on panic unwind too; an unchanged record
    // (filtered restore / sqlite import) leaves the vault be.
    struct VaultLockOnGenerationMove<'a> {
        state: &'a Arc<AppState>,
        generation: u64,
    }
    impl Drop for VaultLockOnGenerationMove<'_> {
        fn drop(&mut self) {
            if self.state.auth.record_generation() != self.generation {
                self.state.secret_redaction.lock_vault_forced();
            }
        }
    }
    let _vault_guard = VaultLockOnGenerationMove {
        state,
        generation: generation_at_gate,
    };
    let mut providers: std::collections::BTreeSet<String> = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .map(|c| c.provider)
        .collect();
    providers.extend(
        state
            .account_pools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned(),
    );
    state.api_keys.reload();
    state.provider_connections.reload();
    state.combos.reload();
    state.proxies.reload();
    state.quota_overrides.reload();
    state.model_aliases.reload();
    state.provider_prefixes.reload();
    state.capability_overrides.reload();
    state.secret_redaction.reload();
    state.reload_custom_system_prompt();
    state.quota.reload(&state.config.data_dir);
    state.ratelimit.reload(&state.config.data_dir);
    state.selection.reload(&state.config.data_dir);
    crate::opencode_free::bootstrap(&state.config.data_dir);
    crate::opencode_free_budget::bootstrap(&state.config.data_dir);
    crate::opencode_free::bootstrap_sessions(
        &state.config.data_dir,
        &state.config.opencode_free_session_memo_file,
    );
    state.reload_model_aggregates();
    crate::upstream_quota::reload(&state.config.data_dir);
    providers.extend(
        state
            .provider_connections
            .all_unmasked()
            .into_iter()
            .map(|c| c.provider),
    );
    for provider in &providers {
        crate::server::admin::refresh_account_pool(state, provider);
    }
    state
        .proxy_pool
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear_runtime();
    state.sync_quota_cutoffs();
    let settings =
        crate::server::settings_store::SettingsStore::new(&state.config.data_dir).load();
    state.refresh_settings(&settings);
    // Auth record too, including the absent-document case: a
    // complete restore that deleted dashboard-auth.json must
    // evict the old password + sessions now, not at restart.
    state.auth.reload_after_restore();
}


/// Snapshot the live documents before a restore replaces them, so a
/// mistaken (or redacted) restore is one snapshot-restore away from
/// undo instead of destroying live credentials. Full (unredacted)
/// documents plus the history.db snapshot; it lives in the
/// operator-only snapshot store at 0600.
/// Failure refuses the restore: no snapshot, no overwrite.
#[allow(clippy::result_large_err)]
fn pre_restore_snapshot(state: &Arc<AppState>) -> Result<String, ApiError> {
    // Flush dirty counters first (Eli BLOCK6 major): the export
    // reads disk, and spend/quota/aggregate counters live in
    // memory between debounced saves — an unflushed snapshot
    // makes undo roll them back. Callers hold the restore
    // writer gate; the gate is reentrant per thread so the
    // flush savers can take it here instead of deadlocking or
    // skipping.
    state.flush_persisted_state();
    // The one flush that reports failure: if key counters still
    // cannot land, the snapshot would be a stale undo point —
    // refuse the restore like any other snapshot failure. (A
    // second flush after a successful first is a no-op.)
    state.api_keys.flush().map_err(|e| {
        ApiError::new(
            500,
            format!(
                "pre-restore snapshot failed, restore refused: api key counters could not be flushed: {e}"
            ),
        )
    })?;
    // History included: this snapshot's whole job is undo, and a
    // restore that staged a bad history.db must be roll-back-able
    // (GAP6 G6). complete:true now means what it says.
    let backup = backup::export_with_session_file(
        &state.config.data_dir,
        false,
        Some(&state.config.opencode_free_session_memo_file),
    )
    .map_err(|e| {
        ApiError::new(500, format!("pre-restore snapshot failed, restore refused: {e}"))
    })?;
    let snap = write_snapshot(&state.config.data_dir, &backup).map_err(|e| {
        ApiError::new(
            500,
            format!("pre-restore snapshot failed, restore refused: {}", e.message),
        )
    })?;
    // No prune here: pruning could delete the very snapshot being
    // restored. The next manual/scheduled create prunes as usual.
    state.audit(
        "backup.pre_restore_snapshot",
        format!("id={}", snap.id),
        true,
    );
    Ok(snap.id)
}

fn report_json(r: &RestoreReport) -> serde_json::Value {
    serde_json::to_value(r).unwrap_or(serde_json::json!({}))
}

/// `POST /v1/backup/restore?dry_run=1` — restore an uploaded file.
/// One endpoint, format detected by magic: JSON backup documents, or a
/// TypeScript `storage.sqlite` (streamed to disk, config tables only,
/// `mode=merge|replace`, credentials via storage-key headers).
#[allow(clippy::result_large_err)]
pub async fn restore_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<RestoreQuery>,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    // Proof captured before authorization + streamed upload
    // (Eli BLOCK8): rechecked inside the writer gate before
    // the pre-restore snapshot (apply) or before the preview
    // (dry-run), so a session evicted during the upload or
    // the gate wait cannot restore over the state that
    // evicted it.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    let dry_run = q.dry_run()?;
    // Acquire before streaming gigabytes: the loser of a concurrent apply
    // gets 409 immediately instead of after a full upload. JSON bodies are
    // small; the guard is simply held across either path.
    let guard = if dry_run {
        None
    } else {
        match ApplyGuard::acquire(&state.backup_apply) {
            Ok(g) => Some(g),
            Err(_) => {
                return Ok(no_store(axum::response::IntoResponse::into_response((
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "another backup restore is already applying",
                        "code": "in_progress",
                        "format": "sqlite",
                    })),
                ))))
            }
        }
    };
    let upload = stream_upload_for(&state.config.data_dir, &headers, body, dry_run).await?;
    if upload.is_sqlite() {
        return sqlite_restore(&state, &headers, &q, upload, dry_run, guard, proof).await;
    }
    let _guard = guard;
    q.reject_sqlite_only_flags()?;
    let bytes = json_upload_bytes(&upload)?;
    let backup = select_documents(
        backup::parse_upload(&bytes).map_err(bad_request)?,
        &q,
    )?;
    let allow_redacted = q.allow_redacted()?;
    if dry_run {
        if !proof
            .as_ref()
            .is_some_and(|proof| proof.still_current(&state))
        {
            return Err(stale_operator_proof());
        }
        let preview = backup::preview_backup_with_host(
            &backup,
            allow_redacted,
            pending_history_present(&state.config.data_dir),
            host_auth_state(&state),
        )
        .map_err(bad_request)?;
        return Ok(no_store(axum::response::IntoResponse::into_response(Json(
            serde_json::json!({
                "format": "json",
                "dry_run": true,
                "would_restore": backup.mode,
                "declared_mode": backup.mode,
                "complete": backup.complete,
                "history_included": backup.history_db.is_some(),
                "secret_documents": backup::secret_document_names(),
                "effectively_redacted": backup.effectively_redacted(),
                "format_version": backup.format_version,
                "created_at_ms": backup.created_at_ms,
                "documents": preview.would_write.len(),
                "would_write": preview.would_write,
                "would_delete": preview.would_delete,
                "skipped_absent": preview.skipped_absent,
                "missing_documents": preview.missing_documents,
                "history_action": preview.history_action,
                "pending_history_present": preview.pending_history_present,
                "warnings": preview.warnings,
                "history_db_pending_restart": backup.history_change_pending_restart(),
                "omissions": backup.omissions(),
            }),
        ))));
    }
    // Validate first so a refused restore does not litter snapshots.
    backup::validate_backup(&backup, allow_redacted).map_err(bad_request)?;
    // Hold the stale-writer gate from before the pre-restore
    // snapshot through restore + reload: a debounced saver
    // landing between snapshot and restore would make the undo
    // snapshot miss live state, and one landing after restore
    // would resurrect pre-restore counters over restored docs.
    // The operator proof is rechecked inside the gate, before
    // the snapshot (Eli BLOCK8).
    let Some(_writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "backup.restore",
            "stale operator proof refused; nothing restored",
            false,
        );
        return Err(stale_operator_proof());
    };
    // Generation captured at gate acquisition, before the
    // snapshot/restore (Eli BLOCK7; see reload_after_restore).
    let generation_at_gate = state.auth.record_generation();
    let pre_restore_snapshot_id = pre_restore_snapshot(&state)?;
    // Armed before the first document write: a rollback error
    // or panic still reloads from disk instead of leaving
    // stale in-memory stores live over the rolled-back state.
    let mut reload_guard = reload_guard(&state, generation_at_gate);
    let report = backup::restore_with_host_state(&state.config.data_dir, &backup, allow_redacted, Some(&state.config.opencode_free_session_memo_file), host_auth_state(&state))
        .map_err(bad_request)?;
    reload_after_restore(&state, generation_at_gate);
    reload_guard.disarm();
    drop(_writer_gate);
    state.audit(
        "backup.restore",
        format!("format=json mode={}", backup.mode),
        true,
    );
    Ok(no_store(axum::response::IntoResponse::into_response(Json(
        serde_json::json!({
            "format": "json",
            "ok": true,
            "restart_required": true,
            "pre_restore_snapshot_id": pre_restore_snapshot_id,
            "declared_mode": report.declared_mode,
            "effectively_redacted": report.effectively_redacted,
            "complete": report.complete,
            "history_included": report.history_included,
            "omissions": report.omissions,
            "would_delete": report.would_delete,
            "deleted_absent": report.deleted_absent,
            "warnings": report.warnings,
            "report": report_json(&report),
        }),
    ))))
}

/// `POST /v1/backup/{id}/restore` — restore a stored snapshot.
#[allow(clippy::result_large_err)]
pub async fn restore_saved(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(q): Query<RestoreQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Proof captured before authorization + snapshot load
    // (Eli BLOCK8); rechecked inside the writer gate before
    // the pre-restore snapshot, as in restore_upload.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    q.reject_sqlite_only_flags()?;
    let backup = select_documents(load_snapshot(&state.config.data_dir, &id)?, &q)?;
    let dry_run = q.dry_run()?;
    let allow_redacted = q.allow_redacted()?;
    if dry_run {
        if !proof
            .as_ref()
            .is_some_and(|proof| proof.still_current(&state))
        {
            return Err(stale_operator_proof());
        }
        let preview = backup::preview_backup_with_host(
            &backup,
            allow_redacted,
            pending_history_present(&state.config.data_dir),
            host_auth_state(&state),
        )
        .map_err(bad_request)?;
        return Ok(Json(serde_json::json!({
            "dry_run": true,
            "id": id,
            "mode": backup.mode,
            "declared_mode": backup.mode,
            "complete": backup.complete,
            "history_included": backup.history_db.is_some(),
            "secret_documents": backup::secret_document_names(),
            "effectively_redacted": backup.effectively_redacted(),
            "created_at_ms": backup.created_at_ms,
            "documents": preview.would_write.len(),
            "would_write": preview.would_write,
            "would_delete": preview.would_delete,
            "skipped_absent": preview.skipped_absent,
            "missing_documents": preview.missing_documents,
            "history_action": preview.history_action,
            "pending_history_present": preview.pending_history_present,
            "warnings": preview.warnings,
            "history_db_pending_restart": backup.history_change_pending_restart(),
            "omissions": backup.omissions(),
        })));
    }
    let _guard = ApplyGuard::acquire(&state.backup_apply)?;
    backup::validate_backup(&backup, allow_redacted).map_err(bad_request)?;
    // Writer gate before the pre-restore snapshot, as in
    // restore_upload: snapshot, restore and reload are one
    // gated section, and the operator proof is rechecked
    // inside it before the snapshot (Eli BLOCK8).
    let Some(_writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        state.audit(
            "backup.restore",
            "stale operator proof refused; nothing restored",
            false,
        );
        return Err(stale_operator_proof());
    };
    // Generation captured at gate acquisition, before the
    // snapshot/restore (Eli BLOCK7; see reload_after_restore).
    let generation_at_gate = state.auth.record_generation();
    let pre_restore_snapshot_id = pre_restore_snapshot(&state)?;
    // Armed before the first document write: a rollback error
    // or panic still reloads from disk instead of leaving
    // stale in-memory stores live over the rolled-back state.
    let mut reload_guard = reload_guard(&state, generation_at_gate);
    let report = backup::restore_with_host_state(&state.config.data_dir, &backup, allow_redacted, Some(&state.config.opencode_free_session_memo_file), host_auth_state(&state))
        .map_err(bad_request)?;
    reload_after_restore(&state, generation_at_gate);
    reload_guard.disarm();
    drop(_writer_gate);
    state.audit(
        "backup.restore",
        format!("format=snapshot id={id} mode={}", backup.mode),
        true,
    );
    Ok(Json(serde_json::json!({
        "ok": true,
        "restart_required": true,
        "pre_restore_snapshot_id": pre_restore_snapshot_id,
        "declared_mode": report.declared_mode,
        "effectively_redacted": report.effectively_redacted,
        "complete": report.complete,
        "history_included": report.history_included,
        "omissions": report.omissions,
        "would_delete": report.would_delete,
        "deleted_absent": report.deleted_absent,
        "warnings": report.warnings,
        "report": report_json(&report),
    })))
}

/// `GET /v1/backup/{id}` — download one snapshot, with the filename the UI
/// needs. Same operator-only gate as export: a snapshot is a full document
/// set, so it must not be reachable by a scoped API key.
///
/// `/v1/backup/{id}/restore` is registered separately above and is not caught
/// here, so the extra segment keeps the two verbs unambiguous.
#[allow(clippy::result_large_err)]
pub async fn get_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(q): Query<FullQuery>,
) -> Result<Response, ApiError> {
    require_operator(&state, &headers)?;
    let backup = load_snapshot(&state.config.data_dir, &id)?;
    // `documents=` narrows the download server-side exactly like export:
    // unselected secret documents and an unselected history snapshot are
    // dropped here, never transferred to be filtered by the client.
    // `full=` is meaningless for a stored snapshot (its mode was fixed at
    // creation); a mismatched request fails closed instead of implying
    // redaction or elevation that did not happen.
    // Presence-aware: redacted=0 / full=1 asks for the stored full
    // snapshot (refused when it was stored redacted — it cannot be
    // unmasked); redacted=1 / full=0 asks for a masked copy; no flag
    // serves a redacted snapshot as-is and refuses a full one, since
    // a full snapshot is every credential in one click.
    let backup = match q.requested_full()? {
        Some(true) => {
            if backup.effectively_redacted() {
                return Err(ApiError::new(
                    400,
                    "this snapshot was stored redacted; full=1/redacted=0 cannot unmask it",
                ));
            }
            backup
        }
        Some(false) => backup.redacted_copy().map_err(bad_request)?,
        None => {
            if backup.effectively_redacted() {
                backup
            } else {
                return Err(ApiError::new(
                    400,
                    "this snapshot contains full secrets; pass full=1 to confirm, or redacted=1 for a masked copy",
                ));
            }
        }
    };
    let backup = match q.documents()? {
        Some(documents) => backup.filtered(&documents).map_err(bad_request)?,
        None => backup,
    };
    let resp = download_response(&backup)?;
    state.audit("backup.export", format!("snapshot id={id}"), true);
    Ok(resp)
}

/// `DELETE /v1/backup/{id}` — delete a snapshot (no query options).
#[allow(clippy::result_large_err)]
pub async fn delete_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(q): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    // Proof captured before authorization, rechecked inside
    // the writer gate across the delete (Eli BLOCK8): a
    // queued delete must not destroy a snapshot (possibly the
    // pre-restore undo point) after its session was evicted.
    let proof = crate::server::auth::capture_operator_proof(&state, &headers);
    require_operator(&state, &headers)?;
    if q.force.is_some() {
        return Err(ApiError::new(
            400,
            "force is not a snapshot-delete option; DELETE without query params deletes the snapshot",
        ));
    }
    let id = sanitize_id(&id)?;
    let Some(writer_gate) = proof
        .as_ref()
        .and_then(|proof| proof.acquire_writer_gate(&state))
    else {
        return Err(stale_operator_proof());
    };
    let path = snapshot_path(&state.config.data_dir, &id);
    let removed = std::fs::remove_file(&path);
    drop(writer_gate);
    removed.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::new(404, format!("backup '{id}' not found"))
        } else {
            ApiError::new(500, format!("delete backup '{id}': {e}"))
        }
    })?;
    state.audit("backup.delete", format!("id={id}"), true);
    Ok(StatusCode::NO_CONTENT)
}


/// Legacy alias for the unified restore endpoint; format detection makes
/// the dedicated route unnecessary, but old clients keep working.
#[allow(clippy::result_large_err)]
pub async fn import_sqlite(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
    q: Query<RestoreQuery>,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    restore_upload(state, headers, q, body).await
}

// ── wiring ────────────────────────────────────────────────────────────────

/// Register the backup routes onto the main router.
///
/// Kept as a function so the test can build a router with a temp data dir and
/// exercise the whole path without touching the live data directory.
/// `GET /v1/backup/import-progress` — live phase/rows for the import
/// the dashboard is waiting on (polled while apply is in flight).
#[allow(clippy::result_large_err)]
pub async fn import_progress(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(_q): Query<EmptyQuery>,
) -> Result<Response, ApiError> {
    require_operator(&state, &headers)?;
    let progress = crate::server::sqlite_import::import_progress();
    Ok(no_store(axum::response::IntoResponse::into_response(Json(
        serde_json::to_value(progress).unwrap_or_default(),
    ))))
}

pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post};

    axum::Router::new()
        .route("/v1/backup", get(list).put(create))
        .route("/v1/backup/export", get(export_current))
        .route(
            "/v1/backup/inspect",
            post(inspect).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/backup/restore",
            post(restore_upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/backup/import-sqlite",
            post(import_sqlite).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/v1/backup/import-progress", get(import_progress))
        .route("/v1/backup/{id}/restore", post(restore_saved))
        .route("/v1/backup/{id}", get(get_snapshot).delete(delete_snapshot))
}

#[cfg(test)]
mod apply_guard_tests {
    use super::{export_error, restore_space_required, upload_stream_limit, ApplyGuard};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    /// The gate is scoped to one gateway instance: holding it must not
    /// block a different instance (the parallel-test 409 flake), while a
    /// second apply on the same instance still conflicts, and dropping
    /// the guard releases it.

    #[test]
    fn preview_upload_needs_only_temp_headroom() {
        use super::upload_stream_limit_for;
        // 70MiB free: a 5MiB dry-run fits preview, not apply.
        assert!(upload_stream_limit_for(Some(70 * 1024 * 1024), true) > 5 * 1024 * 1024);
        assert!(upload_stream_limit_for(Some(70 * 1024 * 1024), true)
            > upload_stream_limit_for(Some(70 * 1024 * 1024), false));
    }

    #[test]
    fn restore_space_gate_is_proportional() {
        assert!(restore_space_required(153_255) < 1_708_032);
        assert!(restore_space_required(5_000) < 2_000_000);
        assert!(upload_stream_limit(Some(1_708_032)) > 153_255);
        assert_eq!(export_error("history.db snapshot failed: No space left on device".into()).status, 507);
        assert_eq!(export_error("history.db could not be opened for backup: malformed".into()).status, 500);
        assert_eq!(export_error("unknown document".into()).status, 400);
    }

    #[test]
    fn apply_gate_is_per_instance_not_process_wide() {
        let a = Arc::new(AtomicBool::new(false));
        let b = Arc::new(AtomicBool::new(false));
        let guard_a = ApplyGuard::acquire(&a).expect("first apply on a");
        let guard_b = ApplyGuard::acquire(&b).expect("sibling instance must not conflict");
        assert_eq!(
            ApplyGuard::acquire(&a).map(|_| ()).unwrap_err().status,
            409,
            "second apply on the same instance conflicts"
        );
        drop(guard_a);
        let _again = ApplyGuard::acquire(&a).expect("released gate re-acquires");
        drop(guard_b);
    }
}

#[cfg(test)]
mod corrupt_snapshot_tests {
    use super::*;

    #[test]
    fn corrupt_and_symlink_snapshots_are_listed_counted_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::write(backups.join("omniroute-backup-bad.json"), "{nope").unwrap();
        // Foreign and future-format files are listed, never reaped.
        std::fs::write(backups.join("foreign.json"), "{nope").unwrap();
        std::fs::write(
            backups.join("omniroute-backup-future.json"),
            r#"{"format_version":999}"#,
        )
        .unwrap();
        // A complete future-format snapshot parses as a Backup but
        // is not restorable here; a foreign file that parses is
        // not this store's to prune. Both are older than the one
        // owned valid snapshot, so keep=1 must still spare them.
        std::fs::write(
            backups.join("omniroute-backup-future-full.json"),
            r#"{"format_version":999,"mode":"full","created_at_ms":1000,"app_version":"99","files":[]}"#,
        )
        .unwrap();
        std::fs::write(
            backups.join("foreign-valid.json"),
            r#"{"format_version":2,"mode":"full","created_at_ms":2000,"app_version":"x","files":[]}"#,
        )
        .unwrap();
        std::fs::write(
            backups.join("omniroute-backup-owned.json"),
            r#"{"format_version":2,"mode":"full","created_at_ms":3000,"app_version":"x","files":[]}"#,
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", backups.join("omniroute-backup-link.json"))
            .unwrap();
        let (valid, invalid) = list_snapshots_detailed(dir.path());
        assert_eq!(valid.len(), 2, "{valid:?}");
        assert_eq!(invalid.len(), if cfg!(unix) { 5 } else { 4 }, "{invalid:?}");
        assert!(invalid.iter().all(|s| !s.error.is_empty()));
        let removed = prune_snapshots(dir.path(), 1);
        assert_eq!(removed.len(), if cfg!(unix) { 2 } else { 1 }, "{removed:?}");
        assert!(!backups.join("omniroute-backup-bad.json").exists());
        assert!(backups.join("foreign.json").exists());
        assert!(backups.join("foreign-valid.json").exists());
        assert!(backups.join("omniroute-backup-owned.json").exists());
        assert!(backups.join("omniroute-backup-future.json").exists());
        assert!(backups.join("omniroute-backup-future-full.json").exists());
        #[cfg(unix)]
        assert!(std::path::Path::new("/etc/passwd").exists(), "symlink target untouched");
    }

    #[test]
    fn capped_read_refuses_over_cap_without_reading_it() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.json");
        std::fs::write(&small, b"{}").unwrap();
        assert_eq!(read_backup_capped(&small).unwrap(), b"{}");
        // Sparse file over the cap: refused from metadata, so the
        // test itself never allocates the oversized body.
        let huge = dir.path().join("huge.json");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(backup::MAX_UPLOAD_BYTES as u64 + 1).unwrap();
        drop(file);
        let err = read_backup_capped(&huge).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("over the"), "{err}");
    }

    #[test]
    fn write_snapshot_refuses_over_restore_cap_without_touching_store() {
        // Eli backup BLOCK: create/pre-restore could mint a
        // snapshot over the 512 MiB restore cap and report
        // success; create would then prune good snapshots
        // behind the unrestorable one. Small injected cap so
        // the test never allocates the real limit.
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let good = backups.join("omniroute-backup-good.json");
        std::fs::write(&good, "{}").unwrap();
        let backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1_700_000_000_000,
            app_version: "x".repeat(4096),
            files: vec![],
            history_db: None,
            complete: true,
            envelope_warnings: Vec::new(),
        };
        let err = write_snapshot_with_cap(dir.path(), &backup, 1024).unwrap_err();
        assert_eq!(err.status, 413, "{}", err.message);
        assert!(
            err.message.contains("over the 1024-byte restore limit")
                && err.message.contains("unrestorable"),
            "{}",
            err.message
        );
        // No partial/new file, and the pre-existing good
        // snapshot is untouched (prune is never reached:
        // create propagates this error before pruning).
        let names: Vec<String> = std::fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["omniroute-backup-good.json".to_string()]);
        assert_eq!(std::fs::read_to_string(&good).unwrap(), "{}");
        // At/under the cap the same backup writes normally.
        let snap = write_snapshot_with_cap(dir.path(), &backup, usize::MAX).unwrap();
        assert!(backups.join(&snap.id).exists());
        assert!(snap.bytes > 1024);
    }
}

#[cfg(test)]
mod block4_snapshot_provenance_tests {
    use super::*;

    fn snapshot_json(mode: &str, complete: bool, files: serde_json::Value) -> String {
        serde_json::json!({
            "format_version": FORMAT_VERSION,
            "mode": mode,
            "created_at_ms": 1_700_000_000_000u64,
            "app_version": "test",
            "complete": complete,
            "files": files,
        })
        .to_string()
    }

    #[test]
    fn list_names_provenance_invalid_snapshots_invalid() {
        // B6: parse-only listing showed unknown-mode, duplicate,
        // unknown-document and inconsistent snapshots as valid.
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let cases = [
            ("unknown-mode", snapshot_json("banana", false, serde_json::json!([]))),
            ("duplicate", snapshot_json("full", false, serde_json::json!([
                {"name": "combos.json", "present": true, "json": "[]"},
                {"name": "combos.json", "present": true, "json": "[]"}
            ]))),
            ("unknown-doc", snapshot_json("full", false, serde_json::json!([
                {"name": "mystery.json", "present": true, "json": "{}"}
            ]))),
            ("absent-with-content", snapshot_json("full", true, serde_json::json!([
                {"name": "combos.json", "present": false, "json": "[]"}
            ]))),
            ("present-no-content", snapshot_json("full", false, serde_json::json!([
                {"name": "combos.json", "present": true, "json": null}
            ]))),
        ];
        for (name, text) in &cases {
            std::fs::write(backups.join(format!("omniroute-backup-{name}.json")), text).unwrap();
        }
        // A mode-flipped complete snapshot lists with declared vs
        // effective, completeness and omissions named.
        std::fs::write(
            backups.join("omniroute-backup-flipped.json"),
            snapshot_json("full", true, serde_json::json!([
                {"name": "combos.json", "present": true,
                 "json": "[{\"id\":\"c1\",\"name\":\"x\",\"providers\":[\"p/m\"],\"description\":\"sk-****\"}]"},
                {"name": "settings.json", "present": false, "json": null}
            ])),
        )
        .unwrap();
        let (valid, invalid) = list_snapshots_detailed(dir.path());
        assert_eq!(invalid.len(), cases.len(), "{invalid:?}");
        assert_eq!(valid.len(), 1, "{valid:?}");
        let snap = &valid[0];
        assert_eq!(snap.declared_mode, "full");
        assert!(snap.effectively_redacted && snap.redacted);
        assert!(snap.complete);
        assert!(!snap.history_included);
        assert!(!snap.omissions.is_empty());
        assert!(snap
            .secret_documents
            .iter()
            .any(|n| n == "provider-credentials.json"));
    }

    #[test]
    fn block5_load_snapshot_refuses_provenance_invalid_downloads() {
        // Download/restore share load_snapshot: provenance-invalid
        // snapshots are refused there, not served verbatim when
        // no narrowing/redaction happens to run.
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let future = serde_json::json!({
            "format_version": FORMAT_VERSION + 1,
            "mode": "full",
            "created_at_ms": 1_700_000_000_000u64,
            "app_version": "test",
            "complete": false,
            "files": [],
        })
        .to_string();
        let cases = [
            ("unknown-mode", snapshot_json("banana", false, serde_json::json!([])), false),
            ("future-format", future, false),
            ("duplicate", snapshot_json("full", false, serde_json::json!([
                {"name": "combos.json", "present": true, "json": "[]"},
                {"name": "combos.json", "present": true, "json": "[]"}
            ])), false),
            ("unknown-doc", snapshot_json("full", false, serde_json::json!([
                {"name": "mystery.json", "present": true, "json": "{}"}
            ])), false),
            ("absent-with-content", snapshot_json("full", true, serde_json::json!([
                {"name": "combos.json", "present": false, "json": "[]"}
            ])), false),
            ("present-no-content", snapshot_json("full", false, serde_json::json!([
                {"name": "combos.json", "present": true, "json": null}
            ])), false),
            ("valid-full", snapshot_json("full", false, serde_json::json!([
                {"name": "combos.json", "present": true, "json": "[]"}
            ])), true),
            ("valid-redacted", snapshot_json("redacted", true, serde_json::json!([
                {"name": "combos.json", "present": false, "json": null}
            ])), true),
        ];
        for (name, text, valid) in &cases {
            let id = format!("omniroute-backup-{name}.json");
            std::fs::write(backups.join(&id), text).unwrap();
            assert_eq!(load_snapshot(dir.path(), &id).is_ok(), *valid, "{name}");
        }
    }

    #[test]
    fn block5_sqlite_import_landed_writes_matrix() {
        // Reload iff writes landed: success, or a post-write
        // stage failure. No-write failures must not reload
        // (dirty counters would be discarded).
        let ok: Result<(), crate::server::sqlite_import::ImportError> = Ok(());
        assert!(sqlite_import_landed_writes(&ok));
        for (code, landed) in [
            (Some("compression_import_failed"), true),
            (Some("usage_import_failed"), true),
            (Some("too_large"), false),
            (Some("corrupt_or_unsupported"), false),
            (None, false),
        ] {
            let err: Result<(), crate::server::sqlite_import::ImportError> =
                Err(crate::server::sqlite_import::ImportError {
                    status: 500,
                    message: "x".into(),
                    code: code.map(str::to_string),
                    report: None,
                });
            assert_eq!(sqlite_import_landed_writes(&err), landed, "{code:?}");
        }
    }

    #[test]
    fn download_names_completeness_in_filename_and_headers() {
        let mut backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1_700_000_000_000,
            app_version: "test".into(),
            files: vec![],
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        let resp = download_response(&backup).unwrap();
        let h = resp.headers();
        assert_eq!(h["x-omniroute-backup-complete"], "false");
        assert_eq!(h["x-omniroute-backup-declared-mode"], "full");
        assert_eq!(h["x-omniroute-backup-effectively-redacted"], "false");
        assert_eq!(h["x-omniroute-backup-history-included"], "false");
        assert!(h["x-omniroute-backup-omissions-count"]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap()
            > 0);
        assert!(h[axum::http::header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("-full-filtered.json"));
        backup.complete = true;
        let resp = download_response(&backup).unwrap();
        assert_eq!(resp.headers()["x-omniroute-backup-complete"], "true");
        assert!(resp.headers()[axum::http::header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("-full.json"));
    }

    #[test]
    fn download_refuses_over_restore_cap_by_name() {
        // Residual of Eli's backup BLOCK: the download choke
        // point (current export + snapshot download, every
        // full/redacted/filtered variant) handed out files
        // over the restore cap as success. Small injected cap
        // so the test never allocates the real limit.
        let backup = Backup {
            format_version: FORMAT_VERSION,
            mode: "full".into(),
            created_at_ms: 1_700_000_000_000,
            app_version: "x".repeat(4096),
            files: vec![],
            history_db: None,
            complete: true,
            envelope_warnings: Vec::new(),
        };
        let err = download_response_with_cap(&backup, 1024)
            .map(|_| ())
            .unwrap_err();
        assert_eq!(err.status, 413, "{}", err.message);
        assert!(
            err.message.contains("over the 1024-byte restore limit")
                && err.message.contains("unrestorable"),
            "{}",
            err.message
        );
        // At/under the cap the same backup downloads normally.
        assert!(download_response_with_cap(&backup, usize::MAX).is_ok());
    }
}

#[cfg(all(test, unix))]
mod backups_dir_mode_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_snapshot_restricts_backups_dir_to_0770() {
        let dir = tempfile::tempdir().unwrap();
        // Pre-create world-traversable, as a loose umask/older build could.
        let backups = dir.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o755)).unwrap();
        let backup = Backup {
            format_version: 1,
            mode: "redacted".into(),
            created_at_ms: 1,
            app_version: "test".into(),
            files: Vec::new(),
            history_db: None,
            complete: false,
            envelope_warnings: Vec::new(),
        };
        write_snapshot(dir.path(), &backup).unwrap();
        let mode = std::fs::metadata(&backups).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o770, "backups dir must be owner+group only");
    }
}

#[cfg(test)]
mod flag_inventory_tests {
    use super::{FullQuery, RestoreQuery};

    fn full_query(full: &str, redacted: &str) -> FullQuery {
        // "" in this helper means the flag is absent.
        let present = |v: &str| (!v.is_empty()).then(|| v.to_string());
        FullQuery {
            full: present(full),
            redacted: present(redacted),
            documents: None,
            docs: None,
        }
    }

    #[test]
    fn redacted_zero_is_a_full_request_not_an_ignored_flag() {
        assert_eq!(full_query("", "").requested_full().unwrap(), None);
        assert!(
            !full_query("", "").full_redacted().unwrap(),
            "default redacted"
        );
        assert!(full_query("1", "").full_redacted().unwrap());
        assert!(!full_query("0", "").full_redacted().unwrap());
        assert!(!full_query("", "1").full_redacted().unwrap());
        assert!(
            full_query("", "0").full_redacted().unwrap(),
            "redacted=0 means full"
        );
        assert!(full_query("1", "0").full_redacted().unwrap());
        assert!(!full_query("0", "1").full_redacted().unwrap());
        assert!(full_query("1", "1").requested_full().is_err());
        assert!(full_query("0", "0").requested_full().is_err());
        assert!(full_query("maybe", "").requested_full().is_err());
    }

    #[test]
    fn sqlite_and_json_flags_reject_on_the_wrong_format() {
        let json_with_mode = RestoreQuery {
            mode: Some("replace".into()),
            ..Default::default()
        };
        assert!(json_with_mode.reject_sqlite_only_flags().is_err());
        let json_with_categories = RestoreQuery {
            categories: Some("combos".into()),
            ..Default::default()
        };
        assert!(json_with_categories.reject_sqlite_only_flags().is_err());
        let json_with_allow_without = RestoreQuery {
            allow_without_credentials: Some("1".into()),
            ..Default::default()
        };
        assert!(json_with_allow_without.reject_sqlite_only_flags().is_err());
        // Default-equivalent spellings stay accepted.
        let json_plain = RestoreQuery {
            allow_without_credentials: Some("0".into()),
            ..Default::default()
        };
        assert!(json_plain.reject_sqlite_only_flags().is_ok());
        let sqlite_with_documents = RestoreQuery {
            documents: Some("combos.json".into()),
            ..Default::default()
        };
        assert!(sqlite_with_documents.reject_json_only_flags().is_err());
        let sqlite_with_allow_redacted = RestoreQuery {
            allow_redacted: Some("1".into()),
            ..Default::default()
        };
        assert!(sqlite_with_allow_redacted.reject_json_only_flags().is_err());
        assert!(RestoreQuery::default().reject_json_only_flags().is_ok());
    }
    #[test]
    fn present_but_empty_flags_are_rejected_not_defaulted() {
        // `?full=` / `?allow_redacted=` / `?mode=` used to read as
        // absent/false; each is a 400 now.
        let empty_full = FullQuery {
            full: Some(String::new()),
            ..Default::default()
        };
        assert!(empty_full.requested_full().is_err());
        let empty_redacted = FullQuery {
            redacted: Some(" ".into()),
            ..Default::default()
        };
        assert!(empty_redacted.requested_full().is_err());
        let empty_allow = RestoreQuery {
            allow_redacted: Some(String::new()),
            ..Default::default()
        };
        assert!(empty_allow.allow_redacted().is_err());
        assert!(empty_allow.reject_json_only_flags().is_err());
        let empty_mode = RestoreQuery {
            mode: Some(String::new()),
            ..Default::default()
        };
        assert!(empty_mode.reject_sqlite_only_flags().is_err());
        let empty_categories = RestoreQuery {
            categories: Some(String::new()),
            ..Default::default()
        };
        assert!(empty_categories.reject_sqlite_only_flags().is_err());
        let empty_dry = RestoreQuery {
            dry_run: Some(String::new()),
            ..Default::default()
        };
        assert!(empty_dry.dry_run().is_err());
        // Absent still defaults.
        assert!(!RestoreQuery::default().allow_redacted().unwrap());
        assert_eq!(FullQuery::default().requested_full().unwrap(), None);
    }
}

#[cfg(test)]
mod block6_tests {
    use super::*;

    fn vault_locked(state: &Arc<AppState>) -> bool {
        state
            .secret_redaction
            .document()
            .pointer("/vault/locked")
            .and_then(|v| v.as_bool())
            .expect("vault locked status")
    }

    #[test]
    fn block6_vault_locks_when_restore_moves_auth_generation() {
        // B3: replacing/deleting the password record via restore
        // force-locks the vault; an unchanged record does not.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state
            .secret_redaction
            .unlock_vault("vault-passphrase".to_string())
            .unwrap();
        assert!(!vault_locked(&state));
        // Unchanged auth record: vault stays unlocked.
        reload_after_restore(&state, state.auth.record_generation());
        assert!(!vault_locked(&state), "unchanged record keeps vault");
        // Restored different record: generation moves, vault locks.
        let other = tempfile::tempdir().unwrap();
        let _ = crate::server::security::AuthStore::new(
            other.path(),
            Some("restored-password".into()),
        );
        std::fs::copy(
            other.path().join("dashboard-auth.json"),
            dir.path().join("dashboard-auth.json"),
        )
        .unwrap();
        reload_after_restore(&state, state.auth.record_generation());
        assert!(vault_locked(&state), "auth replacement locks vault");
        // Deleted record (CHANGEME fallback): locks again.
        state
            .secret_redaction
            .unlock_vault("vault-passphrase".to_string())
            .unwrap();
        assert!(!vault_locked(&state));
        std::fs::remove_file(dir.path().join("dashboard-auth.json")).unwrap();
        reload_after_restore(&state, state.auth.record_generation());
        assert!(vault_locked(&state), "auth deletion locks vault");
    }

    #[test]
    fn block7_early_generation_capture_locks_vault_despite_adoption_attempt() {
        let _serial = backup::restore_gate_test_serial();
        // Eli BLOCK7 major: generation captured at reload time
        // missed a request that adopted the restored record
        // between the document write and the reload, leaving
        // the vault unlocked. Capture at gate acquisition plus
        // gated adoption: the adoption attempt waits, the
        // reload locks the vault, the restored password never
        // verifies for the waiting request.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state
            .secret_redaction
            .unlock_vault("vault-passphrase".to_string())
            .unwrap();
        assert!(!vault_locked(&state));
        let _writer_gate = backup::restore_writer_gate();
        let generation_at_gate = state.auth.record_generation();
        // Restore writes a different auth record under the gate.
        let other = tempfile::tempdir().unwrap();
        let _ = crate::server::security::AuthStore::new(
            other.path(),
            Some("restored-password".into()),
        );
        std::fs::copy(
            other.path().join("dashboard-auth.json"),
            dir.path().join("dashboard-auth.json"),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let login = {
            let state = state.clone();
            std::thread::spawn(move || {
                let _ = tx.send(state.auth.verify("restored-password"));
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "adoption attempt must wait out the restore"
        );
        reload_after_restore(&state, generation_at_gate);
        assert!(vault_locked(&state), "auth replacement locks vault");
        drop(_writer_gate);
        // The waiting verify now adopts the reloaded record:
        // it is the restored record (no env pin here), so it
        // verifies — but only after the vault locked.
        assert!(rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap());
        login.join().unwrap();
        assert!(vault_locked(&state), "vault stays locked after adoption");
    }

    #[test]
    fn block7_stale_session_cannot_reunlock_after_force_lock() {
        let _serial = backup::restore_gate_test_serial();
        // Eli BLOCK7 major: vault unlock was ungated with no
        // proof recheck, so a session evicted by a password
        // change re-unlocked the vault after the force-lock.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state
            .auth
            .change_password(
                "first-password",
                None,
                state.auth.record_generation(),
            )
            .unwrap();
        let keeper = state.auth.login("first-password").expect("keeper");
        let stale = state.auth.login("first-password").expect("stale");
        state
            .secret_redaction
            .unlock_vault("vault-passphrase".to_string())
            .unwrap();
        state.secret_redaction.lock_vault().unwrap();
        assert!(vault_locked(&state));
        let gate = backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let unlock = {
            let state = state.clone();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {stale}").parse().unwrap(),
                );
                let response = runtime.block_on(
                    crate::server::secret_redaction::unlock_vault(
                        State(state),
                        headers,
                        axum::body::Bytes::from(
                            r#"{"passphrase":"vault-passphrase"}"#,
                        ),
                    ),
                );
                let _ = tx.send(response.status().as_u16());
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "unlock writer must wait out the gated section"
        );
        // Password-change composite inside the gate: rotation
        // evicts the stale session, force-lock lands.
        state
            .auth
            .change_password(
                "second-password",
                Some(&keeper),
                state.auth.record_generation(),
            )
            .unwrap();
        state.secret_redaction.lock_vault_forced();
        drop(gate);
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            401,
            "stale session proof refused inside the gate"
        );
        unlock.join().unwrap();
        assert!(vault_locked(&state), "vault must stay force-locked");
    }

    #[test]
    fn block6_reload_guard_fires_on_rollback_and_panic_not_on_disarm() {
        // Major: rollback error / panic paths reload; explicit
        // success reload disarms.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = Arc::new(AtomicUsize::new(0));
        // Early return (rollback error shape).
        {
            let c = count.clone();
            let _guard = ReloadGuard::arm(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Panic unwind.
        let c = count.clone();
        let result = std::panic::catch_unwind(move || {
            let c2 = c.clone();
            let _guard = ReloadGuard::arm(move || {
                c2.fetch_add(1, Ordering::SeqCst);
            });
            panic!("simulated restore panic");
        });
        assert!(result.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // Disarmed after explicit reload: no double reload.
        {
            let c = count.clone();
            let mut guard = ReloadGuard::arm(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            guard.disarm();
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // A panicking reload during unwind is caught, not abort.
        let result = std::panic::catch_unwind(|| {
            let _guard = ReloadGuard::arm(|| panic!("reload panic"));
            panic!("restore panic");
        });
        assert!(result.is_err());
    }

    #[test]
    fn block6_pre_restore_snapshot_flushes_dirty_counters() {
        let _serial = backup::restore_gate_test_serial();
        // Major: the undo snapshot must carry counters that only
        // exist in memory (throttled spend), flushed under the
        // restore writer gate without deadlocking.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let created = state.api_keys.create(
            "capped",
            "default",
            Some("all"),
            vec![],
            vec![],
            false,
            false,
            false,
            None,
            None,
            false,
            None,
        );
        // First spend persists (throttle window open); second is
        // dirty in memory only.
        state.api_keys.record_spend(&created.id, Some(0.5));
        state.api_keys.record_spend(&created.id, Some(0.25));
        let _writer_gate = backup::restore_writer_gate();
        let snapshot_id = pre_restore_snapshot(&state).unwrap();
        drop(_writer_gate);
        let snapshot = load_snapshot(dir.path(), &snapshot_id).unwrap();
        let keys_doc = snapshot
            .file("api-keys.json")
            .and_then(|f| f.json.as_deref())
            .expect("snapshot carries api-keys.json");
        let keys: serde_json::Value = serde_json::from_str(keys_doc).unwrap();
        let cost = keys[0]["cost_usd"].as_f64().unwrap();
        assert!(
            (cost - 0.75).abs() < 1e-9,
            "snapshot cost {cost} must include unflushed spend"
        );
    }

    #[test]
    fn block8_backup_writers_recheck_operator_proof_after_gate_wait() {
        let _serial = backup::restore_gate_test_serial();
        // Writers x gate x proof matrix (Eli BLOCK8): restore
        // upload (JSON + sqlite), restore saved, snapshot
        // create/export/delete authorized by a session that a
        // rotation evicts during the gate wait all refuse 401
        // before any snapshot/write; the marker key and the
        // snapshot store are untouched.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let mut password = "first-password".to_string();
        state
            .auth
            .change_password(&password, None, state.auth.record_generation())
            .unwrap();
        // A full snapshot to restore/delete, taken before the
        // marker key exists: a landed restore would remove it.
        let full = backup::export_with_session_file(
            &state.config.data_dir,
            false,
            Some(&state.config.opencode_free_session_memo_file),
        )
        .unwrap();
        let snap = write_snapshot(&state.config.data_dir, &full).unwrap();
        let upload_text = serde_json::to_string(&full).unwrap();
        let marker = state
            .api_keys
            .try_create("marker", "default", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let snapshot_count = || {
            std::fs::read_dir(snapshot_dir(&state.config.data_dir))
                .map(|entries| entries.flatten().count())
                .unwrap_or(0)
        };
        assert_eq!(snapshot_count(), 1);

        for writer in [
            "restore-upload",
            "restore-sqlite",
            "restore-saved",
            "create",
            "export",
            "delete",
        ] {
            let stale = state.auth.login(&password).unwrap();
            let gate = backup::restore_writer_gate();
            let (tx, rx) = std::sync::mpsc::channel();
            let queued_state = state.clone();
            let snap_id = snap.id.clone();
            let upload_text = upload_text.clone();
            let queued = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert(
                    axum::http::header::AUTHORIZATION,
                    format!("Bearer {stale}").parse().unwrap(),
                );
                let status = runtime.block_on(async move {
                    match writer {
                        "restore-upload" => restore_upload(
                            State(queued_state),
                            headers,
                            Query(RestoreQuery::default()),
                            axum::body::Body::from(upload_text),
                        )
                        .await
                        .map(|resp| resp.status().as_u16())
                        .unwrap_or_else(|e| e.status),
                        "restore-sqlite" => {
                            let mut bytes = b"SQLite format 3\0".to_vec();
                            bytes.resize(100, 0);
                            restore_upload(
                                State(queued_state),
                                headers,
                                Query(RestoreQuery::default()),
                                axum::body::Body::from(bytes),
                            )
                            .await
                            .map(|resp| resp.status().as_u16())
                            .unwrap_or_else(|e| e.status)
                        }
                        "restore-saved" => restore_saved(
                            State(queued_state),
                            headers,
                            AxPath(snap_id),
                            Query(RestoreQuery::default()),
                        )
                        .await
                        .map(|_| 200)
                        .unwrap_or_else(|e| e.status),
                        "create" => create(
                            State(queued_state),
                            headers,
                            Query(FullQuery {
                                full: None,
                                redacted: None,
                                documents: None,
                                docs: None,
                            }),
                        )
                        .await
                        .map(|(status, _)| status.as_u16())
                        .unwrap_or_else(|e| e.status),
                        "export" => export_current(
                            State(queued_state),
                            headers,
                            Query(FullQuery {
                                full: None,
                                redacted: None,
                                documents: None,
                                docs: None,
                            }),
                        )
                        .await
                        .map(|resp| resp.status().as_u16())
                        .unwrap_or_else(|e| e.status),
                        _ => delete_snapshot(
                            State(queued_state),
                            headers,
                            AxPath(snap_id),
                            Query(DeleteQuery { force: None }),
                        )
                        .await
                        .map(|status| status.as_u16())
                        .unwrap_or_else(|e| e.status),
                    }
                });
                let _ = tx.send(status);
            });
            assert!(
                rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
                "{writer} must wait out the gated section"
            );
            // Rotation inside the gated section evicts the
            // queued writer's session.
            password = format!("rotated-{writer}-password");
            state
                .auth
                .change_password(&password, None, state.auth.record_generation())
                .unwrap();
            drop(gate);
            let status = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
            queued.join().unwrap();
            assert_eq!(status, 401, "{writer} with stale operator proof refused");
            assert!(
                state.api_keys.reveal(&marker.id).is_some(),
                "{writer} must not restore over the marker key"
            );
            assert_eq!(
                snapshot_count(),
                1,
                "{writer} must not create/delete snapshots or litter a pre-restore snapshot"
            );
        }
    }

    #[test]
    fn block8_redaction_writers_recheck_none_proofs_after_gate_wait() {
        let _serial = backup::restore_gate_test_serial();
        // Writers x gate x proof matrix (Eli BLOCK8): the
        // None-session proofs (master / admin / open-dev) on
        // the secret-redaction config + vault writers were
        // never rechecked. Open-dev put/unlock/lock/rekey
        // refuse after the first key closes the default in
        // the gate; a revoked admin put refuses; a master put
        // still lands after a rotation.
        fn queued(
            gate: backup::RestoreWriterGuard,
            handler: impl FnOnce() -> u16 + Send + 'static,
            inside: impl FnOnce(),
        ) -> u16 {
            let (tx, rx) = std::sync::mpsc::channel();
            let queued = std::thread::spawn(move || {
                let _ = tx.send(handler());
            });
            assert!(
                rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
                "writer must wait out the gated section"
            );
            inside();
            drop(gate);
            let status = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
            queued.join().unwrap();
            status
        }
        fn runtime() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        }
        fn open_dev_state(dir: &std::path::Path) -> Arc<AppState> {
            let mut raw = AppState::for_tests(Vec::new(), Some(dir.to_path_buf()));
            raw.auth.login_enabled = false;
            Arc::new(raw)
        }
        fn close_open_dev(state: &Arc<AppState>) {
            state
                .api_keys
                .try_create("first", "default", None, vec![], vec![], false, false, false, None, None, false, None)
                .unwrap();
        }

        for writer in ["put", "unlock", "lock", "rekey"] {
            let dir = tempfile::tempdir().unwrap();
            let state = open_dev_state(dir.path());
            if writer == "lock" || writer == "rekey" {
                state
                    .secret_redaction
                    .unlock_vault("vault-passphrase".to_string())
                    .unwrap();
            }
            let gate = backup::restore_writer_gate();
            let queued_state = state.clone();
            let status = queued(
                gate,
                move || {
                    runtime().block_on(async move {
                        match writer {
                            "put" => crate::server::secret_redaction::put_config(
                                State(queued_state),
                                HeaderMap::new(),
                                axum::body::Bytes::from(r#"{"enabled":true}"#),
                            )
                            .await
                            .status()
                            .as_u16(),
                            "unlock" => crate::server::secret_redaction::unlock_vault(
                                State(queued_state),
                                HeaderMap::new(),
                                axum::body::Bytes::from(
                                    r#"{"passphrase":"vault-passphrase"}"#,
                                ),
                            )
                            .await
                            .status()
                            .as_u16(),
                            "lock" => crate::server::secret_redaction::lock_vault(
                                State(queued_state),
                                HeaderMap::new(),
                            )
                            .await
                            .status()
                            .as_u16(),
                            _ => crate::server::secret_redaction::rekey_vault(
                                State(queued_state),
                                HeaderMap::new(),
                                axum::body::Bytes::from(
                                    r#"{"current_passphrase":"vault-passphrase","new_passphrase":"new-passphrase"}"#,
                                ),
                            )
                            .await
                            .status()
                            .as_u16(),
                        }
                    })
                },
                || close_open_dev(&state),
            );
            assert_eq!(status, 401, "open-dev {writer} refused after default closed");
            match writer {
                "put" => assert_eq!(
                    state.secret_redaction.document()["enabled"],
                    serde_json::json!(false),
                    "config unchanged"
                ),
                "unlock" => assert!(vault_locked(&state), "vault stays locked"),
                "lock" => assert!(!vault_locked(&state), "vault stays unlocked"),
                _ => {
                    state.secret_redaction.lock_vault().unwrap();
                    state
                        .secret_redaction
                        .unlock_vault("vault-passphrase".to_string())
                        .expect("old passphrase still works after refused rekey");
                }
            }
        }

        // Admin put, admin revoked inside the gate (the
        // require_management touch itself queues on the gate;
        // the proof recheck is what refuses the write).
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let gate = backup::restore_writer_gate();
        let queued_state = state.clone();
        let (admin_id, admin_key) = (admin.id.clone(), admin.key.clone());
        let status = queued(
            gate,
            move || {
                runtime().block_on(async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {admin_key}").parse().unwrap(),
                    );
                    crate::server::secret_redaction::put_config(
                        State(queued_state),
                        headers,
                        axum::body::Bytes::from(r#"{"enabled":true}"#),
                    )
                    .await
                    .status()
                    .as_u16()
                })
            },
            || {
                state.api_keys.revoke(&admin_id).unwrap();
            },
        );
        assert_eq!(status, 401, "revoked admin put refused");
        assert_eq!(
            state.secret_redaction.document()["enabled"],
            serde_json::json!(false)
        );

        // Master put queued behind a rotation still lands.
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        raw.config.api_key = Some("master-secret".into());
        let state = Arc::new(raw);
        let gate = backup::restore_writer_gate();
        let queued_state = state.clone();
        let status = queued(
            gate,
            move || {
                runtime().block_on(async move {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        axum::http::header::AUTHORIZATION,
                        "Bearer master-secret".parse().unwrap(),
                    );
                    crate::server::secret_redaction::put_config(
                        State(queued_state),
                        headers,
                        axum::body::Bytes::from(r#"{"enabled":true}"#),
                    )
                    .await
                    .status()
                    .as_u16()
                })
            },
            || {
                state
                    .auth
                    .change_password(
                        "rotated-password",
                        None,
                        state.auth.record_generation(),
                    )
                    .unwrap();
            },
        );
        assert_eq!(status, 200, "master put still current after rotation");
        assert_eq!(
            state.secret_redaction.document()["enabled"],
            serde_json::json!(true)
        );
    }
}

#[cfg(test)]
mod snapshot_read_tests {
    use super::*;

    #[test]
    fn oversize_snapshot_is_refused_and_unlisted() {
        let dir = tempfile::tempdir().unwrap();
        let backups = snapshot_dir(dir.path());
        std::fs::create_dir_all(&backups).unwrap();
        // Sparse: over the cap on stat, without writing 96 MiB of fixture.
        // Owned name, so prune's future-format check is exercised too.
        let huge_id = "omniroute-backup-huge.json";
        let huge = std::fs::File::create(backups.join(huge_id)).unwrap();
        huge.set_len(backup::MAX_UPLOAD_BYTES as u64 + 1).unwrap();
        drop(huge);

        let err = load_snapshot(dir.path(), huge_id).unwrap_err();
        assert_eq!(err.status, 413, "{}", err.message);
        assert!(err.message.contains("over the"), "{}", err.message);

        // Unlisted as a restorable snapshot; named invalid instead
        // of invisible, with its true size, like a corrupt entry.
        let (valid, invalid) = list_snapshots_detailed(dir.path());
        assert!(valid.is_empty(), "{valid:?}");
        assert_eq!(invalid.len(), 1, "{invalid:?}");
        assert_eq!(invalid[0].id, huge_id);
        assert_eq!(invalid[0].bytes, backup::MAX_UPLOAD_BYTES as u64 + 1);
        assert!(
            invalid[0].error.contains("over the"),
            "{}",
            invalid[0].error
        );

        // A normal snapshot still lists and loads (provenance gate
        // included: load refuses provenance-invalid snapshots).
        let snap = write_snapshot(
            dir.path(),
            &Backup {
                format_version: FORMAT_VERSION,
                mode: "redacted".to_string(),
                created_at_ms: 1,
                app_version: "test".to_string(),
                files: vec![],
                history_db: None,
                complete: false,
                envelope_warnings: Vec::new(),
            },
        )
        .unwrap();
        let (valid, invalid) = list_snapshots_detailed(dir.path());
        assert_eq!(valid.len(), 1, "{valid:?}");
        assert_eq!(invalid.len(), 1, "{invalid:?}");
        assert_eq!(
            load_snapshot(dir.path(), &snap.id).unwrap().mode,
            "redacted"
        );

        // Prune reaps the oversize owned entry through the same
        // capped read, and spares the valid snapshot.
        let removed = prune_snapshots(dir.path(), 1);
        assert_eq!(removed, vec![huge_id.to_string()]);
        assert!(!backups.join(huge_id).exists());
        assert!(backups.join(&snap.id).exists());
    }
}
