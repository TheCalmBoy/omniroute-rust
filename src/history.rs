//! Durable request history + management audit log, in SQLite.
//!
//! The request log in [`crate::state`] is a 500-entry ring buffer: fast, and
//! what the "recent requests" view reads, but it forgets everything older
//! than 500 requests and all of it on restart. This module is the durable
//! copy behind it.
//!
//! Storage
//! -------
//! `<data_dir>/history.db` (WAL, `synchronous=NORMAL`, 1 MB writer page cache),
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

/// Audit rows keep at least this window; a longer operator
/// log-retention knob extends audit too (the record that matters
/// more must not be kept less than request history).
pub const AUDIT_RETENTION_DAYS: u64 = DEFAULT_RETENTION_DAYS;

/// Hard ceiling for any retention window. Settings clamp to 365;
/// the env override may ask for more, but unbounded values overflow
/// the cutoff arithmetic (`days * 86_400_000`).
pub const MAX_RETENTION_DAYS: u64 = 3650;

pub fn clamp_retention_days(days: u64) -> u64 {
    days.clamp(1, MAX_RETENTION_DAYS)
}

/// Size backstop for `history.db`, independent of the time window:
/// retention alone bounds age, not bytes (a sustained 11 rps soak
/// wrote ~0.93 KB/request, ~0.9 GB/day, all inside a 30-day window).
/// Default 4 GiB is a runaway guard, not a quota: imported history
/// is exempt from size pruning (same as retention), so an operator
/// who imported a large archive is never silently trimmed to fit.
/// Override with `OMNIROUTE_HISTORY_MAX_MB` (0 = unlimited); the
/// effective cap and current size are reported in [`HistoryStats`].
pub const DEFAULT_HISTORY_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Parse `OMNIROUTE_HISTORY_MAX_MB`. An invalid value must never fall
/// back silently: a typo'd cap indistinguishable from a working one
/// only surfaces when the disk fills (batch-2 G4 F7). Empty = unset.
/// The warning fires once per process via [`history_max_bytes`]'s
/// cache; this pure form is what tests exercise.
fn parse_history_max_mb(raw: Option<&str>) -> u64 {
    let Some(v) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_HISTORY_MAX_BYTES;
    };
    match v.parse::<u64>() {
        Ok(0) => u64::MAX,
        Ok(mb) => {
            let bytes = mb.saturating_mul(1024 * 1024);
            if bytes == u64::MAX {
                tracing::warn!(
                    value = v,
                    "OMNIROUTE_HISTORY_MAX_MB overflows u64 bytes; treating as unlimited"
                );
            }
            bytes
        }
        Err(_) => {
            tracing::warn!(
                value = v,
                default_mb = DEFAULT_HISTORY_MAX_BYTES / (1024 * 1024),
                "invalid OMNIROUTE_HISTORY_MAX_MB; using default cap"
            );
            DEFAULT_HISTORY_MAX_BYTES
        }
    }
}

pub fn history_max_bytes() -> u64 {
    // Parsed once: called per writer commit and per stats read, and
    // the invalid-value warning must not repeat per call. Env is a
    // boot-time knob; a changed value applies on restart.
    static MAX_BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MAX_BYTES.get_or_init(|| {
        parse_history_max_mb(std::env::var("OMNIROUTE_HISTORY_MAX_MB").ok().as_deref())
    })
}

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
    /// See `RequestLogEntry::is_fallback`; `None` on rows that predate
    /// the field or were imported (unknown, not `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fallback: Option<bool>,
    /// Dedupe identity for rows imported from another gateway
    /// (`ts-import:<sha256>`); `None` for native rows. Unique when set,
    /// so re-importing the same backup inserts nothing twice, and
    /// retention pruning exempts imported rows (explicitly restored
    /// history must not vanish at the next boot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
    /// Inbound correlation id; see `RequestLogEntry::request_id`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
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
            is_fallback: entry.is_fallback,
            source_key: None,
            request_id: entry.request_id.clone(),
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
            is_fallback: self.is_fallback,
            request_id: self.request_id.clone(),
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
    /// Effective audit retention: `max(AUDIT_RETENTION_DAYS,
    /// retention_days)` — the floor is stated, not hidden.
    pub audit_retention_days: u64,
    /// Retention keeps this many UTC calendar days including today
    /// (start-of-day cutoff), so the oldest kept row is between
    /// `retention_days - 1` and `retention_days` old.
    pub retention_semantics: &'static str,
    /// Current `history.db` size on disk (0 in JSONL/disabled mode).
    pub db_bytes: u64,
    /// Effective size cap for `history.db` (see
    /// [`DEFAULT_HISTORY_MAX_BYTES`]); `u64::MAX` = unlimited.
    pub max_bytes: u64,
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
    /// Exact routed-or-asked model values (the `model` facet's own
    /// filter; `model` below stays the substring search).
    pub models_exact: Vec<String>,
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
            && self.models_exact.is_empty()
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

/// Keyset position in the newest-first logs order `(ts_ms, row_id)`,
/// both descending: the next page is the rows strictly after this
/// pair, so page cost is independent of depth (no `offset + limit`
/// candidate fetch). Opaque on the wire: `v1.<ts_ms>.<hex(row_id)>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCursor {
    pub ts_ms: u128,
    pub id: String,
}

impl LogCursor {
    pub fn encode(&self) -> String {
        let hex: String = self.id.bytes().map(|b| format!("{b:02x}")).collect();
        format!("v1.{}.{hex}", self.ts_ms)
    }

    pub fn decode(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(3, '.');
        if parts.next()? != "v1" {
            return None;
        }
        let ts_ms: u128 = parts.next()?.parse().ok()?;
        let hex = parts.next()?;
        if hex.len() % 2 != 0 {
            return None;
        }
        let bytes: Option<Vec<u8>> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
            .collect();
        Some(Self { ts_ms, id: String::from_utf8(bytes?).ok()? })
    }

    /// Is `(ts_ms, id)` strictly after this cursor in newest-first
    /// order (older, or same millisecond with a smaller row id)?
    pub fn is_after(&self, ts_ms: u128, id: &str) -> bool {
        ts_ms < self.ts_ms || (ts_ms == self.ts_ms && id < self.id.as_str())
    }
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

/// Bounded logs-page cache state: fresh entries plus the keys a
/// leader thread is currently scanning (singleflight markers).
#[derive(Default)]
struct LogsCache {
    entries: std::collections::HashMap<String, (std::time::Instant, Arc<LogPage>)>,
    inflight: std::collections::HashSet<String>,
}

/// Entries kept in [`LogsCache`]; a dashboard cycling filters/pages
/// stays resident, a scan of distinct keys evicts oldest-first.
const LOGS_CACHE_MAX: usize = 4;
const LOGS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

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
    /// 5s multi-entry logs-page cache with per-key singleflight:
    /// live-tail polls and concurrent dashboard loads repeat the same
    /// facet scan over up to 400k rows; the ring half stays live,
    /// durable history changes at writer-flush cadence. The lock is
    /// only held for lookup/insert -- never across a scan -- so one
    /// slow filtered query cannot queue unrelated polls behind it;
    /// same-key waiters sleep on the condvar instead.
    logs_cache: Arc<(Mutex<LogsCache>, std::sync::Condvar)>,
}

impl HistoryWriter {
    /// A writer that persists no request history. Used by
    /// `AppState::for_tests` and when nothing could be started. Audit
    /// entries still append to the legacy JSONL (see
    /// [`HistoryWriter::record_audit`]) and reads fall back to any JSONL
    /// day files present, matching the pre-SQLite behaviour tests rely on.
    pub fn disabled(dir: &Path) -> Self {
        Self::disabled_with_retention(dir, DEFAULT_RETENTION_DAYS)
    }

    /// Disabled writer that still reports the operator's retention
    /// window: audit JSONL reads (the fallback this mode serves) must
    /// honour a longer operator window, and stats must not claim the
    /// default when the operator configured something else.
    fn disabled_with_retention(dir: &Path, retention_days: u64) -> Self {
        Self {
            tx: None,
            counters: Arc::new(Counters::default()),
            retention_days: Arc::new(AtomicU64::new(clamp_retention_days(retention_days))),
            dir: dir.to_path_buf(),
            boot_ms: now_ms(),
            seq: Arc::new(AtomicU64::new(0)),
            backend: Backend::Disabled,
            store: None,
            logs_cache: Arc::new((Mutex::new(LogsCache::default()), std::sync::Condvar::new())),
        }
    }

    /// Open/migrate the database and start the writer thread, falling
    /// back to daily JSONL if SQLite is unavailable for any reason.
    /// Returns a disabled writer rather than failing: losing history is a
    /// degraded feature, not a reason to refuse to start a gateway.
    /// Read-only open (MCP stdio): never applies a pending restore,
    /// deletes WAL sidecars, migrates, prunes, or creates anything.
    /// Existing DB opens read-only; absent DB reads as disabled/JSONL.
    pub fn start_read_only(dir: PathBuf, retention_days: u64) -> Self {
        let path = dir.join(DB_FILE);
        if path.exists() {
            if let Ok(conn) = Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) {
                let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
                let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -1024;");
                return Self {
                    tx: None,
                    counters: Arc::new(Counters::default()),
                    retention_days: Arc::new(AtomicU64::new(clamp_retention_days(retention_days))),
                    dir: dir.clone(),
                    boot_ms: now_ms(),
                    seq: Arc::new(AtomicU64::new(0)),
                    backend: Backend::Sqlite,
                    store: Some(Arc::new(Store {
                        conn: Mutex::new(conn),
                        path,
                        readers: Mutex::new(Vec::new()),
                    })),
                    logs_cache: Arc::new((
                        Mutex::new(LogsCache::default()),
                        std::sync::Condvar::new(),
                    )),
                };
            }
        }
        Self::disabled_with_retention(&dir, retention_days)
    }

    pub fn start(dir: PathBuf, retention_days: u64) -> Self {
        let retention_days = clamp_retention_days(retention_days);
        let counters = Arc::new(Counters::default());
        let retention = Arc::new(AtomicU64::new(retention_days));

        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(
                path = %dir.display(),
                error = %e,
                "request history disabled: cannot create data directory"
            );
            return Self::disabled_with_retention(&dir, retention_days);
        }

        apply_pending_restore(&dir);

        // A history.db that is not a SQLite file at all (truncated
        // copy, wrong file restored) can never open; leaving it in
        // place meant JSONL fallback on every boot forever.
        // Quarantine it (bytes preserved) and start a fresh database.
        // A valid-header database that fails for another reason
        // (locked, newer schema, corrupt pages) is NOT moved: those
        // may be recoverable or belong to a newer build.
        if !crate::read_only_mode() {
            quarantine_non_sqlite_history_db(&dir);
        }

        let first_attempt = start_sqlite(&dir, retention_days, &counters);
        let first_attempt = match first_attempt {
            Err(e)
                if !crate::read_only_mode()
                    && history_db_is_unrecoverable(&dir, &e.to_string())
                    && quarantine_history_db(&dir, &e.to_string()) =>
            {
                start_sqlite(&dir, retention_days, &counters)
            }
            other => other,
        };
        match first_attempt {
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
                            logs_cache: Arc::new((Mutex::new(LogsCache::default()), std::sync::Condvar::new())),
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
            return Self::disabled_with_retention(&dir, retention.load(Ordering::Relaxed));
        }
        match prune(
            &history_dir,
            retention.load(Ordering::Relaxed),
            !crate::read_only_mode(),
        ) {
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
            return Self::disabled_with_retention(&dir, retention.load(Ordering::Relaxed));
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
            logs_cache: Arc::new((Mutex::new(LogsCache::default()), std::sync::Condvar::new())),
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
        // Future-dated rows are immortal under retention (cutoff is
        // in the past); clamp a clock-skewed stamp to now + 5min
        // slack so the row ages out normally (GAP6 G9).
        let ceiling = now_ms() + 300_000;
        if entry.ts_ms > ceiling {
            entry.ts_ms = ceiling;
        }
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
        if crate::read_only_mode() {
            return;
        }
        let clamped;
        let entry = if entry.ts_ms > now_ms() + 300_000 {
            clamped = AuditEntry { ts_ms: now_ms() + 300_000, ..entry.clone() };
            &clamped
        } else {
            entry
        };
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
        let audit_retention = AUDIT_RETENTION_DAYS.max(clamp_retention_days(
            self.retention_days.load(Ordering::Relaxed),
        ));
        let (entries, pruned) = load_audit_jsonl(
            &self.dir.join("audit"),
            limit,
            audit_retention,
            !crate::read_only_mode(),
        );
        self.counters.pruned.fetch_add(pruned, Ordering::Relaxed);
        entries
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

    pub fn analytics_snapshot(
        &self,
        days: u64,
        cutoff_ms: Option<u128>,
        tail_since_ms: Option<u128>,
        tail_limit: usize,
    ) -> Option<(Vec<AnalyticsGroup>, Vec<HistoryRecord>)> {
        if let Some(conn) = self.read_conn() {
            match query_analytics_snapshot(&conn, days, cutoff_ms, tail_since_ms, tail_limit) {
                Ok(snapshot) => return snapshot,
                Err(e) => tracing::warn!(error = %e, "analytics aggregate query failed"),
            }
        } else if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                match query_analytics_snapshot(&conn, days, cutoff_ms, tail_since_ms, tail_limit) {
                    Ok(snapshot) => return snapshot,
                    Err(e) => tracing::warn!(error = %e, "analytics aggregate query failed"),
                }
            }
        }
        None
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
    /// `cursor` keysets the candidate rows to strictly after that
    /// position (total/facets still describe the whole filtered set).
    /// `None` when not in SQLite mode (caller serves the ring alone).
    pub fn logs_page(
        &self,
        filter: &LogFilter,
        until_inclusive_ms: Option<u128>,
        fetch: usize,
        cursor: Option<&LogCursor>,
    ) -> Option<Arc<LogPage>> {
        let store = self.store.as_ref()?;
        // Unfiltered: the bound moves with every ring append, so
        // keying on it made the cache useless under traffic. The
        // durable half may lag the bound by the 5s TTL (the ring
        // half stays live); filtered queries keep exact keys.
        let cache_key = if filter.is_unfiltered() && cursor.is_none() {
            format!("unfiltered|{fetch}")
        } else {
            format!("{filter:?}|{until_inclusive_ms:?}|{fetch}|{cursor:?}")
        };
        // Per-key singleflight without holding the lock across the
        // scan: the first caller for a key leads, same-key callers
        // wait on the condvar and then read the leader's entry,
        // other keys proceed concurrently on their own readers.
        // Callers run on spawn_blocking, so waiting blocks no
        // async worker. A leader that fails clears its marker and
        // wakes waiters, one of which retries as the new leader.
        let (lock, ready) = &*self.logs_cache;
        {
            let mut cache = lock.lock().ok()?;
            let mut waits = 0;
            loop {
                if let Some((at, page)) = cache.entries.get(&cache_key) {
                    if at.elapsed() < LOGS_CACHE_TTL {
                        return Some(page.clone());
                    }
                }
                if cache.inflight.insert(cache_key.clone()) {
                    break;
                }
                // A leader wedged past ~30s must not hang every
                // same-key poll forever: scan anyway (the marker
                // cleanup below is idempotent).
                waits += 1;
                if waits > 6 {
                    break;
                }
                let (guard, _) = ready
                    .wait_timeout(cache, LOGS_CACHE_TTL)
                    .ok()?;
                cache = guard;
            }
        }
        let result = (|| {
            let conn = store
                .readers
                .lock()
                .ok()
                .and_then(|mut pool| pool.pop())
                .map(Ok)
                .unwrap_or_else(|| open_connection(&store.path))
                .map_err(|e| tracing::warn!(error = %e, "logs reader open failed"))
                .ok()?;
            // Pooled readers keep a small page cache: indexed page
            // reads don't benefit from 4MB each, and four pooled
            // 4MB caches were retained RSS on the perf gate.
            let _ = conn.execute_batch("PRAGMA cache_size = -256;");
            let result = query_logs_page(&conn, filter, until_inclusive_ms, fetch, cursor)
                .map_err(|e| tracing::warn!(error = %e, "logs page query failed"))
                .ok();
            if let Ok(mut pool) = store.readers.lock() {
                if pool.len() < 2 {
                    pool.push(conn);
                }
            }
            result.map(Arc::new)
        })();
        if let Ok(mut cache) = lock.lock() {
            cache.inflight.remove(&cache_key);
            if let Some(page) = &result {
                cache
                    .entries
                    .retain(|_, (at, _)| at.elapsed() < LOGS_CACHE_TTL);
                while cache.entries.len() >= LOGS_CACHE_MAX {
                    let oldest = cache
                        .entries
                        .iter()
                        .min_by_key(|(_, (at, _))| *at)
                        .map(|(k, _)| k.clone());
                    match oldest {
                        Some(k) => {
                            cache.entries.remove(&k);
                        }
                        None => break,
                    }
                }
                cache.entries.insert(
                    cache_key,
                    (std::time::Instant::now(), page.clone()),
                );
            }
        }
        ready.notify_all();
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
            if pool.len() < 2 {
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
        // The writer's TRUNCATE checkpoint reports busy (and leaves
        // the sidecar) while any reader snapshot pins the WAL; a
        // second attempt from the shared connection, briefly
        // retried, is what makes clean shutdown reliably leave no
        // WAL behind instead of sometimes leaving megabytes (G4 F6).
        if let Some(store) = &self.store {
            if let Ok(conn) = store.conn.lock() {
                for attempt in 0..10 {
                    if checkpoint_wal(&conn, true) || wal_bytes(&conn) == 0 {
                        break;
                    }
                    if attempt < 9 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        }
    }

    pub fn stats(&self) -> HistoryStats {
        HistoryStats {
            written: self.counters.written.load(Ordering::Relaxed),
            dropped: self.counters.dropped.load(Ordering::Relaxed),
            pruned: self.counters.pruned.load(Ordering::Relaxed),
            retention_days: self.retention_days.load(Ordering::Relaxed),
            audit_retention_days: AUDIT_RETENTION_DAYS
                .max(clamp_retention_days(self.retention_days.load(Ordering::Relaxed))),
            retention_semantics: "utc_calendar_days_including_today",
            // Main file + WAL sidecar: the WAL was invisible here, so
            // footprint could exceed max_bytes while stats showed room.
            db_bytes: std::fs::metadata(self.dir.join(DB_FILE))
                .map(|m| m.len())
                .unwrap_or(0)
                + std::fs::metadata(self.dir.join(format!("{DB_FILE}-wal")))
                    .map(|m| m.len())
                    .unwrap_or(0),
            max_bytes: history_max_bytes(),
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
        let days = clamp_retention_days(days);
        // Change-gated: refresh_settings republishes the whole
        // document on every settings PATCH, and an unchanged
        // retention window must not re-prune (a full history scan)
        // for an unrelated edit. The daily prune still runs.
        if self.retention_days.swap(days, Ordering::Relaxed) == days {
            return 0;
        }
        let pruned = if crate::read_only_mode() {
            0
        } else if let Some(store) = &self.store {
            match store.conn.lock() {
                Ok(conn) => prune_db(&conn, days).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "history retention pass failed");
                    0
                }),
                Err(_) => 0,
            }
        } else {
            // JSONL/disabled mode has no prune_db to cover audit:
            // prune both day-file dirs, audit at its floored window,
            // so a live shrink reclaims audit files too instead of
            // waiting for the next boot-time audit load.
            let mut total =
                prune(&self.dir(), days, !crate::read_only_mode()).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "history retention pass failed");
                    0
                });
            total += prune(
                &self.dir.join("audit"),
                AUDIT_RETENTION_DAYS.max(days),
                !crate::read_only_mode(),
            )
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "audit retention pass failed");
                0
            });
            total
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

/// WAL sidecar bound: 8 MB normally, but never above a finite
/// history size cap (a 1 MB cap left a 1.17 MB WAL beside a 0.83 MB
/// database). Floor keeps tiny caps from thrashing checkpoint/reset.
fn journal_size_limit_bytes(max_bytes: u64) -> i64 {
    if max_bytes == u64::MAX {
        8 * 1024 * 1024
    } else {
        max_bytes.clamp(64 * 1024, 8 * 1024 * 1024) as i64
    }
}

/// Open one connection with the spike's pragmas: WAL, synchronous=NORMAL,
/// 1 MB page cache (RSS budget: writer + shared + up to four pooled
/// readers each carry one), busy timeout for the writer/reader pair.
/// WAL bounds (R27-G G2): autocheckpoint every 256 pages (~1 MB) and an
/// 8 MB journal size limit, so the WAL can no longer grow to multiples
/// of the history size cap while the cap only counted the main file.
fn open_connection(path: &Path) -> DbResult<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // auto_vacuum must be set before tables exist to take effect without a
    // full VACUUM; harmless on an existing database.
    conn.execute_batch(&format!(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -1024;
         PRAGMA temp_store = MEMORY;
         PRAGMA wal_autocheckpoint = 256;
         PRAGMA journal_size_limit = {};",
        journal_size_limit_bytes(history_max_bytes())
    ))?;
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
    ("request_id", "TEXT NOT NULL DEFAULT ''"),
    ("is_fallback", "INTEGER"),
];

/// Facet dimension value expressions, index-aligned with
/// [`LOG_FACET_DIMS`]: absent values get explicit buckets so counts
/// sum to the set size. `{p}` is the row prefix (`NEW.`, `OLD.`, or
/// empty in a plain SELECT); substituted when building trigger and
/// recompute SQL so the labelling lives in exactly one place.
const LOG_FACET_VALUE_EXPRS: [&str; 8] = [
    "coalesce(nullif({p}provider,''),'(unrouted)')",
    "coalesce(nullif({p}combo,''),'(none)')",
    "coalesce(nullif({p}endpoint,''),'(unknown)')",
    "({p}status / 100) || 'xx'",
    "CASE WHEN {p}stream != 0 THEN 'true' ELSE 'false' END",
    "coalesce(nullif({p}routed_model,''),nullif({p}model,''),'(none)')",
    "coalesce(nullif({p}account,''),'(none)')",
    "coalesce(nullif({p}requester,''),'(no key)')",
];

/// Triggers maintaining the per-dimension `log_facet_counts`
/// aggregate (distinct values only -- the old joint aggregate over
/// every dimension combination grows toward row count once model/
/// account/api-key join it). Dropped and recreated around bulk
/// imports, which recompute the aggregate in one pass instead.
fn log_facet_count_triggers_sql() -> String {
    let mut ins = String::from(
        "CREATE TRIGGER IF NOT EXISTS history_log_facet_counts_ins_v1 \
         AFTER INSERT ON history BEGIN ",
    );
    let mut del = String::from(
        "CREATE TRIGGER IF NOT EXISTS history_log_facet_counts_del_v1 \
         AFTER DELETE ON history BEGIN ",
    );
    for (dim, expr) in LOG_FACET_DIMS.iter().zip(LOG_FACET_VALUE_EXPRS) {
        ins.push_str(&format!(
            "INSERT INTO log_facet_counts VALUES ('{dim}', {}, 1) \
             ON CONFLICT(dim, value) DO UPDATE SET n = n + 1; ",
            expr.replace("{p}", "NEW.")
        ));
        del.push_str(&format!(
            "UPDATE log_facet_counts SET n = n - 1 \
             WHERE dim = '{dim}' AND value = {}; ",
            expr.replace("{p}", "OLD.")
        ));
    }
    ins.push_str("END; ");
    del.push_str("END;");
    format!("{ins}{del}")
}

/// One-pass recompute of `log_facet_counts` from `history` (bulk
/// import / first-boot backfill). The caller clears the table first
/// when replacing; the upsert makes the backfill form idempotent.
fn log_facet_counts_recompute_sql() -> String {
    let branches: Vec<String> = LOG_FACET_DIMS
        .iter()
        .zip(LOG_FACET_VALUE_EXPRS)
        .map(|(dim, expr)| {
            format!(
                "SELECT '{dim}', {}, COUNT(*) FROM history GROUP BY 2",
                expr.replace("{p}", "")
            )
        })
        .collect();
    format!(
        "INSERT INTO log_facet_counts {} \
         ON CONFLICT(dim, value) DO UPDATE SET n = excluded.n",
        branches.join(" UNION ALL ")
    )
}

fn log_facet_counts_delta_sql(max_id_before: i64) -> String {
    let branches: Vec<String> = LOG_FACET_DIMS
        .iter()
        .zip(LOG_FACET_VALUE_EXPRS)
        .map(|(dim, expr)| {
            format!(
                "SELECT '{dim}', {}, COUNT(*) FROM history \
                 WHERE id > {max_id_before} GROUP BY 2",
                expr.replace("{p}", "")
            )
        })
        .collect();
    format!(
        "INSERT INTO log_facet_counts {} \
         ON CONFLICT(dim, value) DO UPDATE SET n = n + excluded.n",
        branches.join(" UNION ALL ")
    )
}

/// FTS5 trigram search index over the text a logs `q`/`model`
/// substring can hit (status included, so `q=429` is an index hit,
/// not a scan). External-content: `history` stays the only copy.
/// Trigram MATCH is a true substring search for terms of 3+ chars;
/// shorter terms keep the `instr` fallback in the clause builder.
const HISTORY_SEARCH_COLUMNS: &str =
    "model, routed_model, provider, combo, account, requester, endpoint, status";

fn history_search_triggers_sql() -> String {
    let cols = HISTORY_SEARCH_COLUMNS;
    let new_vals = cols
        .split(", ")
        .map(|c| format!("NEW.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let old_vals = cols
        .split(", ")
        .map(|c| format!("OLD.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "CREATE TRIGGER IF NOT EXISTS history_search_ins_v1 AFTER INSERT ON history BEGIN \
             INSERT INTO history_search(rowid, {cols}) \
             VALUES (NEW.id, {new_vals}); \
         END; \
         CREATE TRIGGER IF NOT EXISTS history_search_del_v1 AFTER DELETE ON history BEGIN \
             INSERT INTO history_search(history_search, rowid, {cols}) \
             VALUES ('delete', OLD.id, {old_vals}); \
         END; \
         CREATE TRIGGER IF NOT EXISTS history_search_upd_v1 AFTER UPDATE ON history BEGIN \
             INSERT INTO history_search(history_search, rowid, {cols}) \
             VALUES ('delete', OLD.id, {old_vals}); \
             INSERT INTO history_search(rowid, {cols}) \
             VALUES (NEW.id, {new_vals}); \
         END;"
    )
}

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
             ok INTEGER NOT NULL,
             actor TEXT NOT NULL DEFAULT '',
             ip TEXT NOT NULL DEFAULT '',
             request_id TEXT NOT NULL DEFAULT ''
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
    // Same additive rule for the audit table (actor/ip attribution).
    let audit_existing: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(audit)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.collect::<Result<_, _>>()?
    };
    for name in ["actor", "ip", "request_id"] {
        if !audit_existing.iter().any(|c| c == name) {
            conn.execute_batch(&format!(
                "ALTER TABLE audit ADD COLUMN {name} TEXT NOT NULL DEFAULT ''"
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
         DROP INDEX IF EXISTS history_log_facets;
         CREATE INDEX IF NOT EXISTS history_log_facets_v2
             ON history (provider, combo, endpoint, status, stream,
                         routed_model, model, account, requester,
                         ts_ms, latency_ms);
         CREATE INDEX IF NOT EXISTS history_ts_cursor
             ON history (ts_ms DESC,
                         (coalesce(source_key, boot || '-' || seq)) DESC);
         CREATE UNIQUE INDEX IF NOT EXISTS history_source_key
             ON history (source_key) WHERE source_key IS NOT NULL;
         CREATE INDEX IF NOT EXISTS audit_ts ON audit (ts_ms);
         CREATE INDEX IF NOT EXISTS audit_action_ts ON audit (action, ts_ms);
         DROP TRIGGER IF EXISTS history_log_facets_ins;
         DROP TRIGGER IF EXISTS history_log_facets_del;
         DROP TABLE IF EXISTS log_facets;
         CREATE TABLE IF NOT EXISTS log_facet_counts (
             dim TEXT NOT NULL,
             value TEXT NOT NULL,
             n INTEGER NOT NULL,
             PRIMARY KEY (dim, value)
         );",
    )?;
    // Versioned trigger names + IF NOT EXISTS: recreating them on
    // every boot would open a window where a live insert misses the
    // aggregate/search index. A definition change bumps the suffix
    // and drops the old name explicitly.
    conn.execute_batch(&log_facet_count_triggers_sql())?;
    // One-time backfill for databases written before log_facet_counts
    // existed; triggers keep it exact from here (insert, import,
    // prune, replace).
    let facet_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM log_facet_counts WHERE n > 0",
        [],
        |r| r.get(0),
    )?;
    if facet_rows == 0 {
        conn.execute(&log_facet_counts_recompute_sql(), [])?;
    }
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS history_search USING fts5( \
             {HISTORY_SEARCH_COLUMNS}, \
             content='history', content_rowid='id', tokenize='trigram', columnsize=0); \
         {}",
        history_search_triggers_sql()
    ))?;
    // First boot with the search index (or a restored pre-index
    // snapshot): build it from history once. The meta flag rides
    // backups, so a restored indexed database skips the rebuild.
    let search_built: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'history_search_v1'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if search_built.is_none() {
        conn.execute_batch(
            "INSERT INTO history_search(history_search) VALUES ('rebuild'); \
             INSERT INTO meta (key, value) VALUES ('history_search_v1', '1') \
             ON CONFLICT(key) DO UPDATE SET value = '1';",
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
    // One-time index/FTS builds above can leave a large page cache
    // resident; hand it back before the gateway starts serving.
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    Ok(())
}

/// Boot sequence for SQLite mode: open, schema, import legacy JSONL,
/// retention. Any error sends the caller to the JSONL fallback with the
/// legacy files still in place.
/// Quarantine `history.db` (plus WAL/SHM sidecars) when it exists,
/// is non-empty, and does not carry the SQLite file header. Returns
/// true when a file was moved. An empty file is left alone (SQLite
/// treats it as a fresh database).
fn history_db_is_unrecoverable(dir: &Path, error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if lower.contains("newer than this build")
        || lower.contains("locked")
        || lower.contains("busy")
        || lower.contains("permission")
        || lower.contains("readonly")
        || lower.contains("read-only")
        || lower.contains("disk is full")
        || lower.contains("no space")
    {
        return false;
    }
    if lower.contains("foreign schema") {
        return true;
    }
    let path = dir.join(DB_FILE);
    if !path.exists() {
        return false;
    }
    if lower.contains("malformed")
        || lower.contains("corrupt")
        || lower.contains("not a database")
        || lower.contains("file is encrypted")
        || lower.contains("database disk image")
    {
        return true;
    }
    match Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => match conn.query_row("PRAGMA quick_check", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(result) => result != "ok",
            Err(e) => {
                let message = e.to_string().to_ascii_lowercase();
                message.contains("malformed") || message.contains("corrupt")
            }
        },
        Err(_) => false,
    }
}

fn quarantine_history_db(dir: &Path, reason: &str) -> bool {
    let path = dir.join(DB_FILE);
    match crate::quarantine_corrupt_file(&path) {
        Ok(q) => {
            tracing::error!(
                path = %path.display(),
                quarantined = %q.display(),
                reason,
                "history.db is corrupt or foreign; quarantined, starting fresh"
            );
            for suffix in ["-wal", "-shm"] {
                let sidecar = dir.join(format!("{DB_FILE}{suffix}"));
                if sidecar.exists() {
                    let _ = crate::quarantine_corrupt_file(&sidecar);
                }
            }
            true
        }
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                reason,
                error = %e,
                "history.db is corrupt or foreign and quarantine failed; falling back to JSONL"
            );
            false
        }
    }
}

fn quarantine_non_sqlite_history_db(dir: &Path) -> bool {
    use std::io::Read as _;
    let path = dir.join(DB_FILE);
    // A FIFO/device at the database path would block File::open
    // forever; only a regular file can be judged non-SQLite here.
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(&path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let read = file.read(&mut header).unwrap_or(0);
    drop(file);
    if read == 0 || (read == 16 && &header == b"SQLite format 3\0") {
        return false;
    }
    match crate::quarantine_corrupt_file(&path) {
        Ok(q) => {
            tracing::error!(
                path = %path.display(),
                quarantined = %q.display(),
                "history.db is not a SQLite database; quarantined, starting fresh"
            );
            for suffix in ["-wal", "-shm"] {
                let sidecar = dir.join(format!("{DB_FILE}{suffix}"));
                if sidecar.exists() {
                    let _ = crate::quarantine_corrupt_file(&sidecar);
                }
            }
            true
        }
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "history.db is not a SQLite database and quarantine failed"
            );
            false
        }
    }
}

fn start_sqlite(
    dir: &Path,
    retention_days: u64,
    counters: &Counters,
) -> DbResult<Arc<Store>> {
    let path = dir.join(DB_FILE);
    // Downgrade guard BEFORE any mutation: opening read-write sets WAL
    // and ensure_schema creates tables/triggers, so a newer database
    // must be refused from a read-only peek first.
    if path.exists() {
        if let Ok(peek) = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let version: Option<String> = peek
                .query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .ok()
                .flatten();
            if let Some(v) = version {
                if let Ok(v) = v.parse::<u32>() {
                    if v > SCHEMA_VERSION {
                        return Err(format!(
                            "history.db schema_version {v} is newer than this build understands ({SCHEMA_VERSION}); refusing to write"
                        )
                        .into());
                    }
                }
            }
        }
    }
    if path.exists() {
        if let Ok(peek) = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let tables: Vec<String> = peek
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                )
                .and_then(|mut stmt| {
                    stmt.query_map([], |row| row.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()
                })
                .unwrap_or_default();
            if !tables.is_empty()
                && !tables
                    .iter()
                    .any(|name| matches!(name.as_str(), "meta" | "history" | "audit"))
            {
                return Err(format!(
                    "history.db has a foreign schema (tables: {}); refusing to adopt it",
                    tables.join(", ")
                )
                .into());
            }
        }
    }
    let conn = open_connection(&path)?;
    ensure_schema(&conn)?;
    // Tighten db + WAL/SHM sidecars: history holds requester/IP/model.
    for suffix in ["", "-wal", "-shm"] {
        let _ = crate::set_file_mode_600(&dir.join(format!("{DB_FILE}{suffix}")));
    }
    // First-boot index/FTS/facet backfills over a large imported
    // history leave SQLite holding tens of MB of cache; hand it
    // back so idle RSS reflects the gateway, not the migration.
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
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
        let bytes = crate::read_regular_file(file)?;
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
    stream, selection_reason, source_key, request_id, is_fallback
) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,\
?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29)";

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
            r.request_id,
            r.is_fallback.map(|v| v as i64),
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
        "INSERT INTO audit (ts_ms, action, detail, ok, actor, ip, request_id) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        rusqlite::params![i64_of(e.ts_ms), e.action, e.detail, e.ok as i64, e.actor, e.ip, e.request_id],
    )?;
    Ok(n > 0)
}

const HISTORY_SELECT: &str = "SELECT v, seq, boot, ts_ms, model, combo, \
    combo_known, routed_model, provider, account, requester, endpoint, \
    reasoning_effort, client_ip, status, latency_ms, tokens_saved, \
    compressed, prompt_tokens, completion_tokens, cache_read_tokens, \
    cache_write_tokens, reasoning_tokens, neurons, stream, \
    selection_reason, source_key, request_id, is_fallback FROM history";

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
        is_fallback: row.get::<_, Option<i64>>(28)?.map(|v| v != 0),
        source_key: row.get(26)?,
        request_id: row.get(27)?,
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

pub struct AnalyticsGroup {
    pub provider: String,
    pub served_model: String,
    pub day: i64,
    pub status: u16,
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_sum: u64,
    pub first_ts_ms: u128,
    pub last_ts_ms: u128,
    pub account: Option<String>,
    pub requester: Option<String>,
}

fn analytics_cutoff_param(cutoff_ms: Option<u128>) -> i64 {
    match cutoff_ms {
        Some(c) => c.min(i64::MAX as u128) as i64,
        None => i64::MIN,
    }
}

fn query_analytics_groups(
    conn: &Connection,
    days: u64,
    cutoff_ms: Option<u128>,
) -> rusqlite::Result<Vec<AnalyticsGroup>> {
    let mut stmt = conn.prepare(
        "SELECT coalesce(provider, '(unrouted)'), \
                coalesce(routed_model, model), \
                max(ts_ms, 0) / 86400000, status & 65535, account, requester, COUNT(*), \
                COALESCE(SUM(max(prompt_tokens, 0)), 0), \
                COALESCE(SUM(max(completion_tokens, 0)), 0), \
                COALESCE(SUM(max(latency_ms, 0)), 0), \
                MIN(max(ts_ms, 0)), MAX(max(ts_ms, 0)) \
         FROM history \
         WHERE ts_ms >= ?1 AND max(ts_ms, 0) >= ?2 \
         GROUP BY 1, 2, 3, 4, 5, 6",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![window_cutoff_ms(days), analytics_cutoff_param(cutoff_ms)],
        |row| {
            Ok(AnalyticsGroup {
                provider: row.get(0)?,
                served_model: row.get(1)?,
                day: row.get(2)?,
                status: u64_of(row.get(3)?) as u16,
                account: row.get(4)?,
                requester: row.get(5)?,
                requests: u64_of(row.get(6)?),
                prompt_tokens: u64_of(row.get(7)?),
                completion_tokens: u64_of(row.get(8)?),
                latency_sum: u64_of(row.get(9)?),
                first_ts_ms: u128_of(row.get(10)?),
                last_ts_ms: u128_of(row.get(11)?),
            })
        },
    )?;
    rows.collect()
}

fn query_analytics_tail(
    conn: &Connection,
    days: u64,
    cutoff_ms: Option<u128>,
    since_ms: u128,
    limit: usize,
) -> rusqlite::Result<Option<Vec<HistoryRecord>>> {
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT} WHERE ts_ms >= ?1 AND max(ts_ms, 0) >= ?2 \
         AND max(ts_ms, 0) >= ?3 LIMIT ?4"
    ))?;
    let rows = stmt.query_map(
        rusqlite::params![
            window_cutoff_ms(days),
            analytics_cutoff_param(cutoff_ms),
            analytics_cutoff_param(Some(since_ms)),
            (limit as i64).saturating_add(1),
        ],
        |row| row_to_record_iso(row, false),
    )?;
    let rows: Vec<HistoryRecord> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() > limit {
        return Ok(None);
    }
    Ok(Some(rows))
}

fn query_analytics_snapshot(
    conn: &Connection,
    days: u64,
    cutoff_ms: Option<u128>,
    tail_since_ms: Option<u128>,
    tail_limit: usize,
) -> rusqlite::Result<Option<(Vec<AnalyticsGroup>, Vec<HistoryRecord>)>> {
    conn.execute_batch("BEGIN DEFERRED")?;
    let result = (|| {
        let groups = query_analytics_groups(conn, days, cutoff_ms)?;
        let tail = match tail_since_ms {
            Some(since) => query_analytics_tail(conn, days, cutoff_ms, since, tail_limit)?,
            None => Some(Vec::new()),
        };
        Ok::<_, rusqlite::Error>(tail.map(|tail| (groups, tail)))
    })();
    let _ = conn.execute_batch("ROLLBACK");
    result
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

/// Facet dimensions in display order; index-aligned everywhere
/// (clause builder, aggregate table, ring facet maps).
pub const LOG_FACET_DIMS: [&str; 8] = [
    "provider", "combo", "endpoint", "status_class", "stream", "model",
    "account", "api_key",
];

/// SQL form of [`HistoryRecord::row_id`]; the cursor index is built
/// on exactly this expression so keyset paging is an index range.
const LOG_ROW_ID_EXPR: &str = "coalesce(source_key, boot || '-' || seq)";

/// Filter clauses split by facet dimension. The split is what lets
/// one scan produce every exclude-own-dimension facet: a row
/// contributes to dimension D's facet iff it fails no dimension
/// other than D. `non_dim` clauses (search, time, latency, the
/// ring-partition bound) apply to every facet and the total.
struct LogClauses {
    non_dim: Vec<String>,
    dim: [Option<String>; 8],
    params: Vec<rusqlite::types::Value>,
    /// No user filter at all (the bound is not a user filter).
    unfiltered: bool,
    /// Non-dimension clauses the user asked for (bound excluded):
    /// zero means nothing can drive a better index than the
    /// covering facet index for the one-pass scan.
    non_dim_user: usize,
}

impl LogClauses {
    fn where_sql(&self) -> String {
        let parts: Vec<&str> = self
            .non_dim
            .iter()
            .map(String::as_str)
            .chain(self.dim.iter().flatten().map(String::as_str))
            .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", parts.join(" AND "))
        }
    }
}

/// FTS5 phrase for one substring term (embedded quotes doubled).
fn fts_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn log_filter_clauses(f: &LogFilter, until_inclusive_ms: Option<u128>) -> LogClauses {
    let mut non_dim: Vec<String> = Vec::new();
    let mut params: Vec<rusqlite::types::Value> = Vec::new();
    // Facet absent-value buckets ((unrouted)/(none)/(unknown)/(no key))
    // are filterable values: they match rows where the column is NULL
    // or empty, exactly the rows the facet counts under that label.
    let in_list = |params: &mut Vec<rusqlite::types::Value>,
                   column: &str,
                   bucket: &str,
                   values: &[String]|
     -> Option<String> {
        if values.is_empty() {
            return None;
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
        Some(format!("({})", parts.join(" OR ")))
    };
    // Endpoint/model facet values are templated labels
    // (`/v1/files/{id}/content`, `provider/files/{id}`); legacy rows
    // store the raw id, so a templated value matches by literal
    // prefix/suffix plus exact slash count (id = one segment).
    // New rows store the templated label itself, which the same
    // pattern also matches. Prefix/suffix compare via substr, not
    // LIKE (ASCII case-insensitive, so `/V1/VIDEOS/x` would match a
    // bucket the ring predicate never puts it in), and the literal
    // `videos/generations` route is not an id: route_label keeps it
    // its own bucket, so it must not match `videos/{id}` here.
    let label_list = |params: &mut Vec<rusqlite::types::Value>,
                      column: &str,
                      bucket: &str,
                      values: &[String]|
     -> Option<String> {
        if values.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let exact: Vec<&String> = values
            .iter()
            .filter(|v| v.as_str() != bucket && !v.contains("{id}"))
            .collect();
        if !exact.is_empty() {
            let marks: Vec<String> = exact
                .iter()
                .map(|v| {
                    params.push((*v).clone().into());
                    format!("?{}", params.len())
                })
                .collect();
            parts.push(format!("{column} IN ({})", marks.join(",")));
        }
        for v in values.iter().filter(|v| v.contains("{id}")) {
            let (prefix, suffix) = v.split_once("{id}").unwrap_or((v.as_str(), ""));
            params.push(prefix.to_string().into());
            let p = params.len();
            let prefix_len = prefix.chars().count();
            let mut clause = format!(
                "(substr({column}, 1, {prefix_len}) = ?{p} \
                 AND length({column}) - length(replace({column}, '/', '')) = {} \
                 AND length({column}) > {}",
                v.matches('/').count(),
                prefix_len + suffix.chars().count(),
            );
            if !suffix.is_empty() {
                params.push(suffix.to_string().into());
                clause.push_str(&format!(
                    " AND substr({column}, {}) = ?{}",
                    -(suffix.chars().count() as i64),
                    params.len()
                ));
            }
            if prefix.ends_with("videos/") {
                params.push(format!("{prefix}generations{suffix}").into());
                clause.push_str(&format!(" AND {column} <> ?{}", params.len()));
            }
            clause.push(')');
            parts.push(clause);
        }
        if values.iter().any(|v| v == bucket) {
            parts.push(format!("({column} IS NULL OR {column} = '')"));
        }
        Some(format!("({})", parts.join(" OR ")))
    };
    let provider = in_list(&mut params, "provider", "(unrouted)", &f.providers);
    let combo = in_list(&mut params, "combo", "(none)", &f.combos);
    let endpoint = label_list(&mut params, "endpoint", "(unknown)", &f.endpoints);
    // status_class owns status/class/errors as one dimension.
    let mut status_parts: Vec<String> = Vec::new();
    if !f.statuses.is_empty() {
        let marks: Vec<String> = f
            .statuses
            .iter()
            .map(|s| {
                params.push((*s as i64).into());
                format!("?{}", params.len())
            })
            .collect();
        status_parts.push(format!("status IN ({})", marks.join(",")));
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
        status_parts.push(format!("status / 100 IN ({})", marks.join(",")));
    }
    if f.errors_only {
        status_parts.push("status >= 400".to_string());
    }
    let status_class = if status_parts.is_empty() {
        None
    } else {
        Some(format!("({})", status_parts.join(" AND ")))
    };
    let stream = f.stream.map(|stream| {
        params.push((stream as i64).into());
        format!("stream = ?{}", params.len())
    });
    let model = label_list(
        &mut params,
        "coalesce(nullif(routed_model,''), model)",
        "(none)",
        &f.models_exact,
    );
    let account = in_list(&mut params, "account", "(none)", &f.accounts);
    let api_key = in_list(&mut params, "requester", "(no key)", &f.requesters);
    let dim = [provider, combo, endpoint, status_class, stream, model, account, api_key];

    // Substring search through the trigram index; terms under 3
    // chars have no trigram and keep the instr scan (bounded by the
    // other clauses / ring bound in practice, and rare: 1-2 char
    // searches). `q` is token-AND: every whitespace token must
    // substring-match some searchable field (status included).
    if let Some(m) = &f.model {
        if m.chars().count() >= 3 {
            params.push(format!("{{model routed_model}} : {}", fts_phrase(m)).into());
            non_dim.push(format!(
                "id IN (SELECT rowid FROM history_search \
                 WHERE history_search MATCH ?{})",
                params.len()
            ));
        } else {
            params.push(m.clone().into());
            let n = params.len();
            non_dim.push(format!(
                "(instr(lower(model), ?{n}) > 0 \
                  OR instr(lower(coalesce(routed_model,'')), ?{n}) > 0)"
            ));
        }
    }
    if let Some(text) = &f.q {
        let tokens: Vec<&str> = text.split_whitespace().collect();
        if !tokens.is_empty() && tokens.iter().all(|t| t.chars().count() >= 3) {
            params.push(
                tokens.iter().map(|t| fts_phrase(t)).collect::<Vec<_>>().join(" AND ")
                    .into(),
            );
            non_dim.push(format!(
                "id IN (SELECT rowid FROM history_search \
                 WHERE history_search MATCH ?{})",
                params.len()
            ));
        } else {
            params.push(text.clone().into());
            let n = params.len();
            non_dim.push(format!(
                "(instr(lower(model || ' ' || coalesce(routed_model,'') || ' ' \
                  || coalesce(provider,'') || ' ' || coalesce(combo,'') || ' ' \
                  || coalesce(account,'') || ' ' || coalesce(requester,'') || ' ' \
                  || endpoint), ?{n}) > 0 OR CAST(status AS TEXT) = ?{n})"
            ));
        }
    }
    if let Some(since) = f.since_ms {
        params.push(i64_of(since).into());
        non_dim.push(format!("ts_ms >= ?{}", params.len()));
    }
    if let Some(until) = f.until_ms {
        params.push(i64_of(until).into());
        non_dim.push(format!("ts_ms <= ?{}", params.len()));
    }
    if let Some(min) = f.min_latency_ms {
        params.push((min as i64).into());
        non_dim.push(format!("latency_ms >= ?{}", params.len()));
    }
    // The ring-partition bound is not a user filter: remember
    // whether the filter itself is empty before adding it, because
    // the facet fast path below keys on that.
    let non_dim_user = non_dim.len();
    let unfiltered = non_dim.is_empty() && dim.iter().all(Option::is_none);
    if let Some(bound) = until_inclusive_ms {
        params.push(i64_of(bound).into());
        non_dim.push(format!("ts_ms <= ?{}", params.len()));
    }
    LogClauses { non_dim, dim, params, unfiltered, non_dim_user }
}

fn query_logs_rows(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
    fetch: usize,
) -> rusqlite::Result<Vec<HistoryRecord>> {
    let clauses = log_filter_clauses(f, until_inclusive_ms);
    let where_sql = clauses.where_sql();
    let mut params = clauses.params;
    params.push((fetch.min(i64::MAX as usize) as i64).into());
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT}{where_sql} \
         ORDER BY ts_ms DESC, {LOG_ROW_ID_EXPR} DESC LIMIT ?{}",
        params.len()
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), row_to_record)?;
    rows.collect()
}

/// One row's facet bucket labels, index-aligned with
/// [`LOG_FACET_DIMS`] and the aggregate-table expressions.
#[allow(clippy::too_many_arguments)]
fn log_facet_labels(
    provider: Option<String>,
    combo: Option<String>,
    endpoint: String,
    status: i64,
    stream: i64,
    routed_model: Option<String>,
    model: String,
    account: Option<String>,
    requester: Option<String>,
) -> [String; 8] {
    let bucket = |v: Option<String>, absent: &str| {
        v.filter(|v| !v.is_empty()).unwrap_or_else(|| absent.to_string())
    };
    [
        bucket(provider, "(unrouted)"),
        bucket(combo, "(none)"),
        // Legacy rows carry raw resource ids in endpoint/model
        // labels; facet buckets use the templated label so one
        // bucket covers every id (mirrors dashboard facet labels).
        if endpoint.is_empty() {
            "(unknown)".into()
        } else {
            crate::state::route_label(&endpoint)
        },
        format!("{}xx", status / 100),
        if stream != 0 { "true".into() } else { "false".into() },
        bucket(
            routed_model
                .filter(|v| !v.is_empty())
                .or(Some(model))
                .map(|v| crate::state::model_label(&v)),
            "(none)",
        ),
        bucket(account, "(none)"),
        bucket(requester, "(no key)"),
    ]
}

/// Templated form of a stored facet value: the trigger-maintained
/// aggregate still holds one raw-id value per legacy resource row,
/// so collapse endpoint/model values when reading it back.
fn normalize_facet_value(dim: &str, value: String) -> String {
    match dim {
        "endpoint" => crate::state::route_label(&value),
        "model" => crate::state::model_label(&value),
        _ => value,
    }
}

type LogFacetMaps = [std::collections::HashMap<String, i64>; 8];

/// Total + every exclude-own-dimension facet in ONE pass. Filtered:
/// the scan visits rows matching the non-dimension clauses and
/// failing at most one dimension (the union of the matched set and
/// each exclude-own set), evaluating per-dimension match flags in
/// SQL and counting in Rust -- replacing one grouped full scan per
/// active dimension. Unfiltered: the trigger-maintained
/// per-dimension aggregate (distinct values only), minus the
/// after-bound rows (the ring's own flushed copies, an indexed
/// range of roughly ring size).
fn log_facet_scan(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
) -> rusqlite::Result<(i64, LogFacetMaps)> {
    let clauses = log_filter_clauses(f, until_inclusive_ms);
    let mut maps: LogFacetMaps = Default::default();
    if clauses.unfiltered {
        let mut stmt = conn.prepare(
            "SELECT dim, value, n FROM log_facet_counts WHERE n > 0",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (dim, value, n) = row?;
            if let Some(i) = LOG_FACET_DIMS.iter().position(|d| *d == dim) {
                *maps[i].entry(normalize_facet_value(&dim, value)).or_default() += n;
            }
        }
        let mut total: i64 = maps[0].values().sum();
        if let Some(bound) = until_inclusive_ms {
            let mut stmt = conn.prepare(
                "SELECT provider, combo, endpoint, status, stream, \
                        routed_model, model, account, requester \
                 FROM history INDEXED BY history_ts WHERE ts_ms > ?1",
            )?;
            let rows = stmt.query_map([i64_of(bound)], |row| {
                Ok(log_facet_labels(
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })?;
            for labels in rows {
                total -= 1;
                for (map, value) in maps.iter_mut().zip(labels?) {
                    *map.entry(value).or_default() -= 1;
                }
            }
        }
        return Ok((total, maps));
    }
    // Single active dimension, no search/time clauses: that
    // dimension's exclude-own facet is the whole set, served by the
    // aggregate (minus after-bound ring copies); total + the other
    // facets come from the matched rows only. Scanning every row
    // to recount the aggregate was seconds at imported scale.
    let active_dims: Vec<usize> = clauses
        .dim
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_some())
        .map(|(i, _)| i)
        .collect();
    if active_dims.len() == 1 && clauses.non_dim_user == 0 {
        let active = active_dims[0];
        let mut stmt = conn.prepare(
            "SELECT value, n FROM log_facet_counts WHERE dim = ?1 AND n > 0",
        )?;
        let rows = stmt.query_map([LOG_FACET_DIMS[active]], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (value, n) = row?;
            let value = normalize_facet_value(LOG_FACET_DIMS[active], value);
            *maps[active].entry(value).or_default() += n;
        }
        if let Some(bound) = until_inclusive_ms {
            let mut stmt = conn.prepare(
                "SELECT provider, combo, endpoint, status, stream, \
                        routed_model, model, account, requester \
                 FROM history INDEXED BY history_ts WHERE ts_ms > ?1",
            )?;
            let rows = stmt.query_map([i64_of(bound)], |row| {
                Ok(log_facet_labels(
                    row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,
                    row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?,
                    row.get(8)?,
                ))
            })?;
            for labels in rows {
                let labels = labels?;
                *maps[active].entry(labels[active].clone()).or_default() -= 1;
            }
        }
        let where_sql = clauses.where_sql();
        let mut stmt = conn.prepare(&format!(
            "SELECT provider, combo, endpoint, status, stream, \
                    routed_model, model, account, requester, COUNT(*) \
             FROM history{where_sql} \
             GROUP BY 1, 2, 3, 4, 5, 6, 7, 8, 9"
        ))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(clauses.params.iter()),
            |row| {
                Ok((
                    log_facet_labels(
                        row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,
                        row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?,
                        row.get(8)?,
                    ),
                    row.get::<_, i64>(9)?,
                ))
            },
        )?;
        let mut total: i64 = 0;
        for row in rows {
            let (labels, count) = row?;
            total += count;
            for (i, (map, value)) in maps.iter_mut().zip(labels).enumerate() {
                if i != active {
                    *map.entry(value).or_default() += count;
                }
            }
        }
        return Ok((total, maps));
    }
    let flags: Vec<String> = clauses
        .dim
        .iter()
        .map(|clause| match clause {
            Some(clause) => format!("coalesce(({clause}), 0)"),
            None => "1".to_string(),
        })
        .collect();
    let mut where_parts: Vec<String> = clauses.non_dim.clone();
    let active: Vec<&String> = flags
        .iter()
        .zip(clauses.dim.iter())
        .filter(|(_, clause)| clause.is_some())
        .map(|(flag, _)| flag)
        .collect();
    if active.len() > 1 {
        // Rows failing 2+ dimensions contribute to no facet and not
        // to the total; excluding them in SQL keeps selective
        // multi-facet queries off the full candidate set. (With 0-1
        // active dimensions the predicate is vacuous.)
        let fails = active
            .iter()
            .map(|flag| format!("(1 - {flag})"))
            .collect::<Vec<_>>()
            .join(" + ");
        where_parts.push(format!("({fails}) <= 1"));
    }
    let where_sql = if where_parts.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_parts.join(" AND "))
    };
    // With no non-dimension clause to drive an index, force the
    // covering facet index: every selected/flag column is in it,
    // so the one pass never touches the table.
    let indexed_by = if clauses.non_dim_user == 0 {
        " INDEXED BY history_log_facets_v2"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT provider, combo, endpoint, status, stream, \
                routed_model, model, account, requester, {} \
         FROM history{indexed_by}{where_sql}",
        flags.join(", ")
    ))?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(clauses.params.iter()),
        |row| {
            let labels = log_facet_labels(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            );
            let mut flags = [0i64; 8];
            for (i, flag) in flags.iter_mut().enumerate() {
                *flag = row.get(9 + i)?;
            }
            Ok((labels, flags, 1i64))
        },
    )?;
    let mut total: i64 = 0;
    for row in rows {
        let (labels, flags, count) = row?;
        let fails = flags.iter().filter(|flag| **flag == 0).count();
        if fails == 0 {
            total += count;
        }
        if fails <= 1 {
            for (i, (map, value)) in maps.iter_mut().zip(labels).enumerate() {
                if fails == 0 || flags[i] == 0 {
                    *map.entry(value).or_default() += count;
                }
            }
        }
    }
    Ok((total, maps))
}

fn query_logs_page(
    conn: &Connection,
    f: &LogFilter,
    until_inclusive_ms: Option<u128>,
    fetch: usize,
    cursor: Option<&LogCursor>,
) -> rusqlite::Result<LogPage> {
    let (total, facet_maps) = log_facet_scan(conn, f, until_inclusive_ms)?;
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
    let clauses = log_filter_clauses(f, until_inclusive_ms);
    let mut where_parts: Vec<String> = clauses
        .non_dim
        .iter()
        .cloned()
        .chain(clauses.dim.iter().flatten().cloned())
        .collect();
    let mut params = clauses.params;
    if let Some(cursor) = cursor {
        // Keyset: strictly after the cursor in (ts_ms, row_id)
        // descending order -- an index range on history_ts_cursor,
        // so a deep page costs the same as the first.
        params.push(i64_of(cursor.ts_ms).into());
        let ts_param = params.len();
        params.push(cursor.id.clone().into());
        where_parts.push(format!(
            "(ts_ms, {LOG_ROW_ID_EXPR}) < (?{ts_param}, ?{})",
            params.len()
        ));
    }
    let where_sql = if where_parts.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_parts.join(" AND "))
    };
    params.push((fetch.min(i64::MAX as usize) as i64).into());
    let mut stmt = conn.prepare(&format!(
        "{HISTORY_SELECT}{where_sql} \
         ORDER BY ts_ms DESC, {LOG_ROW_ID_EXPR} DESC LIMIT ?{}",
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
        actor: row.get(4)?,
        ip: row.get(5)?,
        request_id: row.get(6)?,
    })
}

fn query_audit_recent(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<AuditEntry>> {
    let mut stmt = conn.prepare(
        "SELECT ts_ms, action, detail, ok, actor, ip, request_id FROM audit \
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
        "SELECT ts_ms, action, detail, ok, actor, ip, request_id FROM audit{where_sql} \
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
    // Clock-jump guard: anchor the cutoff to the newest row when wall
    // time is implausibly ahead of it, so a forward clock jump cannot
    // prune the entire history/audit in one pass. Retention then runs
    // from last activity until real time catches up.
    let anchored_cutoff = |table: &str, days: u64| -> i64 {
        let cutoff = window_cutoff_ms(days);
        let newest: Option<i64> = conn
            .query_row(&format!("SELECT MAX(ts_ms) FROM {table}"), [], |row| {
                row.get(0)
            })
            .ok()
            .flatten();
        match newest {
            Some(newest) if cutoff > newest => {
                // Everything would be pruned: keep the newest retention
                // window relative to the newest row instead. Logged,
                // not silent: an operator who shrank retention to
                // reclaim disk otherwise sees nothing happen and no
                // explanation (G4 F7). The writer re-prunes after its
                // first post-boot write, when the anchor no longer
                // applies, so deferred rows still go promptly.
                tracing::info!(
                    table,
                    retention_days = days,
                    "retention prune anchored to newest row (all rows older than window); full prune after next write"
                );
                newest - (days.max(1) as i64) * 86_400_000
            }
            _ => cutoff,
        }
    };
    let history = conn.execute(
        "DELETE FROM history WHERE ts_ms < ?1 AND source_key IS NULL",
        [anchored_cutoff("history", retention_days)],
    )?;
    let audit = conn.execute(
        "DELETE FROM audit WHERE ts_ms < ?1",
        [anchored_cutoff(
            "audit",
            AUDIT_RETENTION_DAYS.max(clamp_retention_days(retention_days)),
        )],
    )?;
    let capped = enforce_history_size_cap(conn, history_max_bytes())?;
    if history + audit + capped as usize > 0 {
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
    }
    Ok((history + audit) as u64 + capped)
}

/// Bytes in the WAL sidecar file (0 when absent/in-memory). The size
/// cap must see these: at a 1 MB cap the WAL alone reached 4.27 MB
/// and survived clean shutdown (R27-G G2).
fn wal_bytes(conn: &Connection) -> u64 {
    let path: Option<String> = conn
        .query_row("PRAGMA database_list", [], |r| r.get::<_, Option<String>>(2))
        .ok()
        .flatten();
    match path {
        Some(path) if !path.is_empty() => {
            std::fs::metadata(format!("{path}-wal")).map(|m| m.len()).unwrap_or(0)
        }
        _ => 0,
    }
}

/// Fold the WAL back into the main file. RESTART lets readers keep
/// their snapshot; TRUNCATE (shutdown) also shrinks the file to zero.
/// Returns true when the checkpoint completed (not busy-blocked by
/// a reader snapshot).
fn checkpoint_wal(conn: &Connection, truncate: bool) -> bool {
    let mode = if truncate { "TRUNCATE" } else { "RESTART" };
    conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|busy| busy == 0)
    .unwrap_or(false)
}

/// On-disk footprint: allocated pages (freelist included — the disk
/// pays for them) plus the WAL sidecar. The cap is a disk bound, so
/// this, not used-bytes, is what must fit; used-bytes only decides
/// whether deleting rows can help.
fn db_footprint_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    Ok(page_count.max(0) as u64 * page_size.max(0) as u64 + wal_bytes(conn))
}

/// Used bytes of the database (allocated minus freelist pages), so
/// the size check reflects live data before any vacuum runs.
fn db_used_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let freelist: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    Ok((page_count - freelist).max(0) as u64 * page_size.max(0) as u64)
}

/// Delete oldest native history rows until the database fits
/// `max_bytes`. Imported rows (`source_key` set) and audit rows are
/// never size-pruned; if they alone exceed the cap this returns
/// having deleted every native row and the stats surface shows the
/// over-cap state instead of hiding it. Batched so a huge backlog
/// does not hold one giant transaction.
fn enforce_history_size_cap(conn: &Connection, max_bytes: u64) -> rusqlite::Result<u64> {
    if max_bytes == u64::MAX {
        return Ok(0);
    }
    let mut deleted = 0u64;
    // WAL bytes count against the cap, but checkpointing reclaims
    // them without deleting history: try that first, and only prune
    // rows for main-file bytes that genuinely exceed the cap. If
    // readers pin the WAL and the main file already fits, stop —
    // deleting rows cannot shrink a pinned WAL.
    if db_footprint_bytes(conn)? > max_bytes {
        checkpoint_wal(conn, false);
    }
    let mut fts_rebuilt = false;
    let mut stalled_batches = 0u32;
    while db_used_bytes(conn)? > max_bytes {
        let used_before = db_used_bytes(conn)?;
        // Small batches + vacuum between them: one giant batch
        // overshoots the cap (deleting far more history than the
        // cap requires), and without vacuum the freed pages stay
        // allocated, so used-bytes never reflects the deletions
        // and the loop would delete every native row.
        let n = conn.execute(
            "DELETE FROM history WHERE id IN (\
                 SELECT id FROM history WHERE source_key IS NULL \
                 ORDER BY ts_ms ASC, id ASC LIMIT 100)",
            [],
        )?;
        if n == 0 {
            break;
        }
        deleted += n as u64;
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
        // FTS5 shadow tables can hold used-bytes over the cap long
        // after the rows are gone: deleting every native row then
        // still misses the cap (GAP6 G4). If batches stop shrinking
        // used-bytes, rebuild the FTS index once; if it still does
        // not shrink, stop and surface over-cap instead of eating
        // the entire history for no disk gain.
        if db_used_bytes(conn)? >= used_before {
            stalled_batches += 1;
            if !fts_rebuilt {
                fts_rebuilt = true;
                let _ = conn.execute_batch(
                    "INSERT INTO history_search(history_search) VALUES ('rebuild');",
                );
                let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
            } else if stalled_batches >= 3 {
                tracing::warn!(
                    deleted,
                    max_bytes,
                    used_bytes = db_used_bytes(conn).unwrap_or(0),
                    "history.db still over size cap but row deletion is not shrinking it (FTS/audit/imported floor); stopping size prune, over-cap state stays visible in stats"
                );
                break;
            }
        } else {
            stalled_batches = 0;
        }
    }
    if deleted > 0 {
        tracing::warn!(
            deleted,
            max_bytes,
            "history.db over size cap; oldest native rows pruned"
        );
    }
    // Freelist pages are invisible to used-bytes but not to the disk:
    // a pre-existing database created without incremental auto-vacuum
    // kept a 0.58 MB freelist inside a file already over a 1 MB cap,
    // and no amount of row deletion shrank it (G4 F6). Reclaim
    // without deleting history first; full VACUUM only when the
    // footprint still exceeds the cap the operator set, i.e. exactly
    // when they asked for the bound. Never runs under the cap.
    if db_footprint_bytes(conn)? > max_bytes {
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
        checkpoint_wal(conn, true);
        if db_footprint_bytes(conn)? > max_bytes {
            let freelist: i64 = conn
                .query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .unwrap_or(0);
            // Throttled: if a reader pins the database VACUUM
            // fails, and retrying it per writer commit batch would
            // burn CPU for no progress. Once a minute is plenty
            // for a disk bound.
            static LAST_VACUUM_MS: std::sync::OnceLock<
                Mutex<std::collections::HashMap<String, u64>>,
            > = std::sync::OnceLock::new();
            let now = now_ms() as u64;
            let db_path: String = conn
                .query_row("PRAGMA database_list", [], |r| {
                    r.get::<_, Option<String>>(2)
                })
                .ok()
                .flatten()
                .unwrap_or_default();
            let throttled = LAST_VACUUM_MS
                .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
                .lock()
                .map(|mut last| {
                    let prev = last.get(&db_path).copied().unwrap_or(0);
                    if now.saturating_sub(prev) < 60_000 {
                        true
                    } else {
                        last.insert(db_path, now);
                        false
                    }
                })
                .unwrap_or(false);
            if freelist > 0 && !throttled {
                tracing::warn!(
                    max_bytes,
                    freelist_pages = freelist,
                    "history.db footprint over cap from freelist; vacuuming to reclaim"
                );
                let _ = conn.execute_batch("VACUUM;");
                // A concurrent checkpoint/reader can report busy
                // and pin the WAL past the cap even though VACUUM
                // shrank the main file; retry briefly like flush().
                for attempt in 0..10 {
                    if checkpoint_wal(conn, true) || wal_bytes(conn) == 0 {
                        break;
                    }
                    if attempt < 9 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        }
    }
    Ok(deleted)
}

/// COMMIT, rolling back on failure. A failed COMMIT (deferred
/// constraint, busy snapshot) leaves the transaction open in
/// SQLite; returning the error with the transaction still open
/// wedges every later batch on this connection behind
/// "cannot start a transaction within a transaction" (and holds
/// the write lock meanwhile). The writer also drops/reopens the
/// connection on error, but the rollback must not depend on
/// that drop happening.
fn commit_or_rollback(conn: &Connection) -> rusqlite::Result<()> {
    match conn.execute_batch("COMMIT") {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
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
    // Boot prune anchors to the newest row when everything is older
    // than the window (clock-jump guard), so a shrunk retention
    // window reclaims nothing until the daily pass. Re-prune once
    // after the first post-boot commit: the fresh row un-anchors
    // the cutoff and the deferred rows go then, not a day later.
    // Arm only when the boot prune actually anchored (newest row
    // older than the window): otherwise first-write pruning would
    // just move the daily pass earlier for no reason.
    let mut pruned_after_first_write = !conn.as_ref().is_some_and(|c| {
        let days = retention_days.load(Ordering::Relaxed);
        let anchored = |table: &str, days: u64| {
            let newest: Option<i64> = c
                .query_row(&format!("SELECT MAX(ts_ms) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .ok()
                .flatten();
            newest.is_some_and(|newest| window_cutoff_ms(days) > newest)
        };
        anchored("history", days)
            || anchored("audit", AUDIT_RETENTION_DAYS.max(clamp_retention_days(days)))
    });
    let mut last_checkpoint = std::time::Instant::now();
    let mut batch: Vec<HistoryRecord> = Vec::with_capacity(FLUSH_EVERY_LINES);

    let commit = |conn: &mut Option<Connection>,
                  batch: &mut Vec<HistoryRecord>,
                  counters: &Counters,
                  pruned_after_first_write: &mut bool| {
        if batch.is_empty() {
            return;
        }
        if conn.is_none() {
            *conn = open_connection(&path).ok();
        }
        let result = conn.as_ref().map(|c| {
            // IMMEDIATE for the same reason as the import path: a
            // deferred transaction whose snapshot another connection
            // (audit inserts ride the store connection) commits past
            // cannot upgrade to a write — SQLITE_BUSY_SNAPSHOT drops
            // the whole batch and busy_timeout never retries it.
            // Taking the reserved lock up front lets busy_timeout
            // arbitrate instead.
            c.execute_batch("BEGIN IMMEDIATE")?;
            let inserted = (|| -> rusqlite::Result<u64> {
                let mut inserted = 0u64;
                {
                    let mut stmt = c.prepare(INSERT_HISTORY)?;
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
                            record.request_id,
                            record.is_fallback.map(|v| v as i64),
                        ])? as u64;
                    }
                }
                Ok(inserted)
            })();
            let inserted = match inserted {
                Ok(n) => {
                    commit_or_rollback(c)?;
                    n
                }
                Err(e) => {
                    let _ = c.execute_batch("ROLLBACK");
                    return Err(e);
                }
            };
            // Size cap checked per commit batch (<=64 rows), not
            // only at the daily retention pass: a runaway day must
            // not write gigabytes before the cap notices. The check
            // is three PRAGMA reads when under the cap.
            if let Ok(pruned) = enforce_history_size_cap(c, history_max_bytes()) {
                if pruned > 0 {
                    counters.pruned.fetch_add(pruned, Ordering::Relaxed);
                    let _ = c.execute_batch("PRAGMA incremental_vacuum;");
                }
            }
            if !*pruned_after_first_write {
                *pruned_after_first_write = true;
                if let Ok(n) = prune_db(c, retention_days.load(Ordering::Relaxed)) {
                    counters.pruned.fetch_add(n, Ordering::Relaxed);
                }
            }
            // Keep the WAL folded under sustained write load even
            // when no size cap is configured (G2 starvation).
            if wal_bytes(c) > 4 * 1024 * 1024 {
                checkpoint_wal(c, false);
            }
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
                            commit(&mut conn, &mut batch, &counters, &mut pruned_after_first_write);
                            if let Some(c) = conn.as_ref() {
                                checkpoint_wal(c, true);
                            }
                            let _ = ack.send(());
                        }
                        Err(_) => break,
                    }
                }
                commit(&mut conn, &mut batch, &counters, &mut pruned_after_first_write);
            }
            Ok(Msg::Flush(ack)) => {
                // Shutdown flush also folds/truncates the WAL: process
                // exit does not reliably drop the writer channel, so
                // the disconnect checkpoint alone left the sidecar.
                commit(&mut conn, &mut batch, &counters, &mut pruned_after_first_write);
                if let Some(c) = conn.as_ref() {
                    checkpoint_wal(c, true);
                }
                let _ = ack.send(());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if last_checkpoint.elapsed() >= std::time::Duration::from_secs(60) {
                    last_checkpoint = std::time::Instant::now();
                    if let Some(c) = conn.as_ref() {
                        if wal_bytes(c) > 0 {
                            checkpoint_wal(c, false);
                        }
                    }
                }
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
                commit(&mut conn, &mut batch, &counters, &mut pruned_after_first_write);
                // Clean shutdown must not leave a multi-MB WAL behind.
                if let Some(c) = conn.as_ref() {
                    checkpoint_wal(c, true);
                }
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
        "history_log_facets_v2",
        "CREATE INDEX history_log_facets_v2 \
         ON history (provider, combo, endpoint, status, stream, \
                     routed_model, model, account, requester, \
                     ts_ms, latency_ms)",
    ),
    (
        "history_ts_cursor",
        "CREATE INDEX history_ts_cursor \
         ON history (ts_ms DESC, \
                     (coalesce(source_key, boot || '-' || seq)) DESC)",
    ),
];

/// Insert imported usage rows in one transaction. Merge keeps existing
/// rows and dedupes on `source_key`; replace deletes existing history
/// rows first (audit is untouched either way). Returns
/// `(inserted, duplicates, deleted)`. Safe against the live writer:
/// WAL + busy timeout arbitrate, same as audit inserts.
///
/// Bulk path: secondary indexes and the facet/search triggers are
/// dropped inside the transaction and rebuilt before commit (a
/// crash rolls the whole thing back, indexes included), rows land
/// through one prepared statement in multi-row batches, the facet
/// aggregate is recomputed in one pass instead of 283k trigger
/// upserts, and the search index is synced from just the new rows.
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
    let mut conn = open_connection(&path)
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
    // IMMEDIATE, not deferred: this transaction reads (existing /
    // max id) before it writes, and a deferred read snapshot cannot
    // upgrade to a write if the live writer committed in between —
    // SQLite returns SQLITE_BUSY_SNAPSHOT at once and busy_timeout
    // never retries it ("database is locked" on the insert).
    // Taking the reserved lock up front makes busy_timeout arbitrate
    // instead, which is what importing into a live gateway needs.
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("history import transaction failed: {e}"))?;
    // Only defer when the batch (or a replace's delete) is big
    // enough to pay for the rebuild; small imports keep the
    // maintained-index path. Deferral drops the triggers BEFORE
    // the replace delete, so deleting 283k rows does not fire
    // per-row facet/search maintenance for rows about to vanish.
    let existing: i64 = if replace {
        tx.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .map_err(|e| format!("history import count failed: {e}"))?
    } else {
        0
    };
    let defer = records.len() >= 5_000 || existing >= 5_000;
    // Search-index sync boundary for the merge path: rows landing
    // above this id are the import's, indexed in one insert-select.
    let max_id_before: i64 = tx
        .query_row("SELECT coalesce(max(id), 0) FROM history", [], |r| r.get(0))
        .map_err(|e| format!("history import count failed: {e}"))?;
    if defer {
        let mut ddl = String::from(
            "DROP TRIGGER IF EXISTS history_log_facet_counts_ins_v1; \
             DROP TRIGGER IF EXISTS history_log_facet_counts_del_v1; \
             DROP TRIGGER IF EXISTS history_search_ins_v1; \
             DROP TRIGGER IF EXISTS history_search_del_v1; \
             DROP TRIGGER IF EXISTS history_search_upd_v1;",
        );
        for (name, _) in DEFERRED_INDEXES {
            ddl.push_str(&format!(" DROP INDEX IF EXISTS {name};"));
        }
        tx.execute_batch(&ddl)
            .map_err(|e| format!("history import index deferral failed: {e}"))?;
    }
    let deleted = if replace {
        tx.execute("DELETE FROM history", [])
            .map_err(|e| format!("history replace failed: {e}"))?
    } else {
        0
    };
    let mut inserted = 0usize;
    {
        // Multi-row VALUES batches through one prepared statement per
        // batch size: 29 columns x 200 rows = 5800 params, well under
        // SQLite's limit, and ~1400 statements for 283k rows instead
        // of 283k prepare/execute round trips.
        const BATCH: usize = 200;
        let columns = INSERT_HISTORY
            .split("VALUES")
            .next()
            .expect("insert template has VALUES")
            .trim_end();
        let placeholders = INSERT_HISTORY.matches('?').count();
        let one_row = format!("({})", vec!["?"; placeholders].join(","));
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
                        rusqlite::types::Value::Text(r.request_id.clone()),
                        r.is_fallback.map_or(
                            rusqlite::types::Value::Null,
                            |v| rusqlite::types::Value::Integer(v as i64),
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
        // Facet aggregate recomputed in one pass; search index
        // synced from the new rows only (replace: cleared and
        // rebuilt from the surviving set). Then the triggers that
        // keep both exact go back on.
        if replace {
            ddl.push_str("DELETE FROM log_facet_counts; ");
            ddl.push_str(&log_facet_counts_recompute_sql());
            ddl.push_str("; ");
        } else {
            // Merge: add only the new rows' facet counts; a full
            // recompute rescans the whole history per import.
            ddl.push_str(&log_facet_counts_delta_sql(max_id_before));
            ddl.push_str("; ");
        }
        if replace {
            ddl.push_str(&format!(
                "INSERT INTO history_search(history_search) VALUES ('delete-all'); \
                 INSERT INTO history_search(rowid, {HISTORY_SEARCH_COLUMNS}) \
                 SELECT id, {HISTORY_SEARCH_COLUMNS} FROM history; "
            ));
        } else {
            ddl.push_str(&format!(
                "INSERT INTO history_search(rowid, {HISTORY_SEARCH_COLUMNS}) \
                 SELECT id, {HISTORY_SEARCH_COLUMNS} FROM history \
                 WHERE id > {max_id_before}; "
            ));
        }
        ddl.push_str(&log_facet_count_triggers_sql());
        ddl.push_str(&history_search_triggers_sql());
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
    let tmp = data_dir.join(format!(
        ".history-snapshot-{}-{}-{}.tmp",
        std::process::id(),
        now_ms(),
        crate::server::security::random_id(8)
    ));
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
    crate::write_atomic_private(&data_dir.join(PENDING_RESTORE_FILE), bytes)
}

/// Stage deletion of the live database for the next boot: a
/// complete full backup with no snapshot means the source had no
/// history database, so restoring it must not keep this host's.
/// An empty pending file is the tombstone (staging is an atomic
/// rename, so an empty pending file is never a torn snapshot).
pub fn stage_pending_deletion(data_dir: &Path) -> std::io::Result<()> {
    crate::write_atomic_private(&data_dir.join(PENDING_RESTORE_FILE), &[])
}

fn apply_pending_restore(dir: &Path) {
    let pending = dir.join(PENDING_RESTORE_FILE);
    let Ok(meta) = std::fs::metadata(&pending) else {
        return;
    };
    if !meta.is_file() {
        // A FIFO reports len 0, which the tombstone branch below
        // would read as staged deletion of the live database, and
        // reading it would block forever. Reject it like an
        // invalid snapshot: moved aside, live database kept.
        let rejected = dir.join(format!(
            "history.db.restore-rejected-{}",
            now_ms()
        ));
        tracing::warn!(
            rejected = %rejected.display(),
            "staged history.db restore is not a regular file; keeping live database"
        );
        let _ = std::fs::rename(&pending, &rejected);
        return;
    }
    if meta.len() == 0 {
        // Staged deletion (complete full backup whose source had
        // no database): remove the live database and its sidecars
        // pre-open, then the tombstone itself.
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.join(format!("{DB_FILE}{suffix}")));
        }
        let _ = std::fs::remove_file(&pending);
        tracing::info!("staged history.db deletion applied");
        return;
    }
    let valid = crate::read_regular_file(&pending)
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
    // The live -wal/-shm must not pair with the restored database, but
    // deleting them before the swap is not atomic either: if the rename
    // then fails, the "kept" live database has lost its uncheckpointed
    // WAL, and a failed delete would pair the old WAL with the new
    // database. Move the sidecars aside first, put them back if the
    // swap fails, and delete them only once it has succeeded.
    let mut asides: Vec<(PathBuf, PathBuf)> = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let sidecar = dir.join(format!("{DB_FILE}{suffix}"));
        if !sidecar.exists() && sidecar.symlink_metadata().is_err() {
            continue;
        }
        let aside = dir.join(format!(
            "{DB_FILE}{suffix}.restore-aside-{}-{}-{}",
            std::process::id(),
            now_ms(),
            crate::server::security::random_id(8)
        ));
        if let Err(e) = std::fs::rename(&sidecar, &aside) {
            for (original, moved) in asides.iter().rev() {
                let _ = std::fs::rename(moved, original);
            }
            tracing::warn!(
                error = %e,
                "staged history.db restore could not set aside live sidecars; keeping live database"
            );
            return;
        }
        asides.push((sidecar, aside));
    }
    match std::fs::rename(&pending, dir.join(DB_FILE)) {
        Ok(()) => {
            for (_, aside) in &asides {
                let _ = std::fs::remove_file(aside);
            }
            let _ = crate::set_file_mode_600(&dir.join(DB_FILE));
            #[cfg(unix)]
            if let Ok(dir_file) = std::fs::File::open(dir) {
                let _ = dir_file.sync_all();
            }
            tracing::info!("staged history.db restore applied");
        }
        Err(e) => {
            for (original, moved) in asides.iter().rev() {
                let _ = std::fs::rename(moved, original);
            }
            tracing::warn!(
                error = %e,
                "staged history.db restore could not be applied; keeping live database"
            );
        }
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
    // Armed when a day-open prune anchors to the newest old file
    // (boot/idle gap): that prune runs before today's file exists,
    // so deferred files would otherwise wait for the next rollover.
    // Re-prune after the first successful write instead, mirroring
    // the SQLite writer's pruned_after_first_write. Stays armed
    // across failed writes; only a landed record un-anchors.
    let mut reprune_after_write = false;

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
                    match prune_report(
                        &dir,
                        retention_days.load(Ordering::Relaxed),
                        !crate::read_only_mode(),
                    ) {
                        Ok((n, anchored)) => {
                            counters.pruned.fetch_add(n, Ordering::Relaxed);
                            reprune_after_write = anchored;
                        }
                        // Anchor state unknown; one retry after the
                        // write lands is cheap and may succeed.
                        Err(_) => reprune_after_write = true,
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
                    if reprune_after_write {
                        reprune_after_write = false;
                        // Today's file now holds a real record, so
                        // newest is current and the deferred files
                        // from the anchored prune go now.
                        if let Ok(n) = prune(
                            &dir,
                            retention_days.load(Ordering::Relaxed),
                            !crate::read_only_mode(),
                        ) {
                            counters.pruned.fetch_add(n, Ordering::Relaxed);
                        }
                    }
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
    if path.symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "history day file is a symlink; refusing to follow",
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&path)?;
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
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(&file) {
            let _ = crate::set_file_mode_600(&file);
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Newest `limit` audit entries from legacy day files, newest first,
/// plus how many day files the retention prune removed (the caller
/// counts them; discarding the number hid audit pruning from stats).
/// Prunes files past the audit window first, as the old boot load did.
fn load_audit_jsonl(
    dir: &Path,
    limit: usize,
    retention_days: u64,
    allow_delete: bool,
) -> (Vec<AuditEntry>, u64) {
    let pruned = prune(dir, retention_days, allow_delete).unwrap_or(0);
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
        if let Ok(text) = crate::read_regular_file_to_string(&file) {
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
    (out.into_iter().rev().collect(), pruned)
}

/// Delete `*.jsonl` files whose day key is older than `retention_days`.
/// Works on the filename's date rather than mtime so a restored or copied
/// file expires on its real age. `allow_delete == false` (read-only
/// mode) deletes nothing and does not touch the directory.
pub fn prune(dir: &Path, retention_days: u64, allow_delete: bool) -> std::io::Result<u64> {
    prune_report(dir, retention_days, allow_delete).map(|(removed, _)| removed)
}

/// [`prune`] plus whether the clock-jump anchor fired, so the JSONL
/// writer can arm its re-prune-after-first-write (the day-open prune
/// runs before today's file exists).
fn prune_report(
    dir: &Path,
    retention_days: u64,
    allow_delete: bool,
) -> std::io::Result<(u64, bool)> {
    if !allow_delete {
        return Ok((0, false));
    }
    let today = day_key(now_ms());
    let Some(today_days) = parse_day_key(&today) else {
        return Ok((0, false));
    };
    prune_at(dir, retention_days, today_days, allow_delete)
}

/// [`prune`] against a fixed `today_days` (days since epoch), so the
/// clock-jump anchor is testable without mocking the wall clock.
/// Returns `(removed, anchored)`.
fn prune_at(
    dir: &Path,
    retention_days: u64,
    today_days: i64,
    allow_delete: bool,
) -> std::io::Result<(u64, bool)> {
    if !allow_delete {
        return Ok((0, false));
    }
    let retention = clamp_retention_days(retention_days) as i64;
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, false)),
        Err(e) => return Err(e),
    };
    let mut files: Vec<(PathBuf, i64, bool)> = Vec::new();
    for entry in entries.flatten() {
        // Only regular files are day files: a directory or symlink
        // wearing a day-file name must neither vote for `newest`
        // (defeating the anchor below) nor be deleted. DirEntry
        // file_type does not follow symlinks.
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Some(file_days) = parse_day_key(stem) else {
            continue;
        };
        // A real day file holds at least one record line. Metadata
        // is read only after the file_type check above, so a
        // symlink is still never followed; a metadata error counts
        // as empty (non-voting), the safe direction.
        let non_empty = entry.metadata().is_ok_and(|m| m.len() > 0);
        files.push((entry.path(), file_days, non_empty));
    }
    // Future-dated files are never deleted, but they must not vote
    // for `newest` either: one stray future file beside real files
    // older than the window would suppress the anchor and wipe
    // every real file in one pass. All-future deletes nothing.
    // Empty files must not vote either: a today file created by a
    // failed write, or a stray empty file named today, is not
    // evidence the clock is right, and letting it vote would wipe
    // every deferred real file with no record ever landed. Empty
    // expired files stay deletion candidates below once a
    // non-empty newest exists.
    let Some(newest) = files
        .iter()
        .filter(|(_, days, non_empty)| *non_empty && *days <= today_days)
        .map(|(_, days, _)| *days)
        .max()
    else {
        // No non-empty file at or before today. If empty day files
        // exist there, report anchored so the writer re-prunes
        // after its first landed write (which makes today vote and
        // reclaims the empties); delete nothing now. No day files,
        // or only future ones, defers nothing.
        let anchored = files.iter().any(|(_, days, _)| *days <= today_days);
        return Ok((0, anchored));
    };
    // Clock-jump guard, mirroring `prune_db`: when wall time is so far
    // ahead of the newest day file that every file would be deleted,
    // anchor the window to the newest file instead, so a forward
    // clock jump (or a long idle gap) cannot wipe the whole history
    // in one pass. Retention then runs from last activity; the
    // history writer re-prunes after its next successful write, and
    // other callers' deferred files go on their next prune once a
    // fresh day file exists. Logged, not silent, as in prune_db.
    let anchored = today_days.saturating_sub(newest) >= retention;
    let effective_today = if anchored {
        tracing::info!(
            dir = %dir.display(),
            retention_days = retention,
            newest_day = newest,
            today_days,
            "retention prune anchored to newest day file (all files older than window); full prune after next write or prune trigger"
        );
        newest
    } else {
        today_days
    };
    let mut removed = 0u64;
    for (path, file_days, _) in files {
        // Keep the retention window inclusive of the effective today.
        if effective_today.saturating_sub(file_days) >= retention
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    Ok((removed, anchored))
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
        let Ok(text) = crate::read_regular_file_to_string(&entry.path()) else {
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
    crate::time::civil_from_days(z)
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
    // Caller (parse_day_key) validates m in 1..=12, d in 1..=31.
    crate::time::days_from_civil(y, m as u32, d as u32)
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
    crate::time::now_ms_u128()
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
            is_fallback: None,
            request_id: String::new(),
        }
    }

    fn audit_entry(ts_ms: u128, action: &str, ok: bool) -> AuditEntry {
        AuditEntry {
            ts_ms,
            action: action.into(),
            detail: format!("detail for {action}"),
            ok,
            actor: String::new(),
            ip: String::new(),
            request_id: String::new(),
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

    /// A COMMIT that fails (deferred FK violation surfaces only
    /// at COMMIT) must not leave the transaction open: the next
    /// batch on the same connection has to be able to BEGIN.
    #[test]
    fn failed_commit_rolls_back_instead_of_wedging() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (pid INTEGER REFERENCES parent(id)
                 DEFERRABLE INITIALLY DEFERRED);",
        )
        .unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn.execute("INSERT INTO child VALUES (999)", []).unwrap();
        assert!(commit_or_rollback(&conn).is_err());
        assert!(conn.is_autocommit(), "transaction left open after failed COMMIT");
        // The connection is usable for the next batch.
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn.execute("INSERT INTO parent VALUES (999)", []).unwrap();
        conn.execute("INSERT INTO child VALUES (999)", []).unwrap();
        commit_or_rollback(&conn).unwrap();
        assert!(conn.is_autocommit());
    }

    #[test]
    fn analytics_snapshot_groups_and_tail_are_exact() {
        let dir = tempfile::tempdir().unwrap();
        let writer = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        let records: Vec<HistoryRecord> = [
            (now - 60_000, 200, 10, 5),
            (now - 50_000, 200, 20, 5),
            (now - 40_000, 429, 30, 0),
            (now - 10 * 86_400_000, 200, 40, 5),
        ]
        .iter()
        .enumerate()
        .map(|(seq, (ts, status, prompt, completion))| {
            HistoryRecord::from_entry(&entry(*ts, *status, *prompt, *completion), seq as u64, 7)
        })
        .collect();
        let (inserted, _, _) = import_history_rows(dir.path(), &records, false).unwrap();
        assert_eq!(inserted, 4);
        let (groups, tail) = writer
            .analytics_snapshot(36_500, None, Some(now - 120_000), 100)
            .expect("sqlite snapshot");
        assert_eq!(groups.iter().map(|g| g.requests).sum::<u64>(), 4);
        assert_eq!(groups.iter().map(|g| g.prompt_tokens).sum::<u64>(), 100);
        assert_eq!(groups.iter().map(|g| g.completion_tokens).sum::<u64>(), 15);
        assert!(groups.iter().all(|g| g.provider == "prov" && g.served_model == "prov/deep"));
        assert_eq!(groups.iter().filter(|g| g.status == 429).map(|g| g.requests).sum::<u64>(), 1);
        assert_eq!(tail.len(), 3);
        let cutoff = now - 86_400_000;
        let (groups, _) = writer
            .analytics_snapshot(36_500, Some(cutoff), None, 0)
            .expect("sqlite snapshot");
        assert_eq!(groups.iter().map(|g| g.requests).sum::<u64>(), 3);
        assert!(writer
            .analytics_snapshot(36_500, None, Some(now - 120_000), 2)
            .is_none());
    }

    #[test]
    fn import_into_a_live_database_survives_concurrent_commits() {
        // Regression: the import transaction read before writing
        // under a deferred BEGIN, so a commit from another
        // connection in between made the insert fail at once with
        // SQLITE_BUSY_SNAPSHOT ("database is locked"), which
        // busy_timeout does not retry. Hammer the database with
        // short write transactions while importing repeatedly;
        // every import must land.
        let dir = tempfile::tempdir().unwrap();
        let _writer = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hammer = {
            let path = dir.path().join(DB_FILE);
            let stop = stop.clone();
            std::thread::spawn(move || {
                let conn = open_connection(&path).unwrap();
                let mut seq = 0i64;
                while !stop.load(Ordering::Relaxed) {
                    seq += 1;
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO history (v, seq, boot, ts_ms, model) \
                         VALUES (1, ?1, 99, ?2, 'hammer')",
                        rusqlite::params![seq, now_ms() as i64],
                    );
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            })
        };
        let now = now_ms();
        for round in 0..30u64 {
            let records: Vec<HistoryRecord> = (0..4u64)
                .map(|seq| {
                    HistoryRecord::from_entry(
                        &entry(now - 60_000, 200, 10, 5),
                        round * 4 + seq,
                        7,
                    )
                })
                .collect();
            let (inserted, _, _) = import_history_rows(dir.path(), &records, false)
                .unwrap_or_else(|e| panic!("import round {round} failed: {e}"));
            assert_eq!(inserted, 4, "round {round}");
        }
        stop.store(true, Ordering::Relaxed);
        hammer.join().unwrap();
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
    fn is_fallback_persists_true_false_and_unknown_distinctly() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        for (i, verdict) in [Some(true), Some(false), None].into_iter().enumerate() {
            let mut e = entry(now_ms() + i as u128, 200, 1, 1);
            e.is_fallback = verdict;
            w.record(&e);
        }
        w.flush();
        let recs = w.recent(3);
        let verdicts: Vec<Option<bool>> = recs.iter().map(|r| r.is_fallback).collect();
        assert_eq!(verdicts, vec![Some(true), Some(false), None]);
        // Unknown is absent on the wire, never a fabricated false; a
        // legacy row without the field deserializes as unknown.
        let unknown = serde_json::to_value(&recs[2]).unwrap();
        assert!(unknown.get("is_fallback").is_none(), "{unknown}");
        let legacy: HistoryRecord =
            serde_json::from_value(unknown).unwrap();
        assert_eq!(legacy.is_fallback, None);
        assert_eq!(recs[0].to_entry().is_fallback, Some(true));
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
        assert_eq!(cache, -1024, "1 MB page cache cap");
        let journal_limit: i64 = conn
            .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal_limit, 8_388_608, "WAL bounded at 8 MB (G2)");
        let autocheckpoint: i64 = conn
            .query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))
            .unwrap();
        assert_eq!(autocheckpoint, 256);
    }

    #[test]
    fn r30f_journal_limit_never_exceeds_finite_history_cap() {
        // Numeric oracle from the report: 1 MB cap -> 1 MB WAL bound,
        // not the fixed 8 MB; unlimited/default keep 8 MB.
        assert_eq!(journal_size_limit_bytes(1024 * 1024), 1024 * 1024);
        assert_eq!(journal_size_limit_bytes(u64::MAX), 8 * 1024 * 1024);
        assert_eq!(
            journal_size_limit_bytes(DEFAULT_HISTORY_MAX_BYTES),
            8 * 1024 * 1024
        );
        assert_eq!(journal_size_limit_bytes(1024), 64 * 1024);
    }

    #[test]
    fn wal_checkpoint_truncates_sidecar_and_cap_counts_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE);
        let conn = open_connection(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE t (x TEXT); BEGIN;
             INSERT INTO t VALUES (hex(randomblob(50000)));
             COMMIT;",
        )
        .unwrap();
        // journal_size_limit applies on checkpoint/reset; an explicit
        // TRUNCATE checkpoint must shrink the sidecar to zero.
        checkpoint_wal(&conn, true);
        assert_eq!(wal_bytes(&conn), 0, "WAL truncated on checkpoint");
        // Cap accounting: a fresh WAL is visible to wal_bytes.
        conn.execute_batch(
            "BEGIN; INSERT INTO t VALUES (hex(randomblob(50000))); COMMIT;",
        )
        .unwrap();
        assert!(wal_bytes(&conn) > 0, "uncheckpointed WAL is counted");
    }

    #[test]
    fn b2g4_invalid_history_max_mb_warns_and_falls_back() {
        // Reporter matrix: abc / -5 / 0.5 / empty / huge. Empty is
        // unset; 0 is documented unlimited; the rest must not be
        // indistinguishable from a working cap.
        assert_eq!(parse_history_max_mb(None), DEFAULT_HISTORY_MAX_BYTES);
        assert_eq!(parse_history_max_mb(Some("")), DEFAULT_HISTORY_MAX_BYTES);
        assert_eq!(parse_history_max_mb(Some("  ")), DEFAULT_HISTORY_MAX_BYTES);
        assert_eq!(parse_history_max_mb(Some("0")), u64::MAX);
        assert_eq!(parse_history_max_mb(Some("1")), 1024 * 1024);
        for bad in ["abc", "-5", "0.5", "1MB"] {
            assert_eq!(
                parse_history_max_mb(Some(bad)),
                DEFAULT_HISTORY_MAX_BYTES,
                "{bad}"
            );
        }
        // Huge-but-representable stays a huge cap; overflow
        // saturates to unlimited, never wraps to a tiny cap that
        // would prune the whole history.
        assert_eq!(
            parse_history_max_mb(Some("999999999999")),
            999_999_999_999u64 * 1024 * 1024
        );
        assert_eq!(parse_history_max_mb(Some("99999999999999")), u64::MAX);
    }

    #[test]
    fn b2g4_cap_reclaims_freelist_of_preexisting_db_without_deleting_rows() {
        // Pre-existing database: created by a build/connection with
        // auto_vacuum off, so deletions strand freelist pages inside
        // a file over the cap (reporter: 1.21 MB file, 142 freelist
        // pages, 1 MB cap). Reclaim must shrink the footprint to the
        // cap while keeping every live row.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE);
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        for i in 0..40u64 {
            w.record(&entry(now_ms(), 200, i, 1));
        }
        w.flush();
        drop(w);
        // Strand freelist: bulk-insert then delete on a raw
        // connection with auto_vacuum forced off, mimicking the
        // pre-existing file. History rows stay.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA auto_vacuum = NONE;
             CREATE TABLE filler (x TEXT);
             INSERT INTO filler SELECT hex(randomblob(4000)) FROM pragma_page_count LIMIT 1;",
        )
        .unwrap();
        for _ in 0..300 {
            conn.execute("INSERT INTO filler VALUES (hex(randomblob(4000)))", [])
                .unwrap();
        }
        conn.execute_batch("DROP TABLE filler;").unwrap();
        let freelist: i64 = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap();
        assert!(freelist > 100, "freelist stranded: {freelist}");
        let cap = 256 * 1024u64;
        assert!(db_footprint_bytes(&conn).unwrap() > cap);
        let deleted = enforce_history_size_cap(&conn, cap).unwrap();
        assert_eq!(deleted, 0, "reclaim must not delete live history");
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 40, "all rows kept");
        assert!(
            db_footprint_bytes(&conn).unwrap() <= cap,
            "footprint {} must fit cap {cap}",
            db_footprint_bytes(&conn).unwrap()
        );
    }

    #[test]
    fn b2g4_crash_wal_replays_and_shutdown_flush_leaves_no_wal() {
        // Kill-9 simulation: copy db+wal while the writer connection
        // is still open (no checkpoint, no clean close) and open the
        // copy — committed rows must replay from the WAL intact.
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        for i in 0..10u64 {
            w.record(&entry(now_ms(), 200, i, 1));
        }
        // Wait for commit without flush-checkpoint: poll stats.
        for _ in 0..100 {
            if w.stats().written >= 10 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(w.stats().written, 10);
        let crash = tempfile::tempdir().unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let src = dir.path().join(format!("{DB_FILE}{suffix}"));
            if src.exists() {
                std::fs::copy(&src, crash.path().join(format!("{DB_FILE}{suffix}"))).unwrap();
            }
        }
        let conn = Connection::open(crash.path().join(DB_FILE)).unwrap();
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 10, "WAL replay keeps committed rows");
        drop(conn);
        // Clean shutdown path: flush must leave no WAL bytes behind.
        w.flush();
        let wal = dir.path().join(format!("{DB_FILE}-wal"));
        let wal_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert_eq!(wal_len, 0, "shutdown checkpoint truncates WAL");
    }

    #[test]
    fn b2g4_retention_prunes_after_first_write_when_boot_anchored() {
        // Reporter: all rows 40d old, restart with retention 1d,
        // rows survived boot + chats. Boot anchor (clock-jump
        // guard) defers; the first post-boot write must un-anchor
        // and prune, without waiting for the daily pass.
        let dir = tempfile::tempdir().unwrap();
        let old = now_ms() - 40 * 86_400_000;
        {
            let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
            for i in 0..5u64 {
                w.record(&entry(old, 200, i, 1));
            }
            w.flush();
        }
        // Writer thread may still hold the db briefly; start is
        // WAL-concurrent, so restarting immediately is safe.
        let w = HistoryWriter::start(dir.path().to_path_buf(), 1);
        w.record(&entry(now_ms(), 200, 99, 1));
        w.flush();
        let store = w.store.as_ref().unwrap();
        let conn = store.conn.lock().unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "only the fresh row survives retention=1d");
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
                e.routed_model =
                    Some(format!("provider-{}/model-{}", i % 120, i % 400));
                e.requester = Some(format!("key-{}", i % 40));
                let mut record = HistoryRecord::from_entry(&e, i, 7);
                record.source_key = Some(format!("ts-import:perf-{i}"));
                record
            })
            .collect();
        for chunk in records.chunks(50_000) {
            import_history_rows(dir.path(), chunk, false).unwrap();
        }
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        // Deep cursor ~200k rows into the set: keyset cost must not
        // grow with depth the way offset+limit fetching did.
        let deep = LogCursor {
            ts_ms: now - 200_000_000,
            id: "ts-import:perf-83166".into(),
        };
        for (label, filter, cursor) in [
            ("unfiltered", LogFilter::default(), None),
            ("provider", LogFilter { providers: vec!["provider-7".into()], ..Default::default() }, None),
            ("errors", LogFilter { errors_only: true, ..Default::default() }, None),
            ("q-fts", LogFilter { q: Some("provider-7".into()), ..Default::default() }, None),
            ("multi-facet", LogFilter {
                providers: vec!["provider-7".into()],
                combos: vec!["combo-7".into()],
                accounts: vec!["acct-7".into()],
                ..Default::default()
            }, None),
            ("model-exact", LogFilter {
                models_exact: vec!["provider-7/model-7".into()],
                ..Default::default()
            }, None),
            ("api-key", LogFilter { requesters: vec!["key-3".into()], ..Default::default() }, None),
            ("deep-cursor", LogFilter::default(), Some(&deep)),
        ] {
            let started = std::time::Instant::now();
            let page = w
                .logs_page(&filter, None, 100, cursor)
                .expect("sqlite logs page");
            let elapsed = started.elapsed();
            println!("logs_page {label}: total={} rows={} in {elapsed:?}", page.total, page.rows.len());
            assert_eq!(page.rows.len(), 100, "{label}");
            if let Some(cursor) = cursor {
                assert!(
                    page.rows.iter().all(|r| cursor.is_after(r.ts_ms, &r.row_id())),
                    "cursor page is strictly after the cursor"
                );
            }
            // Every facet dimension sums to its exclude-own set; the
            // unfiltered page's facets sum to the total exactly.
            if label == "unfiltered" {
                for (dim, values) in &page.facets {
                    assert_eq!(
                        values.iter().map(|(_, c)| c).sum::<u64>() as usize,
                        page.total,
                        "{dim} facet sums to total"
                    );
                }
            }
            assert!(elapsed < std::time::Duration::from_millis(500), "{label} took {elapsed:?}");
        }
    }

    #[test]
    fn corrupt_database_is_quarantined_and_restarts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DB_FILE), b"not a database at all").unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        // Not a SQLite file at all: quarantined (bytes preserved)
        // and a fresh database starts, instead of JSONL fallback on
        // every boot forever.
        assert_eq!(w.backend(), Backend::Sqlite);
        assert_eq!(w.stats().backend, "sqlite");
        let quarantined = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(quarantined, "corrupt history.db must be quarantined");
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
    fn malformed_sqlite_history_is_quarantined_and_restarts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 3, 4));
        w.flush();
        drop(w);
        let db = dir.path().join(DB_FILE);
        let mut bytes = std::fs::read(&db).unwrap();
        assert!(bytes.len() > 4096);
        bytes.truncate(4096);
        std::fs::write(&db, &bytes).unwrap();
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.path().join(format!("{DB_FILE}{suffix}")));
        }
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Sqlite);
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".corrupt-")));
        w.record(&entry(now_ms(), 200, 5, 6));
        w.flush();
        assert_eq!(w.recent(2).len(), 1);
    }

    #[test]
    fn foreign_schema_history_is_quarantined_not_adopted() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = Connection::open(dir.path().join(DB_FILE)).unwrap();
            conn.execute_batch("CREATE TABLE someone_elses (id INTEGER); INSERT INTO someone_elses VALUES (1);")
                .unwrap();
        }
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w.backend(), Backend::Sqlite);
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".corrupt-")));
        let conn = Connection::open(dir.path().join(DB_FILE)).unwrap();
        let foreign: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='someone_elses'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(foreign, 0);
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
                None,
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
    fn logs_templated_facet_filter_excludes_videos_generations() {
        // Legacy raw-id rows: the templated facet value selects the
        // per-id rows only -- not the literal videos/generations
        // route (its own bucket) and not case-variant labels the
        // ring predicate would never bucket under the template.
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        for (i, (endpoint, routed)) in [
            ("/v1/videos/vid-1", "prov/videos/vid-1"),
            ("/v1/videos/generations", "prov/videos/generations"),
            ("/V1/VIDEOS/VID-2", "prov/videos/VID-2"),
            ("/v1/files/file-1/content", "prov/files/file-1/content"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = entry(now + i as u128, 200, 1, 1);
            e.endpoint = endpoint.into();
            e.routed_model = Some(routed.into());
            w.record(&e);
        }
        w.flush();
        for (label, filter, want) in [
            (
                "endpoint template",
                LogFilter {
                    endpoints: vec!["/v1/videos/{id}".into()],
                    ..Default::default()
                },
                1,
            ),
            (
                "model template",
                LogFilter {
                    models_exact: vec!["prov/videos/{id}".into()],
                    ..Default::default()
                },
                2,
            ),
            (
                "generations exact",
                LogFilter {
                    endpoints: vec!["/v1/videos/generations".into()],
                    ..Default::default()
                },
                1,
            ),
            (
                "files content template",
                LogFilter {
                    endpoints: vec!["/v1/files/{id}/content".into()],
                    ..Default::default()
                },
                1,
            ),
        ] {
            let page = w
                .logs_page(&filter, None, 10, None)
                .expect("sqlite logs page");
            assert_eq!(page.total, want, "{label}");
        }
    }

    #[test]
    fn logs_cursor_pages_without_overlap_and_new_facets_count() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        let now = now_ms();
        for (i, (provider, routed, account, key)) in [
            ("alpha", "alpha/deep", "acct-a", "key-a"),
            ("alpha", "alpha/fast", "acct-b", "key-a"),
            ("beta", "beta/deep", "acct-a", "key-b"),
            ("beta", "beta/fast", "acct-b", "key-b"),
            ("beta", "beta/deep", "acct-a", "key-a"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = entry(now + i as u128, 200, 1, 1);
            e.provider = Some(provider.into());
            e.routed_model = Some(routed.into());
            e.account = Some(account.into());
            e.requester = Some(key.into());
            w.record(&e);
        }
        w.flush();
        // Keyset pages: fetch is the page size at any depth, pages
        // partition the set newest-first with no overlap or gap.
        let mut seen: Vec<String> = Vec::new();
        let mut cursor: Option<LogCursor> = None;
        for _ in 0..3 {
            let page = w
                .logs_page(&LogFilter::default(), None, 2, cursor.as_ref())
                .expect("sqlite logs page");
            assert_eq!(page.total, 5, "total describes the whole set");
            seen.extend(page.rows.iter().map(|r| r.row_id()));
            cursor = page.rows.last().map(|r| {
                let c = LogCursor { ts_ms: r.ts_ms, id: r.row_id() };
                LogCursor::decode(&c.encode()).expect("cursor round-trips")
            });
        }
        assert_eq!(seen.len(), 5);
        let unique: std::collections::HashSet<&String> = seen.iter().collect();
        assert_eq!(unique.len(), 5, "no row repeats across cursor pages");
        assert!(LogCursor::decode("v1.nope.00").is_none());
        assert!(LogCursor::decode("garbage").is_none());

        // Model/account/api-key facets, exclude-own-dimension: the
        // account facet still shows acct-b under account=acct-a.
        let page = w
            .logs_page(
                &LogFilter { accounts: vec!["acct-a".into()], ..Default::default() },
                None,
                10,
                None,
            )
            .expect("sqlite logs page");
        assert_eq!(page.total, 3);
        let facet = |dim: &str| {
            let mut values = page
                .facets
                .iter()
                .find(|(d, _)| *d == dim)
                .unwrap()
                .1
                .clone();
            values.sort();
            values
        };
        assert_eq!(
            facet("account"),
            vec![("acct-a".to_string(), 3), ("acct-b".to_string(), 2)]
        );
        assert_eq!(
            facet("model"),
            vec![("alpha/deep".to_string(), 1), ("beta/deep".to_string(), 2)],
            "model facet is the routed model under the other filters"
        );
        assert_eq!(
            facet("api_key"),
            vec![("key-a".to_string(), 2), ("key-b".to_string(), 1)]
        );
        // Exact model + api-key filters select through the same dims.
        let page = w
            .logs_page(
                &LogFilter {
                    models_exact: vec!["beta/deep".into()],
                    requesters: vec!["key-a".into()],
                    ..Default::default()
                },
                None,
                10,
                None,
            )
            .expect("sqlite logs page");
        assert_eq!(page.total, 1);
        // Trigram search: substring + token-AND across fields.
        for (label, filter, want) in [
            ("q substring", LogFilter { q: Some("deep".into()), ..Default::default() }, 3),
            ("q token-and", LogFilter { q: Some("beta deep".into()), ..Default::default() }, 2),
            ("model substring", LogFilter { model: Some("fast".into()), ..Default::default() }, 2),
            ("q status", LogFilter { q: Some("200".into()), ..Default::default() }, 5),
        ] {
            let page = w.logs_page(&filter, None, 10, None).expect("sqlite logs page");
            assert_eq!(page.total, want, "{label}");
        }
    }

    #[test]
    fn logs_queries_use_cursor_search_and_facet_indexes() {
        // EXPLAIN assertions (the perf gate covers scale): keyset
        // paging rides history_ts_cursor, substring search rides
        // the FTS index, and the facet pass is covering-index only.
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        for i in 0..20u64 {
            let record =
                HistoryRecord::from_entry(&entry(1_000 + i as u128, 200, 1, 1), i, 7);
            insert_history(&conn, &record).unwrap();
        }
        let plan = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap().join(" | ")
        };
        let cursor_plan = plan(&format!(
            "SELECT * FROM history \
             WHERE (ts_ms, {LOG_ROW_ID_EXPR}) < (1010, '7-10') \
             ORDER BY ts_ms DESC, {LOG_ROW_ID_EXPR} DESC LIMIT 5"
        ));
        assert!(cursor_plan.contains("history_ts_cursor"), "{cursor_plan}");
        let search_plan = plan(
            "SELECT * FROM history WHERE id IN \
             (SELECT rowid FROM history_search \
              WHERE history_search MATCH '\"deep\"')",
        );
        assert!(search_plan.contains("history_search"), "{search_plan}");
        let facet_plan = plan(
            "SELECT provider, combo, endpoint, status, stream, \
                    routed_model, model, account, requester \
             FROM history INDEXED BY history_log_facets_v2 \
             WHERE ts_ms <= 2000",
        );
        assert!(facet_plan.contains("history_log_facets_v2"), "{facet_plan}");
        assert!(facet_plan.contains("COVERING INDEX"), "{facet_plan}");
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
    fn size_cap_prunes_oldest_native_rows_and_spares_imported() {
        // Soak regression: time retention alone let history.db grow
        // ~0.93 KB/request without bound inside the window. The size
        // cap must delete oldest native rows until the DB fits, and
        // must never size-prune imported rows.
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 3650);
        let now = now_ms();
        for i in 0..600u128 {
            let mut e = entry(now + i, 200, i as u64, 1);
            // Fat rows so 600 of them exceed a small cap decisively.
            e.model = format!("model-{i}-{}", "x".repeat(512));
            w.record(&e);
        }
        w.flush();
        let conn = Connection::open(dir.path().join(DB_FILE)).unwrap();
        // One imported row, oldest of all: exempt from size pruning.
        conn.execute(
            "INSERT INTO history (v, seq, boot, ts_ms, model, status, source_key) VALUES (1, 0, 0, ?1, 'imported', 200, 'k1')",
            [1i64],
        )
        .unwrap();
        let before = db_used_bytes(&conn).unwrap();
        // Three quarters, not a third: schema + index overhead and
        // partially filled B-tree pages (deleting by age scatters
        // across every index) are a fixed floor the cap cannot go
        // below at this scale; at production scale (4 GiB) that
        // floor is noise and pages free proportionally.
        let cap = before * 3 / 4;
        let deleted = enforce_history_size_cap(&conn, cap).unwrap();
        assert!(deleted > 0, "cap must prune native rows");
        let after = db_used_bytes(&conn).unwrap();
        assert!(
            after <= cap,
            "db must fit the cap after pruning: before={before} cap={cap} after={after} deleted={deleted}"
        );
        let imported: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM history WHERE source_key = 'k1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(imported, 1, "imported row survives size pruning");
        // Newest native rows survive; the oldest are the ones gone.
        let newest: i64 = conn
            .query_row("SELECT MAX(prompt_tokens) FROM history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(newest, 599);
        let oldest_native: i64 = conn
            .query_row(
                "SELECT MIN(prompt_tokens) FROM history WHERE source_key IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(oldest_native > 0, "oldest native rows pruned first");
        // Stats surface the cap and current size.
        let stats = w.stats();
        assert!(stats.db_bytes > 0);
        assert_eq!(stats.max_bytes, history_max_bytes());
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

    #[cfg(unix)]
    #[test]
    fn fifo_pending_restore_is_rejected_not_a_deletion_tombstone() {
        // A FIFO reports len 0: without the regular-file guard it
        // would be read as staged deletion and wipe the live db.
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 7, 8));
        w.flush();
        drop(w);
        let pending = dir.path().join(PENDING_RESTORE_FILE);
        assert!(std::process::Command::new("mkfifo")
            .arg(&pending)
            .status()
            .unwrap()
            .success());
        let w2 = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert_eq!(w2.backend(), Backend::Sqlite);
        assert_eq!(w2.recent(2).len(), 1, "live database kept");
        assert!(!pending.exists());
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

    #[cfg(unix)]
    #[test]
    fn fifo_history_db_is_not_opened_for_quarantine_check() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(DB_FILE);
        assert!(std::process::Command::new("mkfifo")
            .arg(&db)
            .status()
            .unwrap()
            .success());
        assert!(!quarantine_non_sqlite_history_db(dir.path()));
        assert!(std::fs::symlink_metadata(&db).is_ok());
    }

    #[test]
    fn failed_pending_restore_keeps_live_wal_and_shm() {
        // A directory where history.db belongs makes the swap rename
        // fail. The live -wal/-shm must survive that failure (they hold
        // uncheckpointed transactions), the staged file must stay for
        // the next boot, and no aside files may be left behind.
        let source = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(source.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 7, 8));
        w.flush();
        let snapshot = snapshot_history_db(source.path())
            .unwrap()
            .expect("snapshot of live db");
        drop(w);

        let dir = tempfile::tempdir().unwrap();
        stage_pending_restore(dir.path(), &snapshot).unwrap();
        std::fs::create_dir(dir.path().join(DB_FILE)).unwrap();
        std::fs::write(dir.path().join(format!("{DB_FILE}-wal")), b"live-wal").unwrap();
        std::fs::write(dir.path().join(format!("{DB_FILE}-shm")), b"live-shm").unwrap();

        apply_pending_restore(dir.path());

        assert_eq!(
            std::fs::read(dir.path().join(format!("{DB_FILE}-wal"))).unwrap(),
            b"live-wal",
            "failed swap must not delete the live WAL"
        );
        assert_eq!(
            std::fs::read(dir.path().join(format!("{DB_FILE}-shm"))).unwrap(),
            b"live-shm"
        );
        assert!(
            dir.path().join(PENDING_RESTORE_FILE).exists(),
            "staged restore stays for the next boot"
        );
        let asides = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("restore-aside"))
            .count();
        assert_eq!(asides, 0, "no aside files left behind");
    }

    #[test]
    fn applied_pending_restore_removes_stale_wal_and_shm() {
        // On a successful swap the old sidecars are deleted, never
        // paired with the restored database, and no asides remain.
        let source = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(source.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 7, 8));
        w.flush();
        let snapshot = snapshot_history_db(source.path())
            .unwrap()
            .expect("snapshot of live db");
        drop(w);

        let dir = tempfile::tempdir().unwrap();
        stage_pending_restore(dir.path(), &snapshot).unwrap();
        std::fs::write(dir.path().join(DB_FILE), b"old-db").unwrap();
        std::fs::write(dir.path().join(format!("{DB_FILE}-wal")), b"stale-wal").unwrap();
        std::fs::write(dir.path().join(format!("{DB_FILE}-shm")), b"stale-shm").unwrap();

        apply_pending_restore(dir.path());

        assert_eq!(
            validate_history_db_bytes(&std::fs::read(dir.path().join(DB_FILE)).unwrap()).unwrap(),
            (1, 0)
        );
        assert!(!dir.path().join(format!("{DB_FILE}-wal")).exists());
        assert!(!dir.path().join(format!("{DB_FILE}-shm")).exists());
        assert!(!dir.path().join(PENDING_RESTORE_FILE).exists());
        let asides = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("restore-aside"))
            .count();
        assert_eq!(asides, 0, "no aside files left behind");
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
        assert_eq!(prune(dir.path(), 5, true).unwrap(), 1);
        assert!(dir.path().join("notes.txt").exists());
    }

    fn prune_day_file(dir: &Path, days: i64) -> PathBuf {
        let path = dir.join(format!("{}.jsonl", day_key(days as u128 * 86_400_000)));
        std::fs::write(&path, "{}\n").unwrap();
        path
    }

    fn prune_empty_day_file(dir: &Path, days: i64) -> PathBuf {
        let path = dir.join(format!("{}.jsonl", day_key(days as u128 * 86_400_000)));
        std::fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn prune_anchors_when_every_file_would_die() {
        // Clock jumped 40 days past the newest file with a 30-day
        // window: unanchored, every file dies in one pass. Anchored
        // to the newest file, only the file past the window relative
        // to it goes.
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept: Vec<PathBuf> = [0, -1, -29]
            .iter()
            .map(|off| prune_day_file(dir.path(), newest + off))
            .collect();
        let expired = prune_day_file(dir.path(), newest - 30);
        assert_eq!(prune_at(dir.path(), 30, newest + 40, true).unwrap().0, 1);
        assert!(kept.iter().all(|f| f.exists()));
        assert!(!expired.exists());
    }

    #[test]
    fn prune_anchor_boundary() {
        let newest = parse_day_key("2026-01-31").unwrap();
        // today - newest = 29 < retention: no anchor, the file at
        // diff 30 from today is deleted, newest kept.
        let dir = tempfile::tempdir().unwrap();
        let kept = prune_day_file(dir.path(), newest);
        let expired = prune_day_file(dir.path(), newest - 1);
        assert_eq!(prune_at(dir.path(), 30, newest + 29, true).unwrap().0, 1);
        assert!(kept.exists());
        assert!(!expired.exists());
        // today - newest = 30 = retention: anchor fires, newest kept
        // (unanchored it would die: diff >= retention).
        let dir = tempfile::tempdir().unwrap();
        let kept = prune_day_file(dir.path(), newest);
        let expired = prune_day_file(dir.path(), newest - 30);
        assert_eq!(prune_at(dir.path(), 30, newest + 30, true).unwrap().0, 1);
        assert!(kept.exists());
        assert!(!expired.exists());
    }

    #[test]
    fn prune_read_only_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let files: Vec<PathBuf> = [0, -60]
            .iter()
            .map(|off| prune_day_file(dir.path(), newest + off))
            .collect();
        assert_eq!(prune_at(dir.path(), 30, newest + 100, false).unwrap().0, 0);
        assert!(files.iter().all(|f| f.exists()));
        // The read-only boot path: load_audit_jsonl with deletion
        // disallowed returns entries and leaves even long-expired
        // audit files on disk (recent file present, so the anchor
        // cannot mask a wrongful delete).
        let audit_dir = dir.path().join("audit");
        std::fs::create_dir_all(&audit_dir).unwrap();
        let line = serde_json::to_string(&audit_entry(now_ms(), "boot", true)).unwrap();
        let recent = audit_dir.join(format!("{}.jsonl", day_key(now_ms())));
        let old = audit_dir.join("2020-01-01.jsonl");
        std::fs::write(&recent, format!("{line}\n")).unwrap();
        std::fs::write(&old, format!("{line}\n")).unwrap();
        assert_eq!(load_audit_jsonl(&audit_dir, 10, 30, false).0.len(), 2);
        assert!(recent.exists() && old.exists());
    }

    #[test]
    fn audit_jsonl_honours_longer_operator_window() {
        // Recent file present so the anchor cannot mask the result:
        // a 40-day-old audit file survives a 90-day operator window
        // and is deleted under the 30-day floor.
        let dir = tempfile::tempdir().unwrap();
        let audit_dir = dir.path().join("audit");
        std::fs::create_dir_all(&audit_dir).unwrap();
        let line = serde_json::to_string(&audit_entry(now_ms(), "boot", true)).unwrap();
        let recent = audit_dir.join(format!("{}.jsonl", day_key(now_ms())));
        let old = audit_dir.join(format!("{}.jsonl", day_key(now_ms() - 40 * 86_400_000)));
        std::fs::write(&recent, format!("{line}\n")).unwrap();
        std::fs::write(&old, format!("{line}\n")).unwrap();
        // Caller wiring: a writer carrying the operator's 90 days
        // keeps the 40-day audit file through audit_recent.
        let w = HistoryWriter::disabled_with_retention(dir.path(), 90);
        assert_eq!(w.audit_recent(10).len(), 2);
        assert!(old.exists());
        // The 30-day floor still deletes it.
        assert_eq!(load_audit_jsonl(&audit_dir, 10, 30, true).0.len(), 1);
        assert!(!old.exists());
        assert!(recent.exists());
    }

    #[test]
    fn start_read_only_absent_db_keeps_operator_retention() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start_read_only(dir.path().to_path_buf(), 90);
        assert_eq!(w.stats().retention_days, 90);
        assert_eq!(w.stats().audit_retention_days, 90);
    }

    #[test]
    fn prune_ignores_unparseable_and_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            prune_at(&dir.path().join("missing"), 30, 20_000, true)
                .unwrap()
                .0,
            0
        );
        for name in ["notes.txt", "garbage.jsonl", "2026-13-40.jsonl"] {
            std::fs::write(dir.path().join(name), "keep\n").unwrap();
        }
        assert_eq!(prune_at(dir.path(), 30, 20_000, true).unwrap().0, 0);
        for name in ["notes.txt", "garbage.jsonl", "2026-13-40.jsonl"] {
            assert!(dir.path().join(name).exists());
        }
    }

    #[test]
    fn prune_partial_clock_jump_still_expires_older_files() {
        // Characterization of the accepted residual, mirroring
        // prune_db: a jump smaller than the window does not anchor,
        // so in-window older files still expire early. The invariant
        // is "never wipe everything in one pass", not full immunity.
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept = prune_day_file(dir.path(), newest);
        let expired = prune_day_file(dir.path(), newest - 15);
        assert_eq!(prune_at(dir.path(), 30, newest + 20, true).unwrap().0, 1);
        assert!(kept.exists());
        assert!(!expired.exists());
    }

    #[test]
    fn prune_clamps_zero_retention() {
        // A hypothetical 0 must not delete today's file.
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept = prune_day_file(dir.path(), newest);
        let expired = prune_day_file(dir.path(), newest - 1);
        assert_eq!(prune_at(dir.path(), 0, newest, true).unwrap().0, 1);
        assert!(kept.exists());
        assert!(!expired.exists());
    }

    #[test]
    fn prune_future_file_does_not_defeat_anchor() {
        // A stray future-dated regular file must not vote for
        // newest: unanchored, every real file below would die.
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept: Vec<PathBuf> = [0, -10]
            .iter()
            .map(|off| prune_day_file(dir.path(), newest + off))
            .collect();
        let expired = prune_day_file(dir.path(), newest - 30);
        let future = prune_day_file(dir.path(), newest + 400);
        let (removed, anchored) = prune_at(dir.path(), 30, newest + 40, true).unwrap();
        assert_eq!(removed, 1);
        assert!(anchored);
        assert!(kept.iter().all(|f| f.exists()));
        assert!(!expired.exists());
        assert!(future.exists());
    }

    #[test]
    fn prune_ignores_non_regular_entries() {
        // Directories wearing day-file names neither vote for
        // newest (future one) nor get deleted (expired one).
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept = prune_day_file(dir.path(), newest);
        let expired = prune_day_file(dir.path(), newest - 30);
        let future_dir = dir.path().join("2099-01-01.jsonl");
        let old_dir = dir.path().join(format!(
            "{}.jsonl",
            day_key((newest - 90) as u128 * 86_400_000)
        ));
        std::fs::create_dir(&future_dir).unwrap();
        std::fs::create_dir(&old_dir).unwrap();
        let (removed, anchored) = prune_at(dir.path(), 30, newest + 40, true).unwrap();
        assert_eq!(removed, 1);
        assert!(anchored);
        assert!(kept.exists());
        assert!(!expired.exists());
        assert!(future_dir.is_dir() && old_dir.is_dir());
    }

    #[test]
    fn prune_all_future_files_deletes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let today = parse_day_key("2026-01-31").unwrap();
        let files: Vec<PathBuf> = [1, 400]
            .iter()
            .map(|off| prune_day_file(dir.path(), today + off))
            .collect();
        assert_eq!(prune_at(dir.path(), 30, today, true).unwrap(), (0, false));
        assert!(files.iter().all(|f| f.exists()));
    }

    #[test]
    fn prune_empty_today_file_does_not_defeat_anchor() {
        // An empty file named today (failed write that created the
        // file before writeln! failed, or a stray touch/restore)
        // must not vote for newest: voting would suppress the
        // anchor and wipe every deferred real file with no record
        // ever landed.
        let dir = tempfile::tempdir().unwrap();
        let newest = parse_day_key("2026-01-31").unwrap();
        let kept: Vec<PathBuf> = [0, -10]
            .iter()
            .map(|off| prune_day_file(dir.path(), newest + off))
            .collect();
        let expired = prune_day_file(dir.path(), newest - 30);
        let empty_today = prune_empty_day_file(dir.path(), newest + 40);
        let (removed, anchored) = prune_at(dir.path(), 30, newest + 40, true).unwrap();
        assert_eq!(removed, 1);
        assert!(anchored);
        assert!(kept.iter().all(|f| f.exists()));
        assert!(!expired.exists());
        assert!(empty_today.exists());
    }

    #[test]
    fn prune_all_empty_files_deletes_nothing_and_anchors() {
        // No non-empty file at or before today: delete nothing and
        // report anchored, so the writer still re-prunes after its
        // first landed write. Once today holds a record, the empty
        // expired files are reclaimed as ordinary candidates.
        let dir = tempfile::tempdir().unwrap();
        let today = parse_day_key("2026-01-31").unwrap();
        let files: Vec<PathBuf> = [0, -40, -90]
            .iter()
            .map(|off| prune_empty_day_file(dir.path(), today + off))
            .collect();
        assert_eq!(prune_at(dir.path(), 30, today, true).unwrap(), (0, true));
        assert!(files.iter().all(|f| f.exists()));
        std::fs::write(&files[0], "{}\n").unwrap();
        assert_eq!(prune_at(dir.path(), 30, today, true).unwrap(), (2, false));
        assert!(files[0].exists());
        assert!(!files[1].exists() && !files[2].exists());
    }

    #[test]
    fn jsonl_writer_reprunes_after_first_write_when_anchored() {
        // Idle gap: newest file 40 days old under a 30-day window,
        // so the boot/day-open prunes anchor and defer the 50-day
        // file. One landed record must reclaim it immediately, not
        // at the next day rollover.
        let dir = tempfile::tempdir().unwrap();
        let history_dir = dir.path().join("history");
        std::fs::create_dir_all(&history_dir).unwrap();
        let today = parse_day_key(&day_key(now_ms())).unwrap();
        let newest = prune_day_file(&history_dir, today - 40);
        let deferred = prune_day_file(&history_dir, today - 50);
        let expired = prune_day_file(&history_dir, today - 75);
        let w = HistoryWriter::start_jsonl(
            dir.path().to_path_buf(),
            Arc::new(AtomicU64::new(30)),
            Arc::new(Counters::default()),
        );
        // Boot prune anchored: only the file past the window
        // relative to the newest went; the rest is deferred.
        assert!(!expired.exists());
        assert!(newest.exists() && deferred.exists());
        w.record(&entry(now_ms(), 200, 1, 1));
        w.flush();
        assert!(!newest.exists());
        assert!(!deferred.exists());
        assert!(history_dir
            .join(format!("{}.jsonl", day_key(now_ms())))
            .exists());
        assert_eq!(w.stats().written, 1);
    }

    #[test]
    fn set_retention_prunes_audit_jsonl_at_floored_window() {
        // JSONL/disabled mode: a live shrink prunes history at the
        // operator window and audit at max(floor, operator), and
        // both count toward the returned/counter total.
        let dir = tempfile::tempdir().unwrap();
        let history_dir = dir.path().join("history");
        let audit_dir = dir.path().join("audit");
        std::fs::create_dir_all(&history_dir).unwrap();
        std::fs::create_dir_all(&audit_dir).unwrap();
        let today = parse_day_key(&day_key(now_ms())).unwrap();
        for sub in [&history_dir, &audit_dir] {
            prune_day_file(sub, today);
            prune_day_file(sub, today - 20);
            prune_day_file(sub, today - 40);
        }
        let w = HistoryWriter::disabled_with_retention(dir.path(), 90);
        // Operator 10: history loses -20/-40, audit (floor 30)
        // loses only -40.
        assert_eq!(w.set_retention_days(10), 3);
        assert_eq!(w.stats().pruned, 3);
        let day_file = |sub: &Path, off: i64| {
            sub.join(format!(
                "{}.jsonl",
                day_key((today + off) as u128 * 86_400_000)
            ))
        };
        assert!(day_file(&history_dir, 0).exists());
        assert!(!day_file(&history_dir, -20).exists());
        assert!(!day_file(&history_dir, -40).exists());
        assert!(day_file(&audit_dir, 0).exists());
        assert!(day_file(&audit_dir, -20).exists());
        assert!(!day_file(&audit_dir, -40).exists());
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
    #[test]
    fn staged_deletion_removes_the_live_database_on_boot() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        w.record(&entry(now_ms(), 200, 7, 8));
        w.flush();
        drop(w);
        assert!(dir.path().join(DB_FILE).exists());
        stage_pending_deletion(dir.path()).unwrap();
        let w2 = HistoryWriter::start(dir.path().to_path_buf(), 30);
        assert!(w2.recent(2).is_empty(), "staged deletion must apply pre-open");
        assert!(!dir.path().join(PENDING_RESTORE_FILE).exists());
    }
}
