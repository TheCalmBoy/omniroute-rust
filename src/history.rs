//! Durable request history + management audit log, in SQLite.
//!
//! The request log in [`crate::state`] is a 500-entry ring buffer: fast, and
//! what the "recent requests" view reads, but it forgets everything older
//! than 500 requests and all of it on restart. This module is the durable
//! copy behind it.
//!
//! Storage
//! -------
//! `<data_dir>/history.db` (WAL, `synchronous=NORMAL`, 4 MB page cache),
//! two normalised tables — `history` (one row per completed request, every
//! ring field as its own column, no JSON blob) and `audit` (one row per
//! management action) — plus a `meta` table carrying the schema version and
//! the JSONL-import ledger. Config, providers, combos, settings and quota
//! counters stay JSON: they are small, hand-editable documents and gain
//! nothing from a database. Only append/query data lives here.
//!
//! Why SQLite over the daily JSONL this replaced (spike, 2026-12-19,
//! 200k records): 7-day aggregate 1466 ms -> 122 ms, recent-100
//! 2254 ms -> 0.1 ms, disk 113 MB -> 23 MB, at zero marginal dependency
//! cost (rusqlite was already shipped for the TS importer). Append is
//! slightly slower than JSONL and irrelevant at gateway scale because the
//! writer batches. `synchronous=FULL` per request would cost ~13.5 ms a
//! commit; NORMAL + WAL + one transaction per writer batch is the same
//! durability class as the old buffered JSONL flush (an OS crash may lose
//! the last batch; a process crash loses nothing committed).
//!
//! Concurrency
//! -----------
//! [`HistoryWriter`] hands records to a single dedicated OS thread over a
//! bounded channel; the thread inserts up to [`FLUSH_EVERY_LINES`] rows (or
//! whatever arrived within [`FLUSH_INTERVAL_MS`]) in one transaction.
//! `try_send` never blocks the request path: a full channel drops and
//! counts the record rather than stalling a request. Audit entries are
//! rare and worth more, so they insert synchronously on a second
//! connection (WAL allows the concurrent writer) instead of queueing.
//! Reads (analytics, logs export, `/v1/history`, `/v1/audit`) query SQL on
//! that same second connection; the ring buffer is unchanged.
//!
//! Migration and fallback
//! ----------------------
//! On boot, any legacy `history/*.jsonl` / `audit/*.jsonl` day files are
//! imported file by file, each in one transaction with a row-count check
//! (inserted + already-present must equal parsed) and a content-hash entry
//! in `meta`, so a crash between import and rename re-imports nothing.
//! Imported directories are renamed to `history-jsonl-backup/` /
//! `audit-jsonl-backup/` and kept, never deleted. If the database cannot
//! be opened, migrated or written at boot, the writer falls back to the
//! old daily-JSONL append (loudly logged) rather than blocking gateway
//! boot; the next successful boot imports those files too. A backup
//! restore stages `history.db.restore-pending`, applied here pre-open on
//! the next boot (see `server::backup`).

use crate::state::{AuditEntry, RequestLogEntry};
use rusqlite::{Connection, OptionalExtension};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Bumped when the persisted record shape changes. Carried in every row
/// (`v`) and in `meta` (`schema_version` for the table layout itself).
pub const SCHEMA_VERSION: u32 = 1;

/// Default retention. Overridable with `OMNIROUTE_HISTORY_RETENTION_DAYS`.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;

/// Audit rows keep the fixed window the JSONL audit prune always used;
/// the settings log-retention knob governs request history.
pub const AUDIT_RETENTION_DAYS: u64 = DEFAULT_RETENTION_DAYS;

/// Channel depth. 8192 records is deep enough to absorb a burst of
/// concurrent requests, small enough that a wedged writer cannot grow the
/// process without bound.
pub const CHANNEL_CAPACITY: usize = 8192;

/// Writer batch window: flush at least this often, even under light
/// traffic, so a crash costs at most this much history.
const FLUSH_INTERVAL_MS: u64 = 250;

/// Rows per transaction before an unconditional commit.
const FLUSH_EVERY_LINES: usize = 64;

/// Database file under the data dir, and the staged restore applied at
/// boot before the database is opened.
pub const DB_FILE: &str = "history.db";
pub const PENDING_RESTORE_FILE: &str = "history.db.restore-pending";

/// One persisted request.
///
/// Every field the ring entry carries is copied verbatim, so the history is
/// a superset of what the dashboard shows rather than a lossy summary. The
/// extra fields attribute a row to a process run and a position in the
/// stream: `v` (schema), `seq` (monotonic per process; gaps are dropped
/// records), `boot` (process start, epoch ms). `ts_iso` is derived from
/// `ts_ms` on read; it was stored in JSONL for grep-ability and is not a
/// column.
///
/// `cost` is deliberately absent: monetary figures belong to a rate table
/// joined on `provider`/`routed_model`, not baked into the row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HistoryRecord {
    pub v: u32,
    pub seq: u64,
    pub boot: u128,
    pub ts_iso: String,
    pub ts_ms: u128,
    pub model: String,
    #[serde(default)]
    pub combo: Option<String>,
    #[serde(default)]
    pub combo_known: bool,
    #[serde(default)]
    pub routed_model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub requester: Option<String>,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub client_ip: Option<String>,
    pub status: u16,
    pub latency_ms: u64,
    pub tokens_saved: i64,
    pub compressed: bool,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    /// Cache accounting reported by the provider. Old files predate these
    /// fields, so they deserialize as 0 and render as "not reported".
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub neurons: f64,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_reason: Option<String>,
    /// Dedupe identity for rows imported from another gateway
    /// (`ts-import:<sha256>`); `None` for native rows. Unique when set,
    /// so re-importing the same backup inserts nothing twice, and
    /// retention pruning exempts imported rows (explicitly restored
    /// history must not vanish at the next boot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
}

impl HistoryRecord {
    /// Build the persisted row for one ring entry. `seq` and `boot` are
    /// supplied by the caller because they belong to the writer's
    /// lifetime, not the entry's.
    pub fn from_entry(entry: &RequestLogEntry, seq: u64, boot: u128) -> Self {
        Self {
            v: SCHEMA_VERSION,
            seq,
            boot,
            ts_iso: rfc3339_utc(entry.ts_ms),
            ts_ms: entry.ts_ms,
            model: entry.model.clone(),
            combo: entry.combo.clone(),
            combo_known: entry.combo_known,
            routed_model: entry.routed_model.clone(),
            provider: entry.provider.clone(),
            account: entry.account.clone(),
            requester: entry.requester.clone(),
            endpoint: entry.endpoint.clone(),
            reasoning_effort: entry.reasoning_effort.clone(),
            client_ip: entry.client_ip.clone(),
            status: entry.status,
            latency_ms: entry.latency_ms,
            tokens_saved: entry.tokens_saved,
            compressed: entry.compressed,
            prompt_tokens: entry.prompt_tokens,
            completion_tokens: entry.completion_tokens,
            cache_read_tokens: entry.cache_read_tokens,
            cache_write_tokens: entry.cache_write_tokens,
            reasoning_tokens: entry.reasoning_tokens,
            neurons: entry.neurons,
            stream: entry.stream,
            selection_reason: entry.selection_reason.clone(),
            source_key: None,
        }
    }

    /// Stable row identity shared with the ring copy: the import
    /// source key when present (unique by construction), else
    /// `<boot_ms>-<seq>` — `boot`/`seq` are unique together in the
    /// table, so this never collides across restarts or imports.
    pub fn row_id(&self) -> String {
        match &self.source_key {
            Some(key) => key.clone(),
            None => format!("{}-{}", self.boot, self.seq),
        }
    }

    /// Round-trip back to the ring shape, so the CSV writer and its
    /// filters do not fork between ring and durable rows.
    pub fn to_entry(&self) -> RequestLogEntry {
        RequestLogEntry {
            id: self.row_id(),
            ts_ms: self.ts_ms,
            model: self.model.clone(),
            combo: self.combo.clone(),
            combo_known: self.combo_known,
            routed_model: self.routed_model.clone(),
            provider: self.provider.clone(),
            account: self.account.clone(),
            requester: self.requester.clone(),
            api_key_id: None,
            endpoint: self.endpoint.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            client_ip: self.client_ip.clone(),
            status: self.status,
            latency_ms: self.latency_ms,
            tokens_saved: self.tokens_saved,
            compressed: self.compressed,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            reasoning_tokens: self.reasoning_tokens,
            neurons: self.neurons,
            stream: self.stream,
            selection_reason: self.selection_reason.clone(),
        }
    }

    /// Total tokens billed for this request.
    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }

    /// Did the upstream succeed?
    pub fn is_ok(&self) -> bool {
        self.status < 400
    }
}

/// Which store is actually persisting, so health reporting never claims
/// SQLite while silently appending JSONL (or nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Sqlite,
    Jsonl,
    Disabled,
}

impl Backend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Backend::Sqlite => "sqlite",
            Backend::Jsonl => "jsonl",
            Backend::Disabled => "disabled",
        }
    }
}

/// Counters the writer exposes so an endpoint can report health.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct HistoryStats {
    /// Records handed to the writer thread and committed/appended.
    pub written: u64,
    /// Records dropped because the channel was full or a commit failed.
    /// Non-zero means the disk could not keep up — the ring buffer still
    /// holds the last 500, so nothing is invisible in the UI, only
    /// unpersisted.
    pub dropped: u64,
    /// Rows (SQLite) or day files (JSONL) removed by retention.
    pub pruned: u64,
    pub retention_days: u64,
    /// `"sqlite"`, `"jsonl"` (fallback) or `"disabled"`.
    pub backend: &'static str,
}

/// Compression + prompt-cache totals over all retained durable history
/// (native rows and TS-imported rows alike). The dashboard's
/// compression/cache section reads this instead of the in-memory ring,
/// which is empty after a restart and never sees imported history.
#[derive(Debug, Clone, Default)]
pub struct CompressionCacheStats {
    pub total_requests: u64,
    pub compressed_requests: u64,
    pub tokens_saved: i64,
    pub prompt_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_read_requests: u64,
    /// `(model, compressed requests, tokens saved)`, saved descending.
    pub by_model: Vec<(String, u64, i64)>,
}

/// Filters for the durable half of `GET /v1/logs`, mirroring the ring
/// predicates in `dashboard::log_matches` exactly (AND across facets, OR
/// within a comma-separated facet) so both halves describe one set.
#[derive(Debug, Default, Clone)]
pub struct LogFilter {
    pub providers: Vec<String>,
    pub combos: Vec<String>,
    pub endpoints: Vec<String>,
    pub accounts: Vec<String>,
    pub requesters: Vec<String>,
    /// Lowercased substring of model or routed model.
    pub model: Option<String>,
    /// Lowercased substring across model/routed/provider/combo/account/
    /// requester/endpoint, or an exact status code.
    pub q: Option<String>,
    pub statuses: Vec<u16>,
    pub classes: Vec<u16>,
    pub errors_only: bool,
    pub stream: Option<bool>,
    pub since_ms: Option<u128>,
    pub until_ms: Option<u128>,
    pub min_latency_ms: Option<u64>,
}

impl LogFilter {
    /// No user filter at all (the ring-partition bound is separate).
    pub fn is_unfiltered(&self) -> bool {
        self.providers.is_empty()
            && self.combos.is_empty()
            && self.endpoints.is_empty()
            && self.accounts.is_empty()
            && self.requesters.is_empty()
            && self.model.is_none()
            && self.q.is_none()
            && self.statuses.is_empty()
            && self.classes.is_empty()
            && !self.errors_only
            && self.stream.is_none()
            && self.since_ms.is_none()
            && self.until_ms.is_none()
            && self.min_latency_ms.is_none()
    }
}

/// One durable logs result: newest-first candidate rows (capped by the
/// caller's fetch bound), the true matched total, and facet counts as
/// `(dimension, [(value, count)])` — exclude-own-dimension: each
/// dimension counts over the set the other filters describe.
#[derive(Clone)]
pub struct LogPage {
    pub rows: Vec<HistoryRecord>,
    pub total: usize,
    pub facets: Vec<(&'static str, Vec<(String, u64)>)>,
}

/// Audit facet counts: `(value, count)` per dimension, busiest first
/// is the caller's formatting concern; counts are exact.
#[derive(Debug, Clone, Default)]
pub struct AuditFacets {
    pub action: Vec<(String, u64)>,
    pub ok: Vec<(String, u64)>,
}

#[derive(Debug, Default)]
struct Counters {
    written: AtomicU64,
    dropped: AtomicU64,
    pruned: AtomicU64,
}

enum Msg {
    Record(Box<HistoryRecord>),
    Flush(std::sync::mpsc::SyncSender<()>),
}

/// Second connection for synchronous audit inserts and SQL reads. The
/// writer thread owns its own connection; WAL + busy_timeout arbitrate.
struct Store {
    conn: Mutex<Connection>,
    path: PathBuf,
    /// Idle read connections for concurrent logs queries: WAL readers do
    /// not block each other, but one Mutex connection serialised every
    /// dashboard poll behind the slowest facet scan.
    readers: Mutex<Vec<Connection>>,
}

/// Handle held by [`crate::state::AppState`]: a channel sender, counters,
/// and (in SQLite mode) the read/audit connection.
#[derive(Clone)]
pub struct HistoryWriter {
    tx: Option<std::sync::mpsc::SyncSender<Msg>>,
    counters: Arc<Counters>,
    retention_days: Arc<AtomicU64>,
    /// Data dir (the database and the legacy directories live under it).
    dir: PathBuf,
    boot_ms: u128,
    seq: Arc<AtomicU64>,
    backend: Backend,
    store: Option<Arc<Store>>,
    /// 5s singleflight logs-page cache: live-tail polls and concurrent dashboard
    /// loads repeat the same facet scan over up to 400k rows; the ring
    /// half stays live, durable history changes at writer-flush cadence.
    logs_cache: Arc<Mutex<Option<(String, std::time::Instant, LogPage)>>>,
}

impl HistoryWriter {
    /// A writer that persists no request history. Used by
    /// `AppState::for_tests` and when nothing could be started. Audit
    /// entries still append to the legacy JSONL (see
    /// [`HistoryWriter::record_audit`]) and reads fall back to any JSONL
    /// day files present, matching the pre-SQLite behaviour tests rely on.
    pub fn disabled(dir: &Path) -> Self {
        Self {
            tx: None,
            counters: Arc::new(Counters::default()),
            retention_days: Arc::new(AtomicU64::new(DEFAULT_RETENTION_DAYS)),
            dir: dir.to_path_buf(),
            boot_ms: now_ms(),
            seq: Arc::new(AtomicU64::new(0)),
            backend: Backend::Disabled,
            store: None,
            logs_cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Open/migrate the database and start the writer thread, falling
    /// back to daily JSONL if SQLite is unavailable for any reason.
    /// Returns a disabled writer rather than failing: losing history is a
    /// degraded feature, not a reason to refuse to start a gateway.
    pub fn start(dir: PathBuf, retention_days: u64) -> Self {
        let retention_days = retention_days.max(1);
        let counters = Arc::new(Counters::default());
        let retention = Arc::new(AtomicU64::new(retention_days));

        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(
                path = %dir.display(),
                error = %e,
                "request history disabled: cannot create data directory"
            );
            return Self::disabled(&dir);
        }

        apply_pending_restore(&dir);

        match start_sqlite(&dir, retention_days, &counters) {
            Ok(store) => {
                let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(CHANNEL_CAPACITY);
                let thread = {
                    let dir = dir.clone();
                    let retention = retention.clone();
                    let counters = counters.clone();
                    std::thread::Builder::new()
                        .name("omniroute-history".into())
                        .spawn(move || run_sqlite_writer(rx, dir, retention, counters))
                };
                match thread {
                    Ok(_) => {
                        tracing::info!(
                            db = %dir.join(DB_FILE).display(),
                            retention_days,
                            "request history + audit: SQLite (WAL)"
                        );
                        return Self {
                            tx: Some(tx),
                            counters,
                            retention_days: retention,
                            dir,
                            boot_ms: now_ms(),
                            seq: Arc::new(AtomicU64::new(0)),
                            backend: Backend::Sqlite,
                            store: Some(store),
                            logs_cache: Arc::new(Mutex::new(None)),
                        };
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "history writer thread failed to spawn; falling back to JSONL");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "history database unavailable; falling back to daily JSONL (next boot retries SQLite and imports)"
                );
            }
        }

        Self::start_jsonl(dir, retention, counters)
    }

    fn start_jsonl(
        dir: PathBuf,
        retention: Arc<AtomicU64>,
        counters: Arc<Counters>,
    ) -> Self {
        let history_dir = dir.join("history");
        if let Err(e) = std::fs::create_dir_all(&history_dir) {
            tracing::warn!(
                path = %history_dir.display(),
                error = %e,
                "request history disabled: cannot create directory"
            );
            return Self::disabled(&dir);
        }
        match prune(&history_dir, retention.load(Ordering::Relaxed)) {
            Ok(n) => {
                counters.pruned.fetch_add(n, Ordering::Relaxed);
            }
            Err(e) => tracing::warn!(error = %e, "history retention pass failed"),
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(CHANNEL_CAPACITY);
        let thread = {
            let retention = retention.clone();
            let counters = counters.clone();
            std::thread::Builder::new()
                .name("omniroute-history".into())
                .spawn(move || run_jsonl_writer(rx, history_dir, retention, counters))
        };
        if let Err(e) = thread {
            tracing::warn!(error = %e, "request history disabled: cannot spawn writer thread");
            return Self::disabled(&dir);
        }
        tracing::info!(
            dir = %dir.join("history").display(),
            "request history: appending to daily JSONL (fallback)"
        );
        Self {
            tx: Some(tx),
            counters,
            retention_days: retention,
            dir,
            boot_ms: now_ms(),
            seq: Arc::new(AtomicU64::new(0)),
            backend: Backend::Jsonl,
            store: None,
            logs_cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Persist one request. Never blocks, never panics, never propagates
    /// an error: this sits on the hot path of every completed request.
    pub fn record(&self, entry: &RequestLogEntry) {
        let mut entry = entry.clone();
        self.record_assigning_id(&mut entry);
    }

    /// [`Self::record`] plus the stable row id: stamps `entry.id` with
    /// the `<boot_ms>-<seq>` the durable copy will carry, so the ring
    /// row and its flushed twin are the same row to every reader.
    /// The id is assigned even when persistence is disabled or the
    /// channel drops the record — identity must not depend on disk.
    pub fn record_assigning_id(&self, entry: &mut RequestLogEntry) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        entry.id = format!("{}-{seq}", self.boot_ms);
        let Some(tx) = self.tx.as_ref() else {
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let record = HistoryRecord::from_entry(entry, seq, self.boot_ms);
        if tx.try_send(Msg::Record(Box::new(record))).is_err() {
            // Full channel or writer gone. Dropping is the correct
            // response: blocking here would convert a slow disk into
            // slow requests.
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Persist one audit entry synchronously. Management actions are
    /// rare (not the request hot path) and an audit record that can
    /// vanish in a crash window is worth little. A failed SQLite insert
    /// falls back to the legacy JSONL append, which the next boot
    /// imports; the entry is never silently lost while disk works.
    pub fn record_audit(&self, entry: &AuditEntry) {
        if let Some(store) = &self.store {
            let inserted = store
                .conn
                .lock()
                .map_err(|_| "audit connection lock poisoned".to_string())
                .and_then(|conn| insert_audit(&conn, entry).map_err(|e| e.to_string()));
            match inserted {
                Ok(()) => return,
                Err(e) => tracing::warn!(
                    error = %e,
                    "audit insert failed; appending to JSONL fallback"
                ),
            }
        }
        append_audit_jsonl(&self.dir.join("audit"), entry);
    }

    /// Newest `limit` audit entries, newest first — the ring refill at
    /// boot. SQLite when available, else the legacy day files.
    pub fn audit_recent(&self, limit: usize) -> Vec<AuditEntry> {
        if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                if let Ok(rows) = query_audit_recent(&conn, limit) {
                    return rows;
                }
            }
            tracing::warn!("audit read from SQLite failed; trying JSONL");
        }
        load_audit_jsonl(&self.dir.join("audit"), limit)
    }

    /// Filtered audit page from SQL: `(page newest-first, total)`.
    /// `None` when not in SQLite mode, so the caller pages the ring.
    pub fn audit_page(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Option<(Vec<AuditEntry>, usize)> {
        let store = self.store.as_ref()?;
        let conn = store.conn.lock().ok()?;
        query_audit_page(&conn, actions, ok, text, offset, limit)
            .map_err(|e| tracing::warn!(error = %e, "audit page query failed"))
            .ok()
    }

    /// Audit facet counts from SQL, exclude-own-dimension: the action
    /// facet ignores the action filter (respecting ok/text) and vice
    /// versa, so a filtered view still shows what switching would
    /// yield. `None` when not in SQLite mode.
    pub fn audit_facets(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
    ) -> Option<AuditFacets> {
        let store = self.store.as_ref()?;
        let conn = store.conn.lock().ok()?;
        query_audit_facets(&conn, actions, ok, text)
            .map_err(|e| tracing::warn!(error = %e, "audit facet query failed"))
            .ok()
    }

    /// Every audit row matching the filters, newest first — the
    /// export-all path, deliberately not page-capped. `None` when
    /// not in SQLite mode (caller exports the ring).
    pub fn audit_export(
        &self,
        actions: &[&str],
        ok: Option<bool>,
        text: Option<&str>,
    ) -> Option<Vec<AuditEntry>> {
        let store = self.store.as_ref()?;
        let conn = store.conn.lock().ok()?;
        query_audit_page(&conn, actions, ok, text, 0, usize::MAX)
            .map(|(rows, _)| rows)
            .map_err(|e| tracing::warn!(error = %e, "audit export query failed"))
            .ok()
    }

    /// Which of these stable row ids (`<boot_ms>-<seq>`) exist in the
    /// durable history. Lets the logs merge recognise ring/durable
    /// twins on the boundary millisecond exactly, instead of by
    /// serialised shape. Empty when not in SQLite mode.
    pub fn existing_log_ids(&self, ids: &[String]) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        let Some(store) = self.store.as_ref() else { return out };
        let pairs: Vec<(i64, i64)> = ids
            .iter()
            .filter_map(|id| id.rsplit_once('-'))
            .filter_map(|(boot, seq)| Some((boot.parse().ok()?, seq.parse().ok()?)))
            .collect();
        if pairs.is_empty() {
            return out;
        }
        let Ok(conn) = store.conn.lock() else { return out };
        let marks: Vec<String> = pairs
            .iter()
            .enumerate()
            .map(|(i, _)| format!("(?{}, ?{})", 2 * i + 1, 2 * i + 2))
            .collect();
        let sql = format!(
            "SELECT boot, seq FROM history WHERE (boot, seq) IN ({})",
            marks.join(",")
        );
        let params: Vec<rusqlite::types::Value> = pairs
            .iter()
            .flat_map(|(boot, seq)| [(*boot).into(), (*seq).into()])
            .collect();
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            }) {
                for row in rows.flatten() {
                    out.insert(format!("{}-{}", row.0, row.1));
                }
            }
        }
        out
    }

    /// A fresh read-only connection for one read query. WAL allows
    /// concurrent readers, so analytics/history reads no longer queue
    /// behind each other (or audit inserts) on the shared connection
    /// mutex -- at Pedro scale one analytics scan held that mutex
    /// while materialising 400k rows and every other read waited.
    fn read_conn(&self) -> Option<Connection> {
        self.store.as_ref()?;
        let conn = Connection::open_with_flags(
            self.dir.join(DB_FILE),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).ok()?;
        // Small page cache: reads are either indexed point pages
        // (history) or a full sequential scan (analytics), neither
        // benefits from 4MB per connection -- and with a fresh
        // connection per read under concurrency, 4MB caches were
        // tens of MB of retained RSS on the perf gate.
        conn.execute_batch(
            "PRAGMA cache_size = -256; PRAGMA temp_store = MEMORY;",
        )
        .ok()?;
        Some(conn)
    }

    /// Stream persisted history for the last `days` UTC days, one
    /// record at a time, order not guaranteed (`ts_iso` empty -- see
    /// `row_to_record_iso`). Analytics aggregates over this
    /// instead of materialising every row: 400k records as a Vec (plus
    /// a second Vec of ring entries cloned from them) was ~600MB of
    /// RSS on the perf gate. The callback must not retain the record.
    pub fn for_each_recent(&self, days: u64, f: &mut dyn FnMut(&HistoryRecord)) {
        if let Some(conn) = self.read_conn() {
            match query_recent_each(&conn, days, f) {
                Ok(()) => return,
                Err(e) => tracing::warn!(error = %e, "history stream failed"),
            }
        } else if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                match query_recent_each(&conn, days, f) {
                    Ok(()) => return,
                    Err(e) => tracing::warn!(error = %e, "history stream failed"),
                }
            }
        }
        for rec in read_recent(&self.dir(), days) {
            f(&rec);
        }
    }

    /// Persisted history for the last `days` UTC days (today inclusive),
    /// oldest first. SQL in SQLite mode; legacy day files otherwise.
    pub fn recent(&self, days: u64) -> Vec<HistoryRecord> {
        if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                match query_recent(&conn, days) {
                    Ok(rows) => return rows,
                    Err(e) => tracing::warn!(error = %e, "history query failed"),
                }
            }
        }
        read_recent(&self.dir(), days)
    }

    /// Filtered history window, newest first, capped at `limit`, with
    /// the pre-cap total: the `/v1/history` contract. Filters are pushed
    /// into SQL in SQLite mode and applied in memory over the legacy
    /// files otherwise — same predicates either way.
    pub fn query(
        &self,
        days: u64,
        provider: Option<&str>,
        combo: Option<&str>,
        model_substr_lower: Option<&str>,
        errors_only: bool,
        limit: usize,
    ) -> (Vec<HistoryRecord>, usize) {
        if let Some(conn) = self.read_conn() {
            match query_filtered(
                &conn,
                days,
                provider,
                combo,
                model_substr_lower,
                errors_only,
                limit,
            ) {
                Ok(pair) => return pair,
                Err(e) => tracing::warn!(error = %e, "history filtered query failed"),
            }
        }
        if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                match query_filtered(
                    &conn,
                    days,
                    provider,
                    combo,
                    model_substr_lower,
                    errors_only,
                    limit,
                ) {
                    Ok(pair) => return pair,
                    Err(e) => tracing::warn!(error = %e, "history filtered query failed"),
                }
            }
        }
        let mut entries = read_recent(&self.dir(), days);
        entries.retain(|e| {
            provider.is_none_or(|p| e.provider.as_deref() == Some(p))
                && combo.is_none_or(|c| e.combo.as_deref() == Some(c))
                && model_substr_lower
                    .is_none_or(|m| e.model.to_lowercase().contains(m))
                && (!errors_only || e.status >= 400)
        });
        entries.reverse();
        let total = entries.len();
        entries.truncate(limit);
        (entries, total)
    }

    /// Compression + prompt-cache aggregates over all retained history.
    /// SQL `SUM`/`GROUP BY` in SQLite mode (283k imported rows aggregate
    /// in milliseconds); folded in memory over the legacy day files
    /// otherwise.
    pub fn compression_cache_stats(&self) -> CompressionCacheStats {
        // Fresh WAL reader, not the shared connection: this is a
        // full-history aggregate and must not serialise behind (or
        // block) audit inserts and other reads on the shared mutex.
        if let Some(conn) = self.read_conn() {
            match query_compression_cache_stats(&conn) {
                Ok(stats) => return stats,
                Err(e) => tracing::warn!(error = %e, "compression/cache stats query failed"),
            }
        } else if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                match query_compression_cache_stats(&conn) {
                    Ok(stats) => return stats,
                    Err(e) => tracing::warn!(error = %e, "compression/cache stats query failed"),
                }
            }
        }
        let mut stats = CompressionCacheStats::default();
        let mut by_model: std::collections::HashMap<String, (u64, i64)> =
            std::collections::HashMap::new();
        for r in read_recent(&self.dir(), 36_500) {
            stats.total_requests += 1;
            stats.prompt_tokens += i64_of(r.prompt_tokens as u128);
            stats.cache_read_tokens += i64_of(r.cache_read_tokens as u128);
            stats.cache_write_tokens += i64_of(r.cache_write_tokens as u128);
            if r.cache_read_tokens > 0 {
                stats.cache_read_requests += 1;
            }
            if r.compressed || r.tokens_saved > 0 {
                stats.compressed_requests += 1;
                stats.tokens_saved += r.tokens_saved;
                let model = r
                    .routed_model
                    .clone()
                    .unwrap_or_else(|| r.model.clone());
                let entry = by_model.entry(model).or_default();
                entry.0 += 1;
                entry.1 += r.tokens_saved;
            }
        }
        stats.by_model = by_model
            .into_iter()
            .map(|(m, (n, saved))| (m, n, saved))
            .collect();
        stats.by_model.sort_by(|a, b| b.2.cmp(&a.2));
        stats.by_model.truncate(50);
        stats
    }

    /// Durable half of `GET /v1/logs`: filtered page candidates, total and
    /// facets from SQL, so imported/persisted rows show even when the live
    /// ring is empty (restart, fresh import). `until_inclusive_ms` bounds
    /// the durable slice to rows at or before the oldest ring row; the
    /// caller dedupes same-millisecond ring twins on that boundary.
    /// `None` when not in SQLite mode (caller serves the ring alone).
    pub fn logs_page(
        &self,
        filter: &LogFilter,
        until_inclusive_ms: Option<u128>,
        fetch: usize,
    ) -> Option<LogPage> {
        let store = self.store.as_ref()?;
        // Unfiltered: the bound moves with every ring append, so
        // keying on it made the cache useless under traffic and
        // every poll queued behind the singleflight scan. The
        // durable half may lag the bound by the 5s TTL (the ring
        // half stays live); filtered queries keep exact keys.
        let cache_key = if filter.is_unfiltered() {
            format!("unfiltered|{fetch}")
        } else {
            format!("{filter:?}|{until_inclusive_ms:?}|{fetch}")
        };
        // Singleflight: hold the cache lock across the scan so a poll
        // storm queues behind one facet scan instead of launching 16
        // identical ones that starve every other endpoint. Callers run
        // on spawn_blocking, so waiting here blocks no async worker.
        let mut cache = self.logs_cache.lock().ok()?;
        if let Some((key, at, page)) = cache.as_ref() {
            if *key == cache_key && at.elapsed() < std::time::Duration::from_secs(5) {
                return Some(page.clone());
            }
        }
        let conn = store
            .readers
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .map(Ok)
            .unwrap_or_else(|| open_connection(&store.path))
            .map_err(|e| tracing::warn!(error = %e, "logs reader open failed"))
            .ok()?;
        let result = query_logs_page(&conn, filter, until_inclusive_ms, fetch)
            .map_err(|e| tracing::warn!(error = %e, "logs page query failed"))
            .ok();
        if let Ok(mut pool) = store.readers.lock() {
            if pool.len() < 4 {
                pool.push(conn);
            }
        }
        if let Some(page) = &result {
            *cache = Some((cache_key, std::time::Instant::now(), page.clone()));
        }
        result
    }

    /// Rows-only durable logs query (no total/facets): the boundary
    /// twin check needs candidate rows at one millisecond, and
    /// paying a grouped facet scan for it -- over the covering
    /// index, filtering on its last column -- cost a full-history
    /// scan per logs poll at Pedro scale.
    pub fn logs_rows(
        &self,
        filter: &LogFilter,
        until_inclusive_ms: Option<u128>,
        fetch: usize,
    ) -> Option<Vec<HistoryRecord>> {
        let store = self.store.as_ref()?;
        let conn = store
            .readers
            .lock()
            .ok()
            .and_then(|mut pool| pool.pop())
            .map(Ok)
            .unwrap_or_else(|| open_connection(&store.path))
            .map_err(|e| tracing::warn!(error = %e, "logs reader open failed"))
            .ok()?;
        let result = query_logs_rows(&conn, filter, until_inclusive_ms, fetch)
            .map_err(|e| tracing::warn!(error = %e, "logs rows query failed"))
            .ok();
        if let Ok(mut pool) = store.readers.lock() {
            if pool.len() < 4 {
                pool.push(conn);
            }
        }
        result
    }

    /// Drain the writer queue and commit what is pending (shutdown hook).
    /// Bounded wait: a wedged disk must not hang shutdown.
    pub fn flush(&self) {
        let Some(tx) = self.tx.as_ref() else { return };
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(1);
        if tx.try_send(Msg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(std::time::Duration::from_secs(2));
        }
    }

    pub fn stats(&self) -> HistoryStats {
        HistoryStats {
            written: self.counters.written.load(Ordering::Relaxed),
            dropped: self.counters.dropped.load(Ordering::Relaxed),
            pruned: self.counters.pruned.load(Ordering::Relaxed),
            retention_days: self.retention_days.load(Ordering::Relaxed),
            backend: self.backend.as_str(),
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Adopt a new retention window (settings edit) and prune now, so a
    /// shorter window takes effect immediately instead of at the next
    /// day boundary. Returns rows/files pruned.
    pub fn set_retention_days(&self, days: u64) -> u64 {
        let days = days.max(1);
        self.retention_days.store(days, Ordering::Relaxed);
        let pruned = if let Some(store) = &self.store {
            match store.conn.lock() {
                Ok(conn) => prune_db(&conn, days).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "history retention pass failed");
                    0
                }),
                Err(_) => 0,
            }
        } else {
            prune(&self.dir(), days).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "history retention pass failed");
                0
            })
        };
        self.counters.pruned.fetch_add(pruned, Ordering::Relaxed);
        pruned
    }

    /// Legacy day-file directory (fallback writer + JSONL reads).
    pub fn dir(&self) -> PathBuf {
        self.dir.join("history")
    }

    /// Data dir holding `history.db`.
    pub fn data_dir(&self) -> &Path {
        &self.dir
    }
}

// ---------------------------------------------------------------------------
// SQLite store
// ---------------------------------------------------------------------------

type DbResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn i64_of(v: u128) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn u128_of(v: i64) -> u128 {
    v.max(0) as u128
}

fn u64_of(v: i64) -> u64 {
    v.max(0) as u64
}

/// Open one connection with the spike's pragmas: WAL, synchronous=NORMAL,
/// 1 MB page cache (RSS budget: writer + shared + up to four pooled
/// readers each carry one), busy timeout for the writer/reader pair.
fn open_connection(path: &Path) -> DbResult<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // auto_vacuum must be set before tables exist to take effect without a
    // full VACUUM; harmless on an existing database.
    conn.execute_batch(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -4000;
         PRAGMA temp_store = MEMORY;",
    )?;
    Ok(conn)
}

const HISTORY_COLUMNS: &[(&str, &str)] = &[
    ("v", "INTEGER NOT NULL DEFAULT 1"),
    ("seq", "INTEGER NOT NULL"),
    ("boot", "INTEGER NOT NULL"),
    ("ts_ms", "INTEGER NOT NULL"),
    ("model", "TEXT NOT NULL"),
    ("combo", "TEXT"),
    ("combo_known", "INTEGER NOT NULL DEFAULT 0"),
    ("routed_model", "TEXT"),
    ("provider", "TEXT"),
    ("account", "TEXT"),
    ("requester", "TEXT"),
    ("endpoint", "TEXT NOT NULL DEFAULT ''"),
    ("reasoning_effort", "TEXT"),
    ("client_ip", "TEXT"),
    ("status", "INTEGER NOT NULL"),
    ("latency_ms", "INTEGER NOT NULL DEFAULT 0"),
    ("tokens_saved", "INTEGER NOT NULL DEFAULT 0"),
    ("compressed", "INTEGER NOT NULL DEFAULT 0"),
    ("prompt_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("completion_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("cache_read_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("cache_write_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0"),
    ("neurons", "REAL NOT NULL DEFAULT 0"),
    ("stream", "INTEGER NOT NULL DEFAULT 0"),
    ("selection_reason", "TEXT"),
    ("source_key", "TEXT"),
];

fn ensure_schema(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS history (
             id INTEGER PRIMARY KEY
         );
         CREATE TABLE IF NOT EXISTS audit (
             id INTEGER PRIMARY KEY,
             ts_ms INTEGER NOT NULL,
             action TEXT NOT NULL,
             detail TEXT NOT NULL,
             ok INTEGER NOT NULL
         );",
    )?;
    // Additive columns only: a database written by an older build gains
    // new columns with defaults; nothing is ever dropped or retyped.
    let existing: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(history)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.collect::<Result<_, _>>()?
    };
    for (name, decl) in HISTORY_COLUMNS {
        if !existing.iter().any(|c| c == name) {
            conn.execute_batch(&format!(
                "ALTER TABLE history ADD COLUMN {name} {decl}"
            ))?;
        }
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS history_boot_seq
             ON history (boot, seq);
         CREATE INDEX IF NOT EXISTS history_ts ON history (ts_ms);
         CREATE INDEX IF NOT EXISTS history_provider_ts
             ON history (provider, ts_ms);
         CREATE INDEX IF NOT EXISTS history_combo_ts
             ON history (combo, ts_ms);
         CREATE INDEX IF NOT EXISTS history_status_ts
             ON history (status, ts_ms);
         CREATE INDEX IF NOT EXISTS history_endpoint_ts
             ON history (endpoint, ts_ms);
         CREATE INDEX IF NOT EXISTS history_log_facets
             ON history (provider, combo, endpoint, status, stream, ts_ms);
         CREATE UNIQUE INDEX IF NOT EXISTS history_source_key
             ON history (source_key) WHERE source_key IS NOT NULL;
         CREATE INDEX IF NOT EXISTS audit_ts ON audit (ts_ms);
         CREATE INDEX IF NOT EXISTS audit_action_ts ON audit (action, ts_ms);
         CREATE TABLE IF NOT EXISTS log_facets (
             provider TEXT NOT NULL,
             combo TEXT NOT NULL,
             endpoint TEXT NOT NULL,
             status INTEGER NOT NULL,
             stream INTEGER NOT NULL,
             n INTEGER NOT NULL,
             PRIMARY KEY (provider, combo, endpoint, status, stream)
         );
         CREATE TRIGGER IF NOT EXISTS history_log_facets_ins
         AFTER INSERT ON history BEGIN
             INSERT INTO log_facets VALUES (
                 coalesce(NEW.provider,''), coalesce(NEW.combo,''),
                 NEW.endpoint, NEW.status, NEW.stream, 1)
             ON CONFLICT(provider, combo, endpoint, status, stream)
             DO UPDATE SET n = n + 1;
         END;
         CREATE TRIGGER IF NOT EXISTS history_log_facets_del
         AFTER DELETE ON history BEGIN
             UPDATE log_facets SET n = n - 1
             WHERE provider = coalesce(OLD.provider,'')
               AND combo = coalesce(OLD.combo,'')
               AND endpoint = OLD.endpoint AND status = OLD.status
               AND stream = OLD.stream;
         END;",
    )?;
    // One-time backfill for databases written before log_facets existed;
    // triggers keep it exact from here (insert, import, prune, replace).
    let facet_rows: i64 =
        conn.query_row("SELECT COUNT(*) FROM log_facets WHERE n > 0", [], |r| r.get(0))?;
    if facet_rows == 0 {
        conn.execute(
            "INSERT INTO log_facets \
             SELECT coalesce(provider,''), coalesce(combo,''), endpoint, \
                    status, stream, COUNT(*) FROM history \
             GROUP BY 1,2,3,4,5 \
             ON CONFLICT(provider, combo, endpoint, status, stream) \
             DO UPDATE SET n = excluded.n",
            [],
        )?;
    }
    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match version {
        None => {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)",
                [SCHEMA_VERSION.to_string()],
            )?;
        }
        Some(v) => {
            let v: u32 = v.parse().map_err(|_| {
                format!("history.db schema_version {v:?} is not a number")
            })?;
            if v > SCHEMA_VERSION {
                return Err(format!(
                    "history.db schema_version {v} is newer than this build \
                     understands ({SCHEMA_VERSION}); refusing to write"
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Boot sequence for SQLite mode: open, schema, import legacy JSONL,
/// retention. Any error sends the caller to the JSONL fallback with the
/// legacy files still in place.
fn start_sqlite(
    dir: &Path,
    retention_days: u64,
    counters: &Counters,
) -> DbResult<Arc<Store>> {
    let path = dir.join(DB_FILE);
    let conn = open_connection(&path)?;
    ensure_schema(&conn)?;
    let _ = crate::set_file_mode_600(&path);
    migrate_jsonl_dir(&conn, dir, "history")?;
    migrate_jsonl_dir(&conn, dir, "audit")?;
    match prune_db(&conn, retention_days) {
        Ok(n) => {
            counters.pruned.fetch_add(n, Ordering::Relaxed);
        }
        Err(e) => tracing::warn!(error = %e, "history retention pass failed"),
    }
    Ok(Arc::new(Store {
        conn: Mutex::new(conn),
        path,
        readers: Mutex::new(Vec::new()),
    }))
}

fn content_hash(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Import one legacy directory (`history` or `audit`) into the database,
/// then rename it to `<kind>-jsonl-backup/` (kept, never deleted).
///
/// Per file, one transaction: parse, insert-or-ignore, verify
/// inserted + already-present == parsed and the table grew by exactly the
/// inserted count, record `imported:<kind>:<file> = <sha256>:<len>` in
/// `meta`. The ledger makes the import idempotent across a crash before
/// the rename, and lets a file that grew by appends during a JSONL
/// fallback period import only its new tail.
fn migrate_jsonl_dir(conn: &Connection, dir: &Path, kind: &str) -> DbResult<()> {
    let src = dir.join(kind);
    if !src.is_dir() {
        return Ok(());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&src)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "jsonl")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| parse_day_key(s).is_some())
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return Ok(());
    }

    let table = kind; // table names match directory names by design
    let mut imported_rows = 0u64;
    let mut skipped_lines = 0u64;
    for file in &files {
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let bytes = std::fs::read(file)?;
        let hash = content_hash(&bytes);
        let ledger_key = format!("imported:{kind}:{name}");
        let prior: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [&ledger_key],
                |row| row.get(0),
            )
            .optional()?;
        // Work out which byte range is new.
        let start = match &prior {
            None => 0,
            Some(value) => {
                let (prior_hash, prior_len) = value
                    .rsplit_once(':')
                    .and_then(|(h, l)| l.parse::<usize>().ok().map(|l| (h, l)))
                    .unwrap_or(("", 0));
                if prior_hash == hash && prior_len == bytes.len() {
                    continue; // already imported verbatim
                }
                if prior_len < bytes.len()
                    && content_hash(&bytes[..prior_len]) == prior_hash
                {
                    prior_len // appended tail only
                } else {
                    0 // rewritten file: re-import, dedupe absorbs overlap
                }
            }
        };
        let text = String::from_utf8_lossy(&bytes[start..]);
        let before: i64 =
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })?;
        let tx = conn.unchecked_transaction()?;
        let mut parsed = 0u64;
        let mut inserted = 0u64;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let ok = if kind == "history" {
                match serde_json::from_str::<HistoryRecord>(line) {
                    Ok(record) => {
                        parsed += 1;
                        insert_history(&tx, &record)?
                    }
                    Err(_) => false,
                }
            } else {
                match serde_json::from_str::<AuditEntry>(line) {
                    Ok(entry) => {
                        parsed += 1;
                        insert_audit_counted(&tx, &entry)?
                    }
                    Err(_) => false,
                }
            };
            if ok {
                inserted += 1;
            } else if parsed == 0 || line.starts_with('{') {
                // Unparsable (crash-truncated tail) or duplicate: both
                // are counted below via parsed/inserted arithmetic.
                skipped_lines += 1;
            }
        }
        let after: i64 =
            tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })?;
        if after - before != inserted as i64 || inserted > parsed {
            return Err(format!(
                "JSONL import count mismatch for {kind}/{name}: parsed \
                 {parsed}, inserted {inserted}, table grew by {}",
                after - before
            )
            .into());
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![ledger_key, format!("{hash}:{}", bytes.len())],
        )?;
        tx.commit()?;
        imported_rows += inserted;
    }

    // Keep the originals: rename, never delete. A second migration (after
    // a fallback period) gets a timestamped sibling instead of merging.
    let backup = dir.join(format!("{kind}-jsonl-backup"));
    let target = if backup.exists() {
        dir.join(format!("{kind}-jsonl-backup-{}", now_ms()))
    } else {
        backup
    };
    match std::fs::rename(&src, &target) {
        Ok(()) => tracing::info!(
            kind,
            imported_rows,
            skipped_lines,
            backup = %target.display(),
            "legacy JSONL imported into history.db; originals kept"
        ),
        Err(e) => tracing::warn!(
            kind,
            error = %e,
            "JSONL imported but directory rename failed; ledger prevents re-import"
        ),
    }
    Ok(())
}

const INSERT_HISTORY: &str = "INSERT OR IGNORE INTO history (
    v, seq, boot, ts_ms, model, combo, combo_known, routed_model, provider,
    account, requester, endpoint, reasoning_effort, client_ip, status,
    latency_ms, tokens_saved, compressed, prompt_tokens, completion_tokens,
    cache_read_tokens, cache_write_tokens, reasoning_tokens, neurons,
    stream, selection_reason, source_key
) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,\
?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)";

/// Insert one history row; `true` when a row landed, `false` when the
/// `(boot, seq)` unique index absorbed a duplicate.
fn insert_history(conn: &Connection, r: &HistoryRecord) -> rusqlite::Result<bool> {
    let n = conn.execute(
        INSERT_HISTORY,
        rusqlite::params![
            r.v as i64,
            i64_of(r.seq as u128),
            i64_of(r.boot),
            i64_of(r.ts_ms),
            r.model,
            r.combo,
            r.combo_known as i64,
            r.routed_model,
            r.provider,
            r.account,
            r.requester,
            r.endpoint,
            r.reasoning_effort,
            r.client_ip,
            r.status as i64,
            i64_of(r.latency_ms as u128),
            r.tokens_saved,
            r.compressed as i64,
            i64_of(r.prompt_tokens as u128),
            i64_of(r.completion_tokens as u128),
            i64_of(r.cache_read_tokens as u128),
            i64_of(r.cache_write_tokens as u128),
            i64_of(r.reasoning_tokens as u128),
            r.neurons,
            r.stream as i64,
            r.selection_reason,
            r.source_key,
        ],
    )?;
    Ok(n > 0)
}

fn insert_audit(conn: &Connection, e: &AuditEntry) -> rusqlite::Result<()> {
    insert_audit_counted(conn, e).map(|_| ())
}

/// Audit rows have no natural key; duplicates are absorbed by the import
/// ledger, not here, so this always inserts.
fn insert_audit_counted(conn: &Connection, e: &AuditEntry) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "INSERT INTO audit (ts_ms, action, detail, ok) VALUES (?1,?2,?3,?4)",
        rusqlite::params![i64_of(e.ts_ms), e.action, e.detail, e.ok as i64],
    )?;
    Ok(n > 0)
}

const HISTORY_SELECT: &str = "SELECT v, seq, boot, ts_ms, model, combo, \
    combo_known, routed_model, provider, account, requester, endpoint, \
    reasoning_effort, client_ip, status, latency_ms, tokens_saved, \
    compressed, prompt_tokens, completion_tokens, cache_read_tokens, \
    cache_write_tokens, reasoning_tokens, neurons, stream, \
    selection_reason, source_key FROM history";

fn row_to_record(row: &rusqlite::Row) -> rusqlite::Result<HistoryRecord> {
    row_to_record_iso(row, true)
}

/// `with_iso=false` skips formatting `ts_iso` per row: the analytics
/// stream folds 400k rows and never reads it, so formatting a
/// timestamp string per row was pure waste. Streamed records carry
/// an empty `ts_iso`; every other field is exact.
fn row_to_record_iso(row: &rusqlite::Row, with_iso: bool) -> rusqlite::Result<HistoryRecord> {
    let ts_ms = u128_of(row.get(3)?);
    Ok(HistoryRecord {
        v: u64_of(row.get(0)?) as u32,
        seq: u64_of(row.get(1)?),
        boot: u128_of(row.get(2)?),
        ts_iso: if with_iso { rfc3339_utc(ts_ms) } else { String::new() },
        ts_ms,
        model: row.get(4)?,
        combo: row.get(5)?,
        combo_known: row.get::<_, i64>(6)? != 0,
        routed_model: row.get(7)?,
        provider: row.get(8)?,
        account: row.get(9)?,
        requester: row.get(10)?,
        endpoint: row.get(11)?,
        reasoning_effort: row.get(12)?,
        client_ip: row.get(13)?,
        status: u64_of(row.get(14)?) as u16,
        latency_ms: u64_of(row.get(15)?),
        tokens_saved: row.get(16)?,
        compressed: row.get::<_, i64>(17)? != 0,
        prompt_tokens: u64_of(row.get(18)?),
        completion_tokens: u64_of(row.get(19)?),
        cache_read_tokens: u64_of(row.get(20)?),
        cache_write_tokens: u64_of(row.get(21)?),
        reasoning_tokens: u64_of(row.get(22)?),
        neurons: row.get(23)?,
        stream: row.get::<_, i64>(24)? != 0,
        selection_reason: row.get(25)?,
        source_key: row.get(26)?,
    })
}

/// Start-of-window cutoff matching the JSONL day-file semantics: keep
/// `days` UTC days including today.
fn window_cutoff_ms(days: u64) -> i64 {
    let today_days = (now_ms() / 86_400_000) as i64;
    (today_days - days.max(1) as i64 + 1) * 86_400_000
}

fn query_compression_cache_stats(
    conn: &Connection,
) -> rusqlite::Result<CompressionCacheStats> {
    let mut stats = conn.query_row(
        "SELECT COUNT(*), \
                COALESCE(SUM(compressed != 0 OR tokens_saved > 0), 0), \
                COALESCE(SUM(tokens_saved), 0), \
                COALESCE(SUM(prompt_tokens), 0), \
                COALESCE(SUM(cache_read_tokens), 0), \
                COALESCE(SUM(cache_write_tokens), 0), \
                COALESCE(SUM(cache_read_tokens > 0), 0) \
         FROM history",
        [],
        |row| {
            Ok(CompressionCacheStats {
                total_requests: row.get::<_, i64>(0)?.max(0) as u64,
                compressed_requests: row.get::<_, i64>(1)?.max(0) as u64,
                tokens_saved: row.get(2)?,
                prompt_tokens: row.get(3)?,
                cache_read_tokens: row.get(4)?,
                cache_write_tokens: row.get(5)?,
                cache_read_requests: row.get::<_, i64>(6)?.max(0) as u64,
                by_model: Vec::new(),
            })
        },
    )?;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(NULLIF(routed_model, ''), model) AS m, COUNT(*), \
                COALESCE(SUM(tokens_saved), 0) \
         FROM history WHERE compressed != 0 OR tokens_saved > 0 \
         GROUP BY m ORDER BY 3 DESC LIMIT 50",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?.max(0) as u64,
            row.get::<_, i64>(2)?,
        ))
    })?;
    stats.by_model = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(stats)
}

fn query_recent(conn: &Connection, days: u64) -> rusqlite::Result<Vec<HistoryRecord>> {
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT} WHERE ts_ms >= ?1 ORDER BY ts_ms, id"
    ))?;
    let rows = stmt.query_map([window_cutoff_ms(days)], row_to_record)?;
    rows.collect()
}

fn query_recent_each(
    conn: &Connection,
    days: u64,
    f: &mut dyn FnMut(&HistoryRecord),
) -> rusqlite::Result<()> {
    // No ORDER BY: analytics aggregation is order-independent, and
    // sorting 400k rows (or index-walking them in ts order with
    // random table access) cost more than the scan itself. Table
    // scan is insertion order, which for history is chronological
    // in practice.
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT} WHERE ts_ms >= ?1"
    ))?;
    let rows = stmt.query_map([window_cutoff_ms(days)], |row| {
        row_to_record_iso(row, false)
    })?;
    for row in rows {
        f(&row?);
    }
    Ok(())
}

fn query_filtered(
    conn: &Connection,
    days: u64,
    provider: Option<&str>,
    combo: Option<&str>,
    model_substr_lower: Option<&str>,
    errors_only: bool,
    limit: usize,
) -> rusqlite::Result<(Vec<HistoryRecord>, usize)> {
    let mut clauses = vec!["ts_ms >= ?1".to_string()];
    let mut params: Vec<rusqlite::types::Value> =
        vec![window_cutoff_ms(days).into()];
    let mut bind = |clause: &str, value: rusqlite::types::Value,
                    clauses: &mut Vec<String>| {
        params.push(value);
        clauses.push(format!("{clause} ?{}", params.len()));
    };
    if let Some(p) = provider {
        bind("provider =", p.to_string().into(), &mut clauses);
    }
    if let Some(c) = combo {
        bind("combo =", c.to_string().into(), &mut clauses);
    }
    if let Some(m) = model_substr_lower {
        params.push(m.to_string().into());
        clauses.push(format!("instr(lower(model), ?{}) > 0", params.len()));
    }
    if errors_only {
        clauses.push("status >= 400".to_string());
    }
    let where_sql = clauses.join(" AND ");
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM history WHERE {where_sql}"),
        rusqlite::params_from_iter(params.iter()),
        |r| r.get(0),
    )?;
    params.push((limit as i64).into());
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT} WHERE {where_sql} ORDER BY ts_ms DESC, id DESC \
         LIMIT ?{}",
        params.len()
    ))?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(params.iter()),
        row_to_record,
    )?;
    Ok((rows.collect::<Result<_, _>>()?, total.max(0) as usize))
}

/// Facet dimensions in display order; index-aligned everywhere.
pub const LOG_FACET_DIMS: [&str; 5] = ["provider", "combo", "endpoint", "status_class", "stream"];

impl LogFilter {
    /// Is this dimension's own filter active? Only then does its
    /// exclude-own-dimension facet differ from the matched-set facet.
    fn dim_active(&self, dim: &str) -> bool {
        match dim {
            "provider" => !self.providers.is_empty(),
            "combo" => !self.combos.is_empty(),
            "endpoint" => !self.endpoints.is_empty(),
            "status_class" => {
                !self.statuses.is_empty() || !self.classes.is_empty() || self.errors_only
            }
            "stream" => self.stream.is_some(),
            _ => false,
        }
    }

    /// This filter with one dimension's own predicates cleared — the
    /// exclude-own-dimension facet set for that dimension.
    fn excluding(&self, dim: &str) -> LogFilter {
        let mut f = self.clone();
        match dim {
            "provider" => f.providers.clear(),
            "combo" => f.combos.clear(),
            "endpoint" => f.endpoints.clear(),
            "status_class" => {
                f.statuses.clear();
                f.classes.clear();
                f.errors_only = false;
            }
            "stream" => f.stream = None,
            _ => {}
        }
        f
    }
}

fn log_filter_clauses(
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
) -> (Vec<String>, Vec<rusqlite::types::Value>, bool) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    let bind = |params: &mut Vec<rusqlite::types::Value>,
                    clauses: &mut Vec<String>,
                    clause: &str,
                    value: rusqlite::types::Value| {
        params.push(value);
        clauses.push(format!("{clause} ?{}", params.len()));
    };
    // Facet absent-value buckets ((unrouted)/(none)/(unknown)/(no key))
    // are filterable values: they match rows where the column is NULL
    // or empty, exactly the rows the facet counts under that label.
    let in_list = |params: &mut Vec<rusqlite::types::Value>,
                       clauses: &mut Vec<String>,
                       column: &str,
                       bucket: &str,
                       values: &[String]| {
        if values.is_empty() {
            return;
        }
        let real: Vec<&String> = values.iter().filter(|v| v.as_str() != bucket).collect();
        let mut parts: Vec<String> = Vec::new();
        if !real.is_empty() {
            let marks: Vec<String> = real
                .iter()
                .map(|v| {
                    params.push((*v).clone().into());
                    format!("?{}", params.len())
                })
                .collect();
            parts.push(format!("{column} IN ({})", marks.join(",")));
        }
        if values.iter().any(|v| v == bucket) {
            parts.push(format!("({column} IS NULL OR {column} = '')"));
        }
        clauses.push(format!("({})", parts.join(" OR ")));
    };
    in_list(&mut params, &mut clauses, "provider", "(unrouted)", &f.providers);
    in_list(&mut params, &mut clauses, "combo", "(none)", &f.combos);
    in_list(&mut params, &mut clauses, "endpoint", "(unknown)", &f.endpoints);
    in_list(&mut params, &mut clauses, "account", "(none)", &f.accounts);
    in_list(&mut params, &mut clauses, "requester", "(no key)", &f.requesters);
    if let Some(m) = &f.model {
        params.push(m.clone().into());
        let n = params.len();
        clauses.push(format!(
            "(instr(lower(model), ?{n}) > 0 \
              OR instr(lower(coalesce(routed_model,'')), ?{n}) > 0)"
        ));
    }
    if let Some(text) = &f.q {
        params.push(text.clone().into());
        let n = params.len();
        clauses.push(format!(
            "(instr(lower(model || ' ' || coalesce(routed_model,'') || ' ' \
              || coalesce(provider,'') || ' ' || coalesce(combo,'') || ' ' \
              || coalesce(account,'') || ' ' || coalesce(requester,'') || ' ' \
              || endpoint), ?{n}) > 0 OR CAST(status AS TEXT) = ?{n})"
        ));
    }
    if !f.statuses.is_empty() {
        let marks: Vec<String> = f
            .statuses
            .iter()
            .map(|s| {
                params.push((*s as i64).into());
                format!("?{}", params.len())
            })
            .collect();
        clauses.push(format!("status IN ({})", marks.join(",")));
    }
    if !f.classes.is_empty() {
        let marks: Vec<String> = f
            .classes
            .iter()
            .map(|c| {
                params.push((*c as i64).into());
                format!("?{}", params.len())
            })
            .collect();
        clauses.push(format!("status / 100 IN ({})", marks.join(",")));
    }
    if f.errors_only {
        clauses.push("status >= 400".to_string());
    }
    if let Some(stream) = f.stream {
        bind(&mut params, &mut clauses, "stream =", (stream as i64).into());
    }
    if let Some(since) = f.since_ms {
        bind(&mut params, &mut clauses, "ts_ms >=", i64_of(since).into());
    }
    if let Some(until) = f.until_ms {
        bind(&mut params, &mut clauses, "ts_ms <=", i64_of(until).into());
    }
    // The ring-partition bound is not a user filter: remember
    // whether the filter itself is empty before adding it, because
    // the facet fast path below keys on that. (Keying on
    // clauses.is_empty() after the bound made every poll with a
    // non-empty ring fall back to grouping 400k rows -- the perf
    // gate's chat tasks fill the ring, so logs p50 was 360ms and
    // the scan starved every other surface.)
    if let Some(min) = f.min_latency_ms {
        bind(&mut params, &mut clauses, "latency_ms >=", (min as i64).into());
    }
    let unfiltered = clauses.is_empty();
    if let Some(bound) = until_inclusive_ms {
        bind(&mut params, &mut clauses, "ts_ms <=", i64_of(bound).into());
    }
    (clauses, params, unfiltered)
}

fn query_logs_rows(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
    fetch: usize,
) -> rusqlite::Result<Vec<HistoryRecord>> {
    let (clauses, mut params, _) = log_filter_clauses(f, until_inclusive_ms);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    params.push((fetch as i64).into());
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT}{where_sql} ORDER BY ts_ms DESC, id DESC LIMIT ?{}",
        params.len()
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), row_to_record)?;
    rows.collect()
}

/// One grouped scan yields a total and every facet dimension over the
/// set `f` describes; aggregating the (bounded) group rows in Rust
/// beats five scans of a 283k-row imported history on every poll.
fn log_facet_scan(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
) -> rusqlite::Result<(i64, [std::collections::HashMap<String, i64>; 5])> {
    let (clauses, params, unfiltered) = log_filter_clauses(f, until_inclusive_ms);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let mut facet_maps: [std::collections::HashMap<String, i64>; 5] =
        Default::default();
    let mut total: i64 = 0;
    {
        // Unfiltered: trigger-maintained log_facets aggregate (hundreds
        // of rows) instead of scanning 400k history rows per poll.
        // The ring-partition bound is applied by subtracting the
        // grouped rows after it -- those are the ring's own flushed
        // copies, an indexed range of roughly ring size. Filtered:
        // raw columns in covering-index order -- expressions would
        // force a temp B-tree over the whole history. Labelling
        // happens in Rust over the bounded group rows either way.
        let mut scans: Vec<(String, Vec<rusqlite::types::Value>, i64)> = Vec::new();
        if unfiltered {
            scans.push((
                "SELECT provider, combo, endpoint, status, stream, n \
                 FROM log_facets WHERE n > 0"
                    .to_string(),
                Vec::new(),
                1,
            ));
            if let Some(bound) = until_inclusive_ms {
                scans.push((
                    // INDEXED BY: without it the planner walks the
                    // facet covering index over all history and
                    // filters on its last column.
                    "SELECT provider, combo, endpoint, status, stream, COUNT(*) \
                     FROM history INDEXED BY history_ts \
                     WHERE ts_ms > ?1 GROUP BY 1,2,3,4,5"
                        .to_string(),
                    vec![i64_of(bound).into()],
                    -1,
                ));
            }
        } else {
            scans.push((
                format!(
                    "SELECT provider, combo, endpoint, status, stream, COUNT(*) \
                     FROM history{where_sql} GROUP BY 1,2,3,4,5"
                ),
                params.clone(),
                1,
            ));
        }
        for (sql, scan_params, sign) in scans {
            let mut stmt = conn.prepare(&sql)?;
            let rows =
                stmt.query_map(rusqlite::params_from_iter(scan_params.iter()), |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?;
            for row in rows {
                let (provider, combo, endpoint, status, stream, count) = row?;
                let count = sign * count.max(0);
                total += count;
                let values = [
                    provider
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| "(unrouted)".into()),
                    combo
                        .filter(|c| !c.is_empty())
                        .unwrap_or_else(|| "(none)".into()),
                    if endpoint.is_empty() { "(unknown)".into() } else { endpoint },
                    format!("{}xx", status / 100),
                    if stream != 0 { "true".into() } else { "false".into() },
                ];
                for (map, value) in facet_maps.iter_mut().zip(values) {
                    *map.entry(value).or_default() += count;
                }
            }
        }
    }
    Ok((total, facet_maps))
}

fn query_logs_page(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
    fetch: usize,
) -> rusqlite::Result<LogPage> {
    let (total, mut facet_maps) = log_facet_scan(conn, f, until_inclusive_ms)?;
    // Exclude-own-dimension facets: a dimension whose own filter is
    // active is recounted over the set the *other* filters describe,
    // so selecting provider=alpha does not collapse the provider
    // facet to alpha alone. Inactive dimensions already describe
    // that set, so the common one-filter poll pays one extra scan.
    for (i, dim) in LOG_FACET_DIMS.iter().enumerate() {
        if f.dim_active(dim) {
            let (_, maps) = log_facet_scan(conn, &f.excluding(dim), until_inclusive_ms)?;
            facet_maps[i] = maps.into_iter().nth(i).unwrap_or_default();
        }
    }
    let facets = LOG_FACET_DIMS
        .into_iter()
        .zip(facet_maps)
        .map(|(dim, map)| {
            (
                dim,
                map.into_iter()
                    .filter(|(_, c)| *c > 0)
                    .map(|(v, c)| (v, c as u64))
                    .collect(),
            )
        })
        .collect();
    let (clauses, mut params, _) = log_filter_clauses(f, until_inclusive_ms);
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    params.push((fetch.min(i64::MAX as usize) as i64).into());
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT}{where_sql} ORDER BY ts_ms DESC, id DESC LIMIT ?{}",
        params.len()
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), row_to_record)?;
    Ok(LogPage {
        rows: rows.collect::<Result<_, _>>()?,
        total: total.max(0) as usize,
        facets,
    })
}

fn row_to_audit(row: &rusqlite::Row) -> rusqlite::Result<AuditEntry> {
    Ok(AuditEntry {
        ts_ms: u128_of(row.get(0)?),
        action: row.get(1)?,
        detail: row.get(2)?,
        ok: row.get::<_, i64>(3)? != 0,
    })
}

fn query_audit_recent(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut stmt = conn.prepare(
        "SELECT ts_ms, action, detail, ok FROM audit \
         ORDER BY ts_ms DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], row_to_audit)?;
    rows.collect()
}

fn audit_where(
    actions: &[&str],
    ok: Option<bool>,
    text: Option<&str>,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    if !actions.is_empty() {
        let placeholders: Vec<String> = actions
            .iter()
            .map(|a| {
                params.push(a.to_string().into());
                format!("?{}", params.len())
            })
            .collect();
        clauses.push(format!("action IN ({})", placeholders.join(",")));
    }
    if let Some(ok) = ok {
        params.push((ok as i64).into());
        clauses.push(format!("ok = ?{}", params.len()));
    }
    if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
        params.push(text.to_lowercase().into());
        let n = params.len();
        clauses.push(format!(
            "(instr(lower(action), ?{n}) > 0 OR instr(lower(detail), ?{n}) > 0)"
        ));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (where_sql, params)
}

fn query_audit_facets(
    conn: &Connection,
    actions: &[&str],
    ok: Option<bool>,
    text: Option<&str>,
) -> rusqlite::Result<AuditFacets> {
    // Exclude-own-dimension: action counts ignore the action filter,
    // ok counts ignore the ok filter; text applies to both.
    let (where_sql, params) = audit_where(&[], ok, text);
    let mut stmt = conn.prepare(&format!(
        "SELECT action, COUNT(*) FROM audit{where_sql} GROUP BY action"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u64))
    })?;
    let action: Vec<(String, u64)> = rows.collect::<Result<_, _>>()?;
    let (where_sql, params) = audit_where(actions, None, text);
    let mut stmt = conn.prepare(&format!(
        "SELECT ok, COUNT(*) FROM audit{where_sql} GROUP BY ok"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
        Ok((
            if row.get::<_, i64>(0)? != 0 { "true".to_string() } else { "false".to_string() },
            row.get::<_, i64>(1)?.max(0) as u64,
        ))
    })?;
    let ok: Vec<(String, u64)> = rows.collect::<Result<_, _>>()?;
    Ok(AuditFacets { action, ok })
}

fn query_audit_page(
    conn: &Connection,
    actions: &[&str],
    ok: Option<bool>,
    text: Option<&str>,
    offset: usize,
    limit: usize,
) -> rusqlite::Result<(Vec<AuditEntry>, usize)> {
    let (where_sql, mut params) = audit_where(actions, ok, text);
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM audit{where_sql}"),
        rusqlite::params_from_iter(params.iter()),
        |r| r.get(0),
    )?;
    params.push((limit.min(i64::MAX as usize) as i64).into());
    params.push((offset.min(i64::MAX as usize) as i64).into());
    let mut stmt = conn.prepare(&format!(
        "SELECT ts_ms, action, detail, ok FROM audit{where_sql} \
         ORDER BY ts_ms DESC, id DESC LIMIT ?{} OFFSET ?{}",
        params.len() - 1,
        params.len()
    ))?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(params.iter()),
        row_to_audit,
    )?;
    Ok((rows.collect::<Result<_, _>>()?, total.max(0) as usize))
}

/// Retention: delete rows older than the window, then hand freed pages
/// back incrementally. History follows the configured window; audit keeps
/// its fixed one. Returns total rows deleted.
fn prune_db(conn: &Connection, retention_days: u64) -> rusqlite::Result<u64> {
    let history = conn.execute(
        "DELETE FROM history WHERE ts_ms < ?1 AND source_key IS NULL",
        [window_cutoff_ms(retention_days)],
    )?;
    let audit = conn.execute(
        "DELETE FROM audit WHERE ts_ms < ?1",
        [window_cutoff_ms(AUDIT_RETENTION_DAYS)],
    )?;
    if history + audit > 0 {
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
    }
    Ok((history + audit) as u64)
}

/// SQLite writer thread: batch channel records into one transaction per
/// flush (64 rows or 250 ms), run retention when the UTC day rolls over,
/// drain on disconnect. A failed commit is counted and logged; the next
/// batch retries on a reopened connection.
fn run_sqlite_writer(
    rx: std::sync::mpsc::Receiver<Msg>,
    dir: PathBuf,
    retention_days: Arc<AtomicU64>,
    counters: Arc<Counters>,
) {
    let path = dir.join(DB_FILE);
    let mut conn = match open_connection(&path) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(error = %e, "history writer could not open database");
            None
        }
    };
    let mut last_prune_day = day_key(now_ms());
    let mut batch: Vec<HistoryRecord> = Vec::with_capacity(FLUSH_EVERY_LINES);

    let commit = |conn: &mut Option<Connection>,
                  batch: &mut Vec<HistoryRecord>,
                  counters: &Counters| {
        if batch.is_empty() {
            return;
        }
        if conn.is_none() {
            *conn = open_connection(&path).ok();
        }
        let result = conn.as_ref().map(|c| {
            let tx = c.unchecked_transaction()?;
            let mut inserted = 0u64;
            {
                let mut stmt = tx.prepare(INSERT_HISTORY)?;
                for record in batch.iter() {
                    inserted += stmt.execute(rusqlite::params![
                        record.v as i64,
                        i64_of(record.seq as u128),
                        i64_of(record.boot),
                        i64_of(record.ts_ms),
                        record.model,
                        record.combo,
                        record.combo_known as i64,
                        record.routed_model,
                        record.provider,
                        record.account,
                        record.requester,
                        record.endpoint,
                        record.reasoning_effort,
                        record.client_ip,
                        record.status as i64,
                        i64_of(record.latency_ms as u128),
                        record.tokens_saved,
                        record.compressed as i64,
                        i64_of(record.prompt_tokens as u128),
                        i64_of(record.completion_tokens as u128),
                        i64_of(record.cache_read_tokens as u128),
                        i64_of(record.cache_write_tokens as u128),
                        i64_of(record.reasoning_tokens as u128),
                        record.neurons,
                        record.stream as i64,
                        record.selection_reason,
                        record.source_key,
                    ])? as u64;
                }
            }
            tx.commit()?;
            Ok::<u64, rusqlite::Error>(inserted)
        });
        match result {
            Some(Ok(inserted)) => {
                counters.written.fetch_add(inserted, Ordering::Relaxed);
                let absorbed = batch.len() as u64 - inserted;
                if absorbed > 0 {
                    counters.dropped.fetch_add(absorbed, Ordering::Relaxed);
                }
            }
            Some(Err(e)) => {
                tracing::warn!(
                    error = %e,
                    rows = batch.len(),
                    "history commit failed; batch dropped, reopening"
                );
                counters
                    .dropped
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
                *conn = None;
            }
            None => {
                counters
                    .dropped
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
        }
        batch.clear();
    };

    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(FLUSH_INTERVAL_MS)) {
            Ok(Msg::Record(record)) => {
                batch.push(*record);
                // Drain whatever else is already queued into this batch.
                while batch.len() < FLUSH_EVERY_LINES {
                    match rx.try_recv() {
                        Ok(Msg::Record(record)) => batch.push(*record),
                        Ok(Msg::Flush(ack)) => {
                            commit(&mut conn, &mut batch, &counters);
                            let _ = ack.send(());
                        }
                        Err(_) => break,
                    }
                }
                commit(&mut conn, &mut batch, &counters);
            }
            Ok(Msg::Flush(ack)) => {
                commit(&mut conn, &mut batch, &counters);
                let _ = ack.send(());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let today = day_key(now_ms());
                if today != last_prune_day {
                    last_prune_day = today;
                    if let Some(c) = conn.as_ref() {
                        if let Ok(n) =
                            prune_db(c, retention_days.load(Ordering::Relaxed))
                        {
                            counters.pruned.fetch_add(n, Ordering::Relaxed);
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                commit(&mut conn, &mut batch, &counters);
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Imported usage history (TypeScript gateway migration)
// ---------------------------------------------------------------------------

/// Existing history row count plus how many of `source_keys` are already
/// present, for an import preview. Read-only: a dry run must not create
/// or migrate `history.db`. A missing database/table/column reads as
/// zero — the apply path creates what it needs.
pub fn history_import_preview(
    data_dir: &Path,
    source_keys: &[String],
) -> Result<(usize, usize), String> {
    let path = data_dir.join(DB_FILE);
    if !path.exists() {
        return Ok((0, 0));
    }
    let conn = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("history.db could not be opened: {e}"))?;
    let has_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='history'",
            [],
            |_| Ok(true),
        )
        .optional()
        .map_err(|e| format!("history.db could not be read: {e}"))?
        .unwrap_or(false);
    if !has_table {
        return Ok((0, 0));
    }
    let existing: i64 = conn
        .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
        .map_err(|e| format!("history.db could not be read: {e}"))?;
    let has_source_key: bool = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(history)")
            .map_err(|e| format!("history.db could not be read: {e}"))?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| format!("history.db could not be read: {e}"))?;
        let mut found = false;
        for col in cols {
            if col.map_err(|e| format!("history.db could not be read: {e}"))? == "source_key" {
                found = true;
            }
        }
        found
    };
    if !has_source_key || source_keys.is_empty() {
        return Ok((existing.max(0) as usize, 0));
    }
    // One temp-table join instead of hundreds of chunked IN queries
    // (283k keys = 566 round trips before). The temp database is
    // writable even on a read-only connection.
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS import_keys (source_key TEXT PRIMARY KEY); \
         DELETE FROM import_keys;",
    )
    .map_err(|e| format!("history.db could not be read: {e}"))?;
    {
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("history.db could not be read: {e}"))?;
        {
            let mut stmt = tx
                .prepare_cached("INSERT OR IGNORE INTO import_keys VALUES (?)")
                .map_err(|e| format!("history.db could not be read: {e}"))?;
            for key in source_keys {
                stmt.execute([key])
                    .map_err(|e| format!("history.db could not be read: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("history.db could not be read: {e}"))?;
    }
    let duplicates: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM import_keys k \
             JOIN history h ON h.source_key = k.source_key",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("history.db could not be read: {e}"))?;
    Ok((existing.max(0) as usize, duplicates.max(0) as usize))
}

/// Secondary indexes + facet trigger maintained per inserted row.
/// Dropping them for a bulk import and rebuilding once at the end is
/// the difference between ~20s and ~5s at 283k rows (profiled
/// 2026-12-20): each row otherwise updates seven B-trees and an
/// upsert trigger. The two unique indexes stay: they are the dedupe
/// mechanism (`INSERT OR IGNORE` on boot/seq and source_key).
const DEFERRED_INDEXES: &[(&str, &str)] = &[
    ("history_ts", "CREATE INDEX history_ts ON history (ts_ms)"),
    (
        "history_provider_ts",
        "CREATE INDEX history_provider_ts ON history (provider, ts_ms)",
    ),
    (
        "history_combo_ts",
        "CREATE INDEX history_combo_ts ON history (combo, ts_ms)",
    ),
    (
        "history_status_ts",
        "CREATE INDEX history_status_ts ON history (status, ts_ms)",
    ),
    (
        "history_endpoint_ts",
        "CREATE INDEX history_endpoint_ts ON history (endpoint, ts_ms)",
    ),
    (
        "history_log_facets",
        "CREATE INDEX history_log_facets \
         ON history (provider, combo, endpoint, status, stream, ts_ms)",
    ),
];

/// Insert imported usage rows in one transaction. Merge keeps existing
/// rows and dedupes on `source_key`; replace deletes existing history
/// rows first (audit is untouched either way). Returns
/// `(inserted, duplicates, deleted)`. Safe against the live writer:
/// WAL + busy timeout arbitrate, same as audit inserts.
///
/// Bulk path: secondary indexes and the facet trigger are dropped
/// inside the transaction and rebuilt before commit (a crash rolls
/// the whole thing back, indexes included), rows land through one
/// prepared statement in multi-row batches, and the facet aggregate
/// is recomputed with one GROUP BY instead of 283k trigger upserts.
pub fn import_history_rows(
    data_dir: &Path,
    records: &[HistoryRecord],
    replace: bool,
) -> Result<(usize, usize, usize), String> {
    import_history_rows_progress(data_dir, records, replace, &mut |_, _| {})
}

pub fn import_history_rows_progress(
    data_dir: &Path,
    records: &[HistoryRecord],
    replace: bool,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(usize, usize, usize), String> {
    let path = data_dir.join(DB_FILE);
    let conn = open_connection(&path)
        .map_err(|e| format!("history.db could not be opened for import: {e}"))?;
    ensure_schema(&conn).map_err(|e| format!("history.db schema failed: {e}"))?;
    let _ = crate::set_file_mode_600(&path);
    // Import-sized page cache (the live writer keeps its 4MB cap; this
    // connection is short-lived) and in-memory temp b-trees for the
    // index rebuild sorts.
    let _ = conn.execute_batch(
        "PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; \
         PRAGMA mmap_size = 268435456;",
    );
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("history import transaction failed: {e}"))?;
    let deleted = if replace {
        tx.execute("DELETE FROM history", [])
            .map_err(|e| format!("history replace failed: {e}"))?
    } else {
        0
    };
    // Only defer when the batch is big enough to pay for the rebuild;
    // small imports keep the maintained-index path.
    let defer = records.len() >= 5_000;
    if defer {
        let mut ddl = String::from(
            "DROP TRIGGER IF EXISTS history_log_facets_ins; \
             DROP TRIGGER IF EXISTS history_log_facets_del;",
        );
        for (name, _) in DEFERRED_INDEXES {
            ddl.push_str(&format!(" DROP INDEX IF EXISTS {name};"));
        }
        tx.execute_batch(&ddl)
            .map_err(|e| format!("history import index deferral failed: {e}"))?;
    }
    let mut inserted = 0usize;
    {
        // Multi-row VALUES batches through one prepared statement per
        // batch size: 27 columns x 200 rows = 5400 params, well under
        // SQLite's limit, and ~1400 statements for 283k rows instead
        // of 283k prepare/execute round trips.
        const BATCH: usize = 200;
        let columns = INSERT_HISTORY
            .split("VALUES")
            .next()
            .expect("insert template has VALUES")
            .trim_end();
        let one_row = format!("({})", vec!["?"; 27].join(","));
        let mut done = 0usize;
        for chunk in records.chunks(BATCH) {
            let sql = format!(
                "{columns} VALUES {}",
                vec![one_row.as_str(); chunk.len()].join(",")
            );
            let mut stmt = tx
                .prepare_cached(&sql)
                .map_err(|e| format!("history import insert failed: {e}"))?;
            let params: Vec<rusqlite::types::Value> = chunk
                .iter()
                .flat_map(|r| {
                    [
                        rusqlite::types::Value::Integer(r.v as i64),
                        rusqlite::types::Value::Integer(i64_of(r.seq as u128)),
                        rusqlite::types::Value::Integer(i64_of(r.boot)),
                        rusqlite::types::Value::Integer(i64_of(r.ts_ms)),
                        rusqlite::types::Value::Text(r.model.clone()),
                        r.combo.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        rusqlite::types::Value::Integer(r.combo_known as i64),
                        r.routed_model.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        r.provider.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        r.account.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        r.requester.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        rusqlite::types::Value::Text(r.endpoint.clone()),
                        r.reasoning_effort.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        r.client_ip.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        rusqlite::types::Value::Integer(r.status as i64),
                        rusqlite::types::Value::Integer(i64_of(r.latency_ms as u128)),
                        rusqlite::types::Value::Integer(r.tokens_saved),
                        rusqlite::types::Value::Integer(r.compressed as i64),
                        rusqlite::types::Value::Integer(i64_of(r.prompt_tokens as u128)),
                        rusqlite::types::Value::Integer(i64_of(r.completion_tokens as u128)),
                        rusqlite::types::Value::Integer(i64_of(r.cache_read_tokens as u128)),
                        rusqlite::types::Value::Integer(i64_of(r.cache_write_tokens as u128)),
                        rusqlite::types::Value::Integer(i64_of(r.reasoning_tokens as u128)),
                        rusqlite::types::Value::Real(r.neurons),
                        rusqlite::types::Value::Integer(r.stream as i64),
                        r.selection_reason.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                        r.source_key.clone().map_or(
                            rusqlite::types::Value::Null,
                            rusqlite::types::Value::Text,
                        ),
                    ]
                })
                .collect();
            inserted += stmt
                .execute(rusqlite::params_from_iter(params.iter()))
                .map_err(|e| format!("history import insert failed: {e}"))?;
            done += chunk.len();
            progress(done, records.len());
        }
    }
    if defer {
        let mut ddl = String::new();
        for (_, create) in DEFERRED_INDEXES {
            ddl.push_str(create);
            ddl.push(';');
        }
        // Facet aggregate recomputed in one pass, then the triggers
        // that keep it exact go back on.
        ddl.push_str(
            "DELETE FROM log_facets; \
             INSERT INTO log_facets \
             SELECT coalesce(provider,''), coalesce(combo,''), endpoint, \
                    status, stream, COUNT(*) FROM history \
             GROUP BY 1,2,3,4,5; \
             CREATE TRIGGER history_log_facets_ins \
             AFTER INSERT ON history BEGIN \
                 INSERT INTO log_facets VALUES ( \
                     coalesce(NEW.provider,''), coalesce(NEW.combo,''), \
                     NEW.endpoint, NEW.status, NEW.stream, 1) \
                 ON CONFLICT(provider, combo, endpoint, status, stream) \
                 DO UPDATE SET n = n + 1; \
             END; \
             CREATE TRIGGER history_log_facets_del \
             AFTER DELETE ON history BEGIN \
                 UPDATE log_facets SET n = n - 1 \
                 WHERE provider = coalesce(OLD.provider,'') \
                   AND combo = coalesce(OLD.combo,'') \
                   AND endpoint = OLD.endpoint AND status = OLD.status \
                   AND stream = OLD.stream; \
             END;",
        );
        tx.execute_batch(&ddl)
            .map_err(|e| format!("history import index rebuild failed: {e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("history import commit failed: {e}"))?;
    Ok((inserted, records.len() - inserted, deleted))
}

// ---------------------------------------------------------------------------
// Backup snapshot / restore staging
// ---------------------------------------------------------------------------

/// Consistent snapshot of `history.db` for a full backup export, via
/// `VACUUM INTO` (safe while the writer is live; WAL readers never see a
/// torn copy). `Ok(None)` when no database exists yet (JSONL fallback or
/// fresh install). An existing-but-unreadable database is an error: a
/// full backup must not silently omit history.
pub fn snapshot_history_db(data_dir: &Path) -> Result<Option<Vec<u8>>, String> {
    let path = data_dir.join(DB_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let conn = open_connection(&path)
        .map_err(|e| format!("history.db could not be opened for backup: {e}"))?;
    let tmp = data_dir.join(format!(".history-snapshot-{}.tmp", now_ms()));
    let _ = std::fs::remove_file(&tmp);
    let result = conn
        .execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
        .map_err(|e| format!("history.db snapshot failed: {e}"))
        .and_then(|_| {
            std::fs::read(&tmp)
                .map_err(|e| format!("history.db snapshot unreadable: {e}"))
        });
    let _ = std::fs::remove_file(&tmp);
    result.map(Some)
}

/// Validate snapshot bytes from an uploaded backup without touching the
/// live database: SQLite header, readable schema, expected tables, schema
/// version this build understands. Returns `(history_rows, audit_rows)`.
pub fn validate_history_db_bytes(bytes: &[u8]) -> Result<(u64, u64), String> {
    if bytes.len() < 100 || &bytes[..16] != b"SQLite format 3\0" {
        return Err("history.db snapshot is not a SQLite database".into());
    }
    let mut conn = Connection::open_in_memory()
        .map_err(|e| format!("history.db snapshot unreadable: {e}"))?;
    conn.deserialize_read_exact(
        rusqlite::MAIN_DB,
        std::io::Cursor::new(bytes),
        bytes.len(),
        true,
    )
    .map_err(|e| format!("history.db snapshot unreadable: {e}"))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    for table in ["meta", "history", "audit"] {
        let found: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='table' AND name=?1",
                [table],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("history.db snapshot unreadable: {e}"))?;
        if found.is_none() {
            return Err(format!(
                "history.db snapshot is missing the {table} table"
            ));
        }
    }
    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("history.db snapshot unreadable: {e}"))?;
    if let Some(v) = version {
        let v: u32 = v
            .parse()
            .map_err(|_| "history.db snapshot schema_version is invalid".to_string())?;
        if v > SCHEMA_VERSION {
            return Err(format!(
                "history.db snapshot schema_version {v} is newer than this \
                 build understands ({SCHEMA_VERSION})"
            ));
        }
    }
    let count = |table: &str| -> Result<u64, String> {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|n| n.max(0) as u64)
        .map_err(|e| format!("history.db snapshot unreadable: {e}"))
    };
    Ok((count("history")?, count("audit")?))
}

/// Stage snapshot bytes for the next boot. The live database is never
/// replaced under the running writer; `apply_pending_restore` swaps the
/// file in before anything opens it.
pub fn stage_pending_restore(data_dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = data_dir.join(format!(".{PENDING_RESTORE_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    let _ = crate::set_file_mode_600(&tmp);
    std::fs::rename(&tmp, data_dir.join(PENDING_RESTORE_FILE))
}

fn apply_pending_restore(dir: &Path) {
    let pending = dir.join(PENDING_RESTORE_FILE);
    if !pending.exists() {
        return;
    }
    let valid = std::fs::read(&pending)
        .map_err(|e| e.to_string())
        .and_then(|bytes| validate_history_db_bytes(&bytes).map(|_| ()));
    if let Err(e) = valid {
        let rejected = dir.join(format!(
            "history.db.restore-rejected-{}",
            now_ms()
        ));
        tracing::warn!(
            error = %e,
            rejected = %rejected.display(),
            "staged history.db restore is invalid; keeping live database"
        );
        let _ = std::fs::rename(&pending, &rejected);
        return;
    }
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("{DB_FILE}{suffix}")));
    }
    match std::fs::rename(&pending, dir.join(DB_FILE)) {
        Ok(()) => {
            let _ = crate::set_file_mode_600(&dir.join(DB_FILE));
            tracing::info!("staged history.db restore applied");
        }
        Err(e) => tracing::warn!(
            error = %e,
            "staged history.db restore could not be applied; keeping live database"
        ),
    }
}

// ---------------------------------------------------------------------------
// Legacy JSONL (fallback writer + reads when SQLite is unavailable)
// ---------------------------------------------------------------------------

/// Fallback writer thread: the pre-SQLite daily append. Same channel,
/// same drop-on-full semantics, flush every 64 lines or 250 ms.
fn run_jsonl_writer(
    rx: std::sync::mpsc::Receiver<Msg>,
    dir: PathBuf,
    retention_days: Arc<AtomicU64>,
    counters: Arc<Counters>,
) {
    let mut current: Option<(String, std::fs::File)> = None;
    let mut pending_lines: u64 = 0;

    let flush = |current: &mut Option<(String, std::fs::File)>,
                 pending: &mut u64| {
        if let Some((_, f)) = current.as_mut() {
            let _ = f.flush();
        }
        *pending = 0;
    };

    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(FLUSH_INTERVAL_MS)) {
            Ok(Msg::Record(record)) => {
                let day = day_key(now_ms());
                let needs_open = match current.as_ref() {
                    Some((d, _)) => d != &day,
                    None => true,
                };
                if needs_open {
                    flush(&mut current, &mut pending_lines);
                    current = None;
                    if let Ok(n) = prune(&dir, retention_days.load(Ordering::Relaxed)) {
                        counters.pruned.fetch_add(n, Ordering::Relaxed);
                    }
                    match open_day_file(&dir, &day) {
                        Ok(f) => current = Some((day, f)),
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "request history: cannot open day file; dropping record"
                            );
                            counters.dropped.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                let line = match serde_json::to_string(&*record) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(error = %e, "request history: record not serialisable");
                        counters.dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                };
                if let Some((_, f)) = current.as_mut() {
                    if writeln!(f, "{line}").is_err() {
                        counters.dropped.fetch_add(1, Ordering::Relaxed);
                        current = None;
                        continue;
                    }
                    counters.written.fetch_add(1, Ordering::Relaxed);
                    pending_lines += 1;
                }
                if pending_lines >= FLUSH_EVERY_LINES as u64 {
                    flush(&mut current, &mut pending_lines);
                }
            }
            Ok(Msg::Flush(ack)) => {
                flush(&mut current, &mut pending_lines);
                let _ = ack.send(());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if pending_lines > 0 {
                    flush(&mut current, &mut pending_lines);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                flush(&mut current, &mut pending_lines);
                return;
            }
        }
    }
}

fn open_day_file(dir: &Path, day: &str) -> std::io::Result<std::fs::File> {
    let path = dir.join(format!("{day}.jsonl"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    // History carries requester names and client IPs; operator-only.
    let _ = crate::set_file_mode_600(&path);
    Ok(file)
}

/// Synchronous legacy audit append (fallback/disabled modes).
fn append_audit_jsonl(dir: &Path, entry: &AuditEntry) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let file = dir.join(format!("{}.jsonl", day_key(entry.ts_ms)));
    if let Ok(line) = serde_json::to_string(entry) {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
        {
            let _ = crate::set_file_mode_600(&file);
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Newest `limit` audit entries from legacy day files, newest first.
/// Prunes files past the audit window first, as the old boot load did.
fn load_audit_jsonl(dir: &Path, limit: usize) -> Vec<AuditEntry> {
    let _ = prune(dir, AUDIT_RETENTION_DAYS);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut out: std::collections::VecDeque<AuditEntry> =
        std::collections::VecDeque::new();
    for file in files {
        if let Ok(text) = std::fs::read_to_string(&file) {
            for line in text.lines() {
                if let Ok(entry) = serde_json::from_str::<AuditEntry>(line) {
                    out.push_back(entry);
                    while out.len() > limit {
                        out.pop_front();
                    }
                }
            }
        }
    }
    out.into_iter().rev().collect()
}

/// Delete `*.jsonl` files whose day key is older than `retention_days`.
/// Works on the filename's date rather than mtime so a restored or copied
/// file expires on its real age.
pub fn prune(dir: &Path, retention_days: u64) -> std::io::Result<u64> {
    let today = day_key(now_ms());
    let Some(today_days) = parse_day_key(&today) else {
        return Ok(0);
    };
    let mut removed = 0u64;
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Some(file_days) = parse_day_key(stem) else {
            continue;
        };
        // Keep the retention window inclusive of today.
        if today_days.saturating_sub(file_days) >= retention_days as i64 {
            if std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Read every record from legacy day files inside `days` of today, oldest
/// first. Unparsable lines are skipped: a truncated tail from a crash
/// must not make the whole history unreadable.
pub fn read_recent(dir: &Path, days: u64) -> Vec<HistoryRecord> {
    let today = day_key(now_ms());
    let Some(today_days) = parse_day_key(&today) else {
        return Vec::new();
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Some(file_days) = parse_day_key(stem) else {
            continue;
        };
        if today_days.saturating_sub(file_days) >= days as i64 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<HistoryRecord>(line) {
                out.push(rec);
            }
        }
    }
    out.sort_by_key(|r| r.ts_ms);
    out
}

// ---------------------------------------------------------------------------
// date helpers (the crate has no date dependency)
// ---------------------------------------------------------------------------

/// `days since epoch` -> `(year, month, day)`. Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The `YYYY-MM-DD` key for an epoch-millisecond stamp (UTC).
pub fn day_key(ts_ms: u128) -> String {
    let secs = (ts_ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parse `YYYY-MM-DD` back to days-since-epoch for retention arithmetic.
fn parse_day_key(key: &str) -> Option<i64> {
    let mut parts = key.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// Inverse of [`civil_from_days`].
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// RFC-3339 UTC, e.g. `2026-12-08T14:52:35.471Z`. Hand-rolled: no date
/// crate in the tree.
pub fn rfc3339_utc(ts_ms: u128) -> String {
    let secs = (ts_ms / 1000) as i64;
    let ms = (ts_ms % 1000) as u32;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(ts_ms: u128, status: u16, prompt: u64, completion: u64) -> RequestLogEntry {
        RequestLogEntry {
            id: String::new(),
            ts_ms,
            model: "combo-x".into(),
            combo: Some("combo-x".into()),
            combo_known: true,
            routed_model: Some("prov/deep".into()),
            provider: Some("prov".into()),
            account: Some("acc".into()),
            requester: Some("key-1".into()),
            api_key_id: None,
            endpoint: "/v1/chat/completions".into(),
            reasoning_effort: Some("high".into()),
            client_ip: Some("10.0.0.1".into()),
            status,
            latency_ms: 12,
            tokens_saved: 5,
            compressed: true,
            prompt_tokens: prompt,
            completion_tokens: completion,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            neurons: 0.0,
            stream: false,
            selection_reason: None,
        }
    }

    fn audit_entry(ts_ms: u128, action: &str, ok: bool) -> AuditEntry {
        AuditEntry {
            ts_ms,
            action: action.into(),
            detail: format!("detail for {action}"),
            ok,
        }
    }

    fn write_jsonl(dir: &Path, kind: &str, day: &str, lines: &[String]) {
        let sub = dir.join(kind);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join(format!("{day}.jsonl")),
            lines.join("\n") + "\n",
        )
        .unwrap();
    }

    #[test]
    fn record_round_trips_through_json() {
        let r = HistoryRecord::from_entry(&entry(1_765_000_000_000, 200, 10, 20), 7, 42);
        let json = serde_json::to_string(&r).unwrap();
        let back: HistoryRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.v, SCHEMA_VERSION);
        assert_eq!(back.seq, 7);
        assert_eq!(back.boot, 42);
        assert_eq!(back.total_tokens(), 30);
        assert!(back.is_ok());
        assert_eq!(back.requester.as_deref(), Some("key-1"));
    }

    #[test]
    fn entry_to_entry_round_trip() {
        let original = entry(1_765_000_000_000, 200, 10, 20);
        let back = HistoryRecord::from_entry(&original, 7, 42).to_entry();
        assert_eq!(back.ts_ms, original.ts_ms);
        assert_eq!(back.model, original.model);
        assert_eq!(back.combo, original.combo);
        assert_eq!(back.routed_model, original.routed_model);
        assert_eq!(back.provider, original.provider);
        assert_eq!(back.requester, original.requester);
        assert_eq!(back.status, original.status);
        assert_eq!(back.prompt_tokens, original.prompt_tokens);
        assert_eq!(back.completion_tokens, original.completion_tokens);
    }

    #[test]
    fn day_key_and_rfc3339_agree() {
        let ts = 1_796_741_555_471u128; // 2026-12-08T14:52:35.471Z
        assert_eq!(day_key(ts), "2026-12-08");
        assert_eq!(rfc3339_utc(ts), "2026-12-08T14:52:35.471Z");
        for key in ["1970-01-01", "2024-02-29", "2026-12-08"] {
            let days = parse_day_key(key).expect("valid");
            let (y, m, d) = civil_from_days(days);
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), key);
        }
        assert!(parse_day_key("nope").is_none());
        assert!(parse_day_key("2026-13-01").is_none());
    }

    #[test]
    fn writer_persists_to_sqlite_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Sqlite);
        for i in 0..100u128 {
            w.record(&entry(now_ms(), 200, i as u64, 1));
        }
        w.flush();
        let recs = w.recent(2);
        assert_eq!(recs.len(), 100);
        assert_eq!(w.stats().dropped, 0);
        assert_eq!(w.stats().written, 100);
        assert_eq!(w.stats().backend, "sqlite");
        assert!(recs.windows(2).all(|w| w[0].seq < w[1].seq));
        // Normalised columns, no JSON blob: fields survive verbatim.
        assert_eq!(recs[42].prompt_tokens, 42);
        assert_eq!(recs[42].provider.as_deref(), Some("prov"));
        assert_eq!(recs[42].ts_iso, rfc3339_utc(recs[42].ts_ms));
        assert!(dir.path().join(DB_FILE).exists());
        assert!(!dir.path().join("history").exists());
    }

    #[test]
    fn pragmas_match_the_spike() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let store = w.store.as_ref().unwrap();
        let conn = store.conn.lock().unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_lowercase(), "wal");
        let synchronous: i64 = conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(synchronous, 1, "NORMAL");
        let cache: i64 = conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cache, -4000, "4 MB page cache cap");
    }

    #[test]
    fn jsonl_migration_imports_counts_and_keeps_backup() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let today = day_key(now);
        let history_lines: Vec<String> = (0..5u64)
            .map(|i| {
                serde_json::to_string(&HistoryRecord::from_entry(
                    &entry(now - i as u128 * 1000, 200, i, 1),
                    i,
                    99,
                ))
                .unwrap()
            })
            .collect();
        write_jsonl(dir.path(), "history", &today, &history_lines);
        // A crash-truncated tail line is skipped, not fatal.
        let audit_lines = vec![
            serde_json::to_string(&audit_entry(now, "auth.login", true)).unwrap(),
            serde_json::to_string(&audit_entry(now, "combo.upsert", false)).unwrap(),
            "{\"ts_ms\":1,\"act".to_string(),
        ];
        write_jsonl(dir.path(), "audit", &today, &audit_lines);

        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Sqlite);
        assert_eq!(w.recent(2).len(), 5);
        let audit = w.audit_recent(10);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0].action, "combo.upsert");
        // Originals kept under the backup names, live dirs gone.
        assert!(dir.path().join("history-jsonl-backup").is_dir());
        assert!(dir.path().join("audit-jsonl-backup").is_dir());
        assert!(!dir.path().join("history").exists());
        assert!(!dir.path().join("audit").exists());
        drop(w);

        // Second boot imports nothing twice.
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.recent(2).len(), 5);
        assert_eq!(w.audit_recent(10).len(), 2);
    }

    #[test]
    fn reappearing_jsonl_after_fallback_imports_only_new_tail() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let today = day_key(now);
        let first = vec![
            serde_json::to_string(&audit_entry(now, "auth.login", true)).unwrap(),
        ];
        write_jsonl(dir.path(), "audit", &today, &first);
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.audit_recent(10).len(), 1);
        drop(w);
        // Simulate a fallback period: the same day file reappears with the
        // imported line plus one appended during the fallback.
        let mut both = first.clone();
        both.push(
            serde_json::to_string(&audit_entry(now + 1, "key.create", true))
                .unwrap(),
        );
        write_jsonl(dir.path(), "audit", &today, &both);
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let audit = w.audit_recent(10);
        assert_eq!(audit.len(), 2, "tail imported, head not duplicated");
        assert_eq!(audit[0].action, "key.create");
    }

    /// Pedro-scale gate, run explicitly:
    /// `cargo test --lib logs_page_perf -- --ignored --nocapture`
    #[test]
    #[ignore = "perf gate: seeds 283k imported rows"]
    fn logs_page_perf_at_imported_scale() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let records: Vec<HistoryRecord> = (0..283_166u64)
            .map(|i| {
                let mut e = entry(
                    now - (283_166 - i) as u128 * 1000,
                    if i % 17 == 0 { 429 } else { 200 },
                    100,
                    50,
                );
                e.provider = Some(format!("provider-{}", i % 120));
                e.account = Some(format!("acct-{}", i % 174));
                e.combo = Some(format!("combo-{}", i % 35));
                let mut record = HistoryRecord::from_entry(&e, i, 7);
                record.source_key = Some(format!("ts-import:perf-{i}"));
                record
            })
            .collect();
        for chunk in records.chunks(50_000) {
            import_history_rows(dir.path(), chunk, false).unwrap();
        }
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        for (label, filter) in [
            ("unfiltered", LogFilter::default()),
            ("provider", LogFilter { providers: vec!["provider-7".into()], ..Default::default() }),
            ("errors", LogFilter { errors_only: true, ..Default::default() }),
            ("q", LogFilter { q: Some("provider-7".into()), ..Default::default() }),
        ] {
            let started = std::time::Instant::now();
            let page = w.logs_page(&filter, None, 100).expect("sqlite logs page");
            let elapsed = started.elapsed();
            println!("logs_page {label}: total={} rows={} in {elapsed:?}", page.total, page.rows.len());
            assert_eq!(page.rows.len(), 100);
            assert!(elapsed < std::time::Duration::from_millis(500), "{label} took {elapsed:?}");
        }
    }

    #[test]
    fn corrupt_database_falls_back_to_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DB_FILE), b"not a database at all").unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Jsonl);
        assert_eq!(w.stats().backend, "jsonl");
        w.record(&entry(now_ms(), 200, 3, 4));
        w.flush();
        let recs = w.recent(2);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].prompt_tokens, 3);
        // Audit still persists (legacy append) in fallback mode.
        w.record_audit(&audit_entry(now_ms(), "auth.login", true));
        assert_eq!(w.audit_recent(10).len(), 1);
    }

    #[test]
    fn audit_inserts_are_synchronous_and_pageable() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        for i in 0..6u128 {
            w.record_audit(&audit_entry(
                now + i,
                if i % 2 == 0 { "auth.login" } else { "combo.upsert" },
                i % 3 != 0,
            ));
        }
        // No flush/sleep: audit commits before record_audit returns.
        assert_eq!(w.audit_recent(10).len(), 6);
        let (page, total) = w
            .audit_page(&["auth.login"], None, None, 0, 2)
            .expect("sqlite page");
        assert_eq!(total, 3);
        assert_eq!(page.len(), 2);
        let (page, total) = w
            .audit_page(&[], Some(false), None, 0, 10)
            .expect("sqlite page");
        assert_eq!(total, 2);
        assert!(page.iter().all(|e| !e.ok));
        let (_, total) = w
            .audit_page(&[], None, Some("COMBO"), 0, 10)
            .expect("sqlite page");
        assert_eq!(total, 3, "text match is case-insensitive");
        // Facets exclude their own dimension.
        let facets = w
            .audit_facets(&["auth.login"], None, None)
            .expect("sqlite facets");
        let mut action = facets.action.clone();
        action.sort();
        assert_eq!(
            action,
            vec![("auth.login".to_string(), 3), ("combo.upsert".to_string(), 3)],
            "action facet ignores the action filter"
        );
        // ok facet respects it: auth.login rows are i=0,2,4 -> ok,ok,ok
        // (i % 3 != 0 fails only at i=0)... i=0 ok=false, i=2,4 ok=true.
        let mut ok = facets.ok.clone();
        ok.sort();
        assert_eq!(ok, vec![("false".to_string(), 1), ("true".to_string(), 2)]);
        // Export-all is not page-capped.
        let exported = w.audit_export(&[], None, None).expect("sqlite export");
        assert_eq!(exported.len(), 6);
        let exported = w
            .audit_export(&["combo.upsert"], Some(true), None)
            .expect("sqlite export");
        assert_eq!(exported.len(), 2);
    }

    #[test]
    fn logs_page_facets_exclude_their_own_dimension() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        for (i, (provider, status)) in [
            ("alpha", 200),
            ("alpha", 200),
            ("beta", 200),
            ("beta", 500),
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = entry(now + i as u128, status, 1, 1);
            e.provider = Some(provider.into());
            w.record(&e);
        }
        w.flush();
        let page = w
            .logs_page(
                &LogFilter { providers: vec!["alpha".into()], ..Default::default() },
                None,
                10,
            )
            .expect("sqlite logs page");
        assert_eq!(page.total, 2);
        let provider_facet = &page
            .facets
            .iter()
            .find(|(dim, _)| *dim == "provider")
            .unwrap()
            .1;
        let mut counts = provider_facet.clone();
        counts.sort();
        assert_eq!(
            counts,
            vec![("alpha".to_string(), 2), ("beta".to_string(), 2)],
            "provider facet ignores the provider filter"
        );
        let class_facet = &page
            .facets
            .iter()
            .find(|(dim, _)| *dim == "status_class")
            .unwrap()
            .1;
        assert_eq!(class_facet, &vec![("2xx".to_string(), 2)]);
        // Row ids are stable and unique.
        let ids: std::collections::HashSet<String> =
            page.rows.iter().map(|r| r.row_id()).collect();
        assert_eq!(ids.len(), page.rows.len());
        assert!(page.rows.iter().all(|r| r.to_entry().id == r.row_id()));
    }

    #[test]
    fn filtered_query_pushes_predicates_and_reports_total() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        for i in 0..10u128 {
            let mut e = entry(now + i, if i % 4 == 0 { 500 } else { 200 }, 1, 1);
            if i % 2 == 0 {
                e.provider = Some("other".into());
            }
            w.record(&e);
        }
        w.flush();
        let (rows, total) = w.query(2, Some("prov"), None, None, false, 100);
        assert_eq!(total, 5);
        assert_eq!(rows.len(), 5);
        assert!(rows.windows(2).all(|r| r[0].ts_ms >= r[1].ts_ms));
        let (rows, total) = w.query(2, None, None, Some("combo"), true, 2);
        assert_eq!(total, 3, "errors only, pre-cap total");
        assert_eq!(rows.len(), 2);
        let (_, total) = w.query(2, None, Some("nope"), None, false, 100);
        assert_eq!(total, 0);
    }

    #[test]
    fn retention_deletes_old_rows_and_keeps_window() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        let day = 86_400_000u128;
        w.record(&entry(now - 10 * day, 200, 1, 1));
        w.record(&entry(now - day, 200, 2, 1));
        w.record(&entry(now, 200, 3, 1));
        w.record_audit(&audit_entry(now - 40 * day, "old.action", true));
        w.record_audit(&audit_entry(now, "new.action", true));
        w.flush();
        assert_eq!(w.recent(365).len(), 3);
        let pruned = w.set_retention_days(5);
        assert!(pruned >= 2, "old history + old audit rows pruned: {pruned}");
        let recs = w.recent(365);
        assert_eq!(recs.len(), 2);
        assert!(recs.iter().all(|r| r.prompt_tokens >= 2));
        assert_eq!(w.audit_recent(10).len(), 1);
    }

    #[test]
    fn snapshot_and_pending_restore_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 7, 8));
        w.record_audit(&audit_entry(now_ms(), "auth.login", true));
        w.flush();
        let snapshot = snapshot_history_db(dir.path())
            .unwrap()
            .expect("snapshot of live db");
        assert_eq!(validate_history_db_bytes(&snapshot).unwrap(), (1, 1));
        drop(w);

        // Restore into a fresh data dir: staged, applied pre-open at boot.
        let dir2 = tempfile::tempdir().unwrap();
        stage_pending_restore(dir2.path(), &snapshot).unwrap();
        let w2 = HistoryWriter::start(dir2.path().to_path_buf(), 30);
        assert_eq!(w2.backend(), Backend::Sqlite);
        assert_eq!(w2.recent(2).len(), 1);
        assert_eq!(w2.recent(2)[0].prompt_tokens, 7);
        assert_eq!(w2.audit_recent(10).len(), 1);
        assert!(!dir2.path().join(PENDING_RESTORE_FILE).exists());
    }

    #[test]
    fn invalid_pending_restore_is_rejected_not_applied() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PENDING_RESTORE_FILE), b"garbage").unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Sqlite);
        assert!(w.recent(2).is_empty());
        assert!(!dir.path().join(PENDING_RESTORE_FILE).exists());
        let rejected = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("history.db.restore-rejected-"))
            });
        assert!(rejected);
    }

    #[test]
    fn prune_removes_only_files_past_retention() {
        let dir = tempfile::tempdir().unwrap();
        let today = now_ms();
        let old = today.saturating_sub(10 * 86_400_000);
        let young = today.saturating_sub(86_400_000);
        std::fs::write(dir.path().join(format!("{}.jsonl", day_key(old))), "{}\n").unwrap();
        std::fs::write(dir.path().join(format!("{}.jsonl", day_key(young))), "{}\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "keep me\n").unwrap();
        assert_eq!(prune(dir.path(), 5).unwrap(), 1);
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn truncated_last_line_is_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let good = serde_json::to_string(&HistoryRecord::from_entry(
            &entry(now_ms(), 200, 1, 1),
            1,
            1,
        ))
        .unwrap();
        std::fs::write(
            dir.path().join(format!("{}.jsonl", day_key(now_ms()))),
            format!("{good}\n{{\"v\":1,\"seq\":2,\"tru"),
        )
        .unwrap();
        assert_eq!(read_recent(dir.path(), 2).len(), 1);
    }

    #[test]
    fn compression_cache_stats_cover_old_imported_rows() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 3650);
        // Old row, as a TS import lands it: outside any 1-day sample and
        // absent from the in-memory ring after a restart.
        let mut old = entry(now_ms() - 90 * 86_400_000, 200, 1000, 10);
        old.cache_read_tokens = 800;
        old.cache_write_tokens = 50;
        w.record(&old);
        let mut plain = entry(now_ms(), 200, 100, 10);
        plain.compressed = false;
        plain.tokens_saved = 0;
        w.record(&plain);
        w.flush();
        let stats = w.compression_cache_stats();
        assert_eq!(stats.total_requests, 2);
        assert_eq!(stats.compressed_requests, 1);
        assert_eq!(stats.tokens_saved, 5);
        assert_eq!(stats.prompt_tokens, 1100);
        assert_eq!(stats.cache_read_tokens, 800);
        assert_eq!(stats.cache_write_tokens, 50);
        assert_eq!(stats.cache_read_requests, 1);
        assert_eq!(stats.by_model, vec![("prov/deep".to_string(), 1, 5)]);
    }

    #[test]
    fn disabled_writer_counts_drops_and_reads_legacy_files() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::disabled(dir.path());
        w.record(&entry(now_ms(), 200, 1, 1));
        assert_eq!(w.stats().dropped, 1);
        assert_eq!(w.stats().backend, "disabled");
        assert!(w.recent(2).is_empty());
        assert!(w.audit_page(&[], None, None, 0, 10).is_none());
    }
}
