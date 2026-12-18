//! Durable request history: one JSON object per line, one file per UTC day.
//!
//! The request log in [`crate::state`] is a 500-entry ring buffer. It is fast
//! and it is what the "recent requests" view reads, but it forgets everything
//! older than 500 requests and it loses all of it on restart. Upstream keeps a
//! SQLite table for the same purpose; this crate stays dependency-free and
//! appends to a file instead.
//!
//! Shape
//! -----
//! `<data_dir>/history/YYYY-MM-DD.jsonl` — one [`HistoryRecord`] per line,
//! append-only. A day file is never rewritten, so rotation is "delete the
//! file", not "rewrite the file", and a crash can at worst truncate the last
//! line (readers skip unparsable lines rather than failing).
//!
//! Concurrency
//! -----------
//! [`HistoryWriter`] hands lines to a single dedicated OS thread over a bounded
//! channel. Three properties follow:
//!
//!   1. **Never blocks the request path.** `try_send` is non-blocking; if the
//!      channel is full (disk stalled, writer wedged) the line is dropped and
//!      counted in [`HistoryWriter::stats`] rather than stalling a request.
//!   2. **No lock contention.** Only the writer thread touches the file, so 100
//!      concurrent requests contend on nothing but an `mpsc` push.
//!   3. **Ordering is preserved.** A single consumer means lines land in the
//!      order they were produced.
//!
//! A dedicated thread (not a `tokio::spawn`) is deliberate: the write is
//! blocking, and putting it on the async runtime would stall unrelated
//! requests' futures while the disk is busy.

use crate::state::RequestLogEntry;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Bumped when the on-disk record shape changes. Readers may use it to handle
/// older lines; nothing currently needs to, but a file that outlives a release
/// should carry its own version rather than being guessed at.
pub const SCHEMA_VERSION: u32 = 1;

/// Default retention. Overridable with `OMNIROUTE_HISTORY_RETENTION_DAYS`.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;

/// Channel depth. 8192 lines at roughly 300 bytes is ~2.4 MB of queue: deep
/// enough to absorb a burst of concurrent requests, small enough that a wedged
/// writer cannot grow the process without bound.
pub const CHANNEL_CAPACITY: usize = 8192;

/// Flush at least this often, even under light traffic, so a crash costs at
/// most this much history.
const FLUSH_INTERVAL_MS: u64 = 1_000;

/// Lines per file write before an unconditional flush.
const FLUSH_EVERY_LINES: u64 = 64;

/// One persisted request.
///
/// Every field the ring entry carries is copied verbatim, so the history is a
/// superset of what the dashboard shows rather than a lossy summary. The extra
/// fields exist so a line can be attributed to a process run and to a position
/// in the stream:
///
///   * `v`      — [`SCHEMA_VERSION`], so a future reader can migrate.
///   * `seq`    — monotonic per process; gaps are dropped lines (see `dropped`
///                in [`HistoryWriter::stats`]).
///   * `boot`   — process start (epoch ms). Distinguishes a restart from a
///                quiet period without relying on timestamps alone.
///   * `ts_iso` — the timestamp as RFC-3339 UTC, so the file is readable and
///                `grep`-able without a decoder.
///
/// `cost` is deliberately absent: the crate has no price table, and a field
/// that is always `0.0` is worse than no field. Monetary figures belong to a
/// separate rate table that can be joined on `provider`/`routed_model`.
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
}

impl HistoryRecord {
    /// Build the persisted row for one ring entry. `seq` and `boot` are supplied
    /// by the caller because they belong to the writer's lifetime, not the
    /// entry's.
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
        }
    }

    /// Round-trip back to the ring shape. Older exports only ever read the
    /// in-memory ring; a durable reader needs the same struct so the CSV
    /// writer and its filters do not fork. `seq`/`boot`/`ts_iso`/`v` are
    /// dropped: they identify the file, not the request.
    pub fn to_entry(&self) -> RequestLogEntry {
        RequestLogEntry {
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

/// Counters the writer exposes so a future endpoint can report health.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct HistoryStats {
    /// Lines handed to the writer thread and written (buffered).
    pub written: u64,
    /// Lines dropped because the channel was full. Non-zero means the disk could
    /// not keep up — the ring buffer still holds the last 500, so nothing is
    /// invisible in the UI, only unpersisted.
    pub dropped: u64,
    /// Files removed by retention.
    pub pruned: u64,
    pub retention_days: u64,
}

/// Counters the writer exposes so a future endpoint can report health.
#[derive(Debug, Default)]
struct Counters {
    written: std::sync::atomic::AtomicU64,
    dropped: std::sync::atomic::AtomicU64,
    pruned: std::sync::atomic::AtomicU64,
}

/// Handle held by [`crate::state::AppState`]. Cheap to clone-check: it is a
/// channel sender plus counters.
///
/// When no writer thread could be started (test environments, a read-only data
/// dir) `tx` is `None` and [`HistoryWriter::record`] is a no-op that only bumps
/// `dropped`, so callers never have to branch.
#[derive(Clone)]
pub struct HistoryWriter {
    tx: Option<std::sync::mpsc::SyncSender<String>>,
    counters: Arc<Counters>,
    retention_days: Arc<AtomicU64>,
    dir: PathBuf,
    boot_ms: u128,
    seq: Arc<AtomicU64>,
}

impl HistoryWriter {
    /// A writer that persists nothing. Used by `AppState::for_tests` and as the
    /// fallback when the history directory cannot be created.
    pub fn disabled(dir: &Path) -> Self {
        Self {
            tx: None,
            counters: Arc::new(Counters::default()),
            retention_days: Arc::new(AtomicU64::new(DEFAULT_RETENTION_DAYS)),
            dir: dir.to_path_buf(),
            boot_ms: now_ms(),
            seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Start the writer thread and prune files past retention.
    ///
    /// Returns a disabled writer rather than failing: losing history is a
    /// degraded feature, not a reason to refuse to start a gateway.
    pub fn start(dir: PathBuf, retention_days: u64) -> Self {
        let retention_days = retention_days.max(1);
        let counters = Arc::new(Counters::default());
        let history_dir = dir.join("history");

        if let Err(e) = std::fs::create_dir_all(&history_dir) {
            tracing::warn!(
                path = %history_dir.display(),
                error = %e,
                "request history disabled: cannot create directory"
            );
            return Self::disabled(&dir);
        }

        // Retention runs at boot and again whenever the writer crosses into a
        // new UTC day, so a long-lived process does not accumulate forever.
        match prune(&history_dir, retention_days) {
            Ok(n) => {
                counters.pruned.fetch_add(n, Ordering::Relaxed);
            }
            Err(e) => tracing::warn!(error = %e, "history retention pass failed"),
        };

        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(CHANNEL_CAPACITY);
        let thread_counters = counters.clone();
        let thread_dir = history_dir.clone();

        let retention = Arc::new(AtomicU64::new(retention_days));
        let thread_retention = retention.clone();
        let spawned = std::thread::Builder::new()
            .name("omniroute-history".into())
            .spawn(move || run_writer(rx, thread_dir, thread_retention, thread_counters));

        if let Err(e) = spawned {
            tracing::warn!(error = %e, "request history disabled: cannot spawn writer thread");
            return Self::disabled(&dir);
        }

        tracing::info!(
            dir = %history_dir.display(),
            retention_days,
            "request history: appending to daily JSONL"
        );

        Self {
            tx: Some(tx),
            counters,
            retention_days: retention,
            dir,
            boot_ms: now_ms(),
            seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Persist one request. Never blocks, never panics, never propagates an
    /// error: this sits on the hot path of every completed request.
    pub fn record(&self, entry: &RequestLogEntry) {
        let Some(tx) = self.tx.as_ref() else {
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let record = HistoryRecord::from_entry(entry, seq, self.boot_ms);
        // Serialising here (rather than on the writer thread) keeps the ring's
        // entry borrow short and means one allocation per request either way.
        let line = match serde_json::to_string(&record) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "request history: record not serialisable");
                self.counters.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        if tx.try_send(line).is_err() {
            // Full channel or writer gone. Dropping is the correct response:
            // blocking here would convert a slow disk into slow requests.
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn stats(&self) -> HistoryStats {
        HistoryStats {
            written: self.counters.written.load(Ordering::Relaxed),
            dropped: self.counters.dropped.load(Ordering::Relaxed),
            pruned: self.counters.pruned.load(Ordering::Relaxed),
            retention_days: self.retention_days.load(Ordering::Relaxed),
        }
    }

    /// Adopt a new retention window (settings edit) and prune now, so a
    /// shorter window takes effect immediately instead of at the next
    /// day boundary. Returns files pruned.
    pub fn set_retention_days(&self, days: u64) -> u64 {
        let days = days.max(1);
        self.retention_days.store(days, Ordering::Relaxed);
        match prune(&self.dir(), days) {
            Ok(n) => {
                self.counters.pruned.fetch_add(n, Ordering::Relaxed);
                n
            }
            Err(e) => {
                tracing::warn!(error = %e, "history retention pass failed");
                0
            }
        }
    }

    /// Directory holding the day files.
    pub fn dir(&self) -> PathBuf {
        self.dir.join("history")
    }
}

fn run_writer(
    rx: std::sync::mpsc::Receiver<String>,
    dir: PathBuf,
    retention_days: Arc<AtomicU64>,
    counters: Arc<Counters>,
) {
    let mut current: Option<(String, std::fs::File)> = None;
    let mut pending_lines: u64 = 0;
    let mut last_flush = std::time::Instant::now();

    loop {
        let msg = rx.recv_timeout(std::time::Duration::from_millis(FLUSH_INTERVAL_MS));

        match msg {
            Ok(line) => {
                let day = day_key(now_ms());
                let needs_open = match current.as_ref() {
                    Some((d, _)) => d != &day,
                    None => true,
                };
                if needs_open {
                    if let Some((_, mut f)) = current.take() {
                        let _ = f.flush();
                    }
                    // Crossing a day boundary also runs retention, so a process
                    // that never restarts still expires old files.
                    if let Ok(n) = prune(&dir, retention_days.load(Ordering::Relaxed)) {
                        counters.pruned.fetch_add(n, Ordering::Relaxed);
                    }
                    match open_day_file(&dir, &day) {
                        Ok(f) => current = Some((day.clone(), f)),
                        Err(e) => {
                            tracing::warn!(
                                day = %day,
                                error = %e,
                                "request history: cannot open day file; dropping line"
                            );
                            counters.dropped.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                if let Some((_, f)) = current.as_mut() {
                    if writeln!(f, "{line}").is_err() {
                        counters.dropped.fetch_add(1, Ordering::Relaxed);
                        current = None;
                        continue;
                    }
                    counters.written.fetch_add(1, Ordering::Relaxed);
                    pending_lines += 1;
                }
                if pending_lines >= FLUSH_EVERY_LINES {
                    if let Some((_, f)) = current.as_mut() {
                        let _ = f.flush();
                    }
                    pending_lines = 0;
                    last_flush = std::time::Instant::now();
                }
            }
            // Timeout: idle. Flush so an abrupt exit costs at most the interval.
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if pending_lines > 0 || last_flush.elapsed().as_millis() as u64 >= FLUSH_INTERVAL_MS
                {
                    if let Some((_, f)) = current.as_mut() {
                        let _ = f.flush();
                    }
                    pending_lines = 0;
                    last_flush = std::time::Instant::now();
                }
            }
            // Every sender dropped: flush what we have and stop.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if let Some((_, mut f)) = current.take() {
                    let _ = f.flush();
                }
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
    // History is not secret at the file level, but it carries requester names
    // and client IPs; keep it operator-only rather than world-readable.
    let _ = crate::set_file_mode_600(&path);
    Ok(file)
}

/// Delete `*.jsonl` files whose day key is older than `retention_days`.
///
/// Works on the filename's date rather than mtime so a restored or copied file
/// expires on its real age, not when it happened to be moved here.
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

/// Read every record from the day files that fall inside `days` of today,
/// newest file first is irrelevant here — the caller aggregates.
///
/// Unparsable lines are skipped: a truncated tail from a crash must not make
/// the whole history unreadable.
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
// date helpers (the crate has no date dependency; same algorithm as
// `server::backup::civil_from_days`)
// ---------------------------------------------------------------------------

/// `days since epoch` → `(year, month, day)`. Howard Hinnant's algorithm.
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

/// RFC-3339 UTC, e.g. `2026-12-08T14:52:35.471Z`. Hand-rolled for the same
/// reason as the day key: no date crate in the tree.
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
        assert_eq!(back.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(back.client_ip.as_deref(), Some("10.0.0.1"));
        assert!(back.compressed);
        assert_eq!(back.tokens_saved, 5);
    }

    /// The export writer and its `provider`/`combo`/`model`/`errors` filters are
    /// built against `RequestLogEntry`; a durable row has to come back as the
    /// same shape or those filters silently stop matching disk-backed rows.
    #[test]
    fn entry_to_entry_round_trip() {
        let original = entry(1_765_000_000_000, 200, 10, 20);
        let record = HistoryRecord::from_entry(&original, 7, 42);
        let back = record.to_entry();
        assert_eq!(back.ts_ms, original.ts_ms);
        assert_eq!(back.model, original.model);
        assert_eq!(back.combo, original.combo);
        assert_eq!(back.combo_known, original.combo_known);
        assert_eq!(back.routed_model, original.routed_model);
        assert_eq!(back.provider, original.provider);
        assert_eq!(back.account, original.account);
        assert_eq!(back.requester, original.requester);
        assert_eq!(back.endpoint, original.endpoint);
        assert_eq!(back.reasoning_effort, original.reasoning_effort);
        assert_eq!(back.client_ip, original.client_ip);
        assert_eq!(back.status, original.status);
        assert_eq!(back.latency_ms, original.latency_ms);
        assert_eq!(back.tokens_saved, original.tokens_saved);
        assert_eq!(back.compressed, original.compressed);
        assert_eq!(back.prompt_tokens, original.prompt_tokens);
        assert_eq!(back.completion_tokens, original.completion_tokens);
        assert_eq!(back.stream, original.stream);
    }

    #[test]
    fn day_key_and_rfc3339_agree() {
        // 2026-12-08T14:52:35.471Z
        let ts = 1_796_741_555_471u128; // 2026-12-08T14:52:35.471Z
        assert_eq!(day_key(ts), "2026-12-08");
        assert_eq!(rfc3339_utc(ts), "2026-12-08T14:52:35.471Z");
    }

    #[test]
    fn day_key_parses_back() {
        for key in ["1970-01-01", "2024-02-29", "2026-12-08"] {
            let days = parse_day_key(key).expect("valid");
            let (y, m, d) = civil_from_days(days);
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), key);
        }
        assert!(parse_day_key("nope").is_none());
        assert!(parse_day_key("2026-13-01").is_none());
    }

    #[test]
    fn writer_persists_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::start(dir.path().to_path_buf(), 30);
        for i in 0..100u128 {
            w.record(&entry(now_ms(), 200, i as u64, 1));
        }
        // Give the writer thread a moment to drain and flush.
        std::thread::sleep(std::time::Duration::from_millis(300));

        let recs = read_recent(&w.dir(), 2);
        assert_eq!(recs.len(), 100, "every accepted line must be on disk");
        let stats = w.stats();
        assert_eq!(stats.dropped, 0);
        assert_eq!(stats.written, 100);
        // Ordering is preserved by the single-consumer thread.
        assert!(recs.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn prune_removes_only_files_past_retention() {
        let dir = tempfile::tempdir().unwrap();
        let today = now_ms();
        let old = today.saturating_sub(10 * 86_400_000);
        let young = today.saturating_sub(1 * 86_400_000);
        std::fs::write(dir.path().join(format!("{}.jsonl", day_key(old))), "{}\n").unwrap();
        std::fs::write(dir.path().join(format!("{}.jsonl", day_key(young))), "{}\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "keep me\n").unwrap();

        let removed = prune(dir.path(), 5).unwrap();
        assert_eq!(removed, 1);
        assert!(!dir.path().join(format!("{}.jsonl", day_key(old))).exists());
        assert!(dir
            .path()
            .join(format!("{}.jsonl", day_key(young)))
            .exists());
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn a_truncated_last_line_is_skipped_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let good = serde_json::to_string(&HistoryRecord::from_entry(
            &entry(now_ms(), 200, 1, 1),
            1,
            1,
        ))
        .unwrap();
        let text = format!("{good}\n{{\"v\":1,\"seq\":2,\"tru");
        std::fs::write(
            dir.path().join(format!("{}.jsonl", day_key(now_ms()))),
            text,
        )
        .unwrap();

        let recs = read_recent(dir.path(), 2);
        assert_eq!(recs.len(), 1, "the intact line survives");
    }

    #[test]
    fn disabled_writer_counts_drops_and_persists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let w = HistoryWriter::disabled(dir.path());
        w.record(&entry(now_ms(), 200, 1, 1));
        assert_eq!(w.stats().dropped, 1);
        assert!(read_recent(&w.dir(), 2).is_empty());
    }
}
