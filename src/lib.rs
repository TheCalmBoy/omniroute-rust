//! OmniRoute Rust — AI gateway core library.
//!
//! A full Rust rewrite of the OmniRoute gateway core (originally TypeScript,
//! see https://github.com/diegosouzapw/OmniRoute). This crate implements:
//! - OpenAI-compatible HTTP API (`/v1/chat/completions`, `/v1/messages`,
//!   `/v1/responses`, `/v1/completions`, `/v1/models`, ...)
//! - Multi-provider registry with dynamic `openai-compatible-*` /
//!   `anthropic-compatible-*` provider families
//! - Combo routing strategies with quota-aware automatic fallback
//! - Per-connection cooldowns / circuit breakers / exponential backoff
//! - SSE streaming with format translation (openai <-> claude <-> gemini)
//! - CLI (`omniroute serve|status|stop|models|providers|combos|doctor`)

pub mod aa_quality;
pub mod cli;
pub mod compression;
pub mod config;
pub mod core;
pub mod discovery;
pub mod errors;
pub mod format;
pub mod free_catalog;
pub mod free_catalog_discovery;
pub mod free_catalog_sync;
pub mod history;
pub mod model;
pub mod model_catalog;
pub mod oauth;
pub mod opencode_free;
pub mod opencode_free_budget;
pub mod opencode_free_egress;
pub mod opencode_quota;
pub mod provider_sync;
pub mod quota_coverage;
pub mod registry;
pub mod router;
pub mod search;
pub mod server;
pub mod service_control;
pub mod sse;
pub mod state;
pub mod time;
pub mod translate;
pub mod upstream;
pub mod upstream_quota;
pub mod usage_probe;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// One loopback definition for every layer that asks the question —
/// bind host, TCP peer, `Host` header, doctor, lockout identity:
/// 127.0.0.0/8, `::1`, and the IPv4-mapped spelling of a loopback
/// address (`::ffff:127.0.0.1`, which is how a dual-stack `::` bind
/// presents an IPv4 loopback peer). `IpAddr::is_loopback` alone
/// misses the mapped form, which split the layers apart: the same
/// client was loopback to one guard and remote to another.
pub fn normalize_ip(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => ip,
        },
        v4 => v4,
    }
}

pub fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    normalize_ip(ip).is_loopback()
}

/// Is a configured bind host loopback-only? `localhost` (any case,
/// optional trailing dot) or a loopback IP literal per
/// [`is_loopback_ip`] — so `127.0.0.2` and `::ffff:127.0.0.1` count,
/// exactly as the login path treats their peers. Any other name is
/// not assumed loopback: resolution is the resolver's business, and
/// guessing here would call an exposed bind safe.
pub fn is_loopback_bind_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(is_loopback_ip)
}

/// Minimum interval between throttled state-file saves. Was
/// defined identically in router::{quota,ratelimit,selection};
/// one value so the three stores cannot drift apart.
pub const SAVE_THROTTLE_MS: u64 = 5_000;

/// Exact build identity baked by build.rs (packaging-provided id or
/// git commit). Two package builds of one semver must be tellable
/// apart in a bug report; `VERSION` alone could not do that.
pub const BUILD_ID: &str = env!("OMNIROUTE_BUILD_ID");

/// `1.2.3+<build-id>` for `--version` and the startup log. API
/// surfaces keep plain `VERSION` (semver consumers), with `BUILD_ID`
/// as a separate additive field where identity matters.
pub const VERSION_LONG: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("OMNIROUTE_BUILD_ID"));

/// Sleep for a wall-clock duration, for background refresh loops.
///
/// `tokio::time::sleep` is monotonic: on Linux the monotonic clock
/// pauses while the machine is suspended, so an hourly loop that
/// slept through a weekend resume would wait another hour before
/// refreshing stale quota/catalog data. Chunking the sleep and
/// re-checking the wall clock makes an overdue loop fire within
/// one chunk of resume. A backwards wall jump cannot extend the
/// sleep past the monotonic budget either.
pub async fn sleep_wall(duration: std::time::Duration) {
    const CHUNK: std::time::Duration = std::time::Duration::from_secs(30);
    let wall_deadline = std::time::SystemTime::now() + duration;
    let mono_deadline = tokio::time::Instant::now() + duration;
    loop {
        let wall_remaining = wall_deadline
            .duration_since(std::time::SystemTime::now())
            .unwrap_or_default();
        let mono_remaining = mono_deadline.saturating_duration_since(tokio::time::Instant::now());
        let remaining = wall_remaining.min(mono_remaining);
        if remaining.is_zero() {
            return;
        }
        tokio::time::sleep(remaining.min(CHUNK)).await;
    }
}


static JSON_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Process-wide read-only mode (`omniroute mcp` stdio): building state
/// must not create/quarantine/rewrite any file, apply a pending restore,
/// or append audit/history. Set once by the CLI before state is built;
/// the HTTP server never sets it.
static READ_ONLY_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_read_only_mode(v: bool) {
    READ_ONLY_MODE.store(v, std::sync::atomic::Ordering::SeqCst);
}

pub fn read_only_mode() -> bool {
    READ_ONLY_MODE.load(std::sync::atomic::Ordering::SeqCst)
}

/// Mutable load health for a JSON-document store: the boot-time
/// `load_error` / `write_blocked` verdict, revisable by a restore
/// reload. Immutable fields meant a store whose document was
/// corrupt at boot stayed write-blocked (and kept reporting the
/// stale error) forever after a restore replaced the document
/// with a valid one — only a restart recovered it (Eli BLOCK6
/// major). Reload clears this only when the restored document
/// actually parsed (or is legitimately absent); a document that
/// still does not parse re-blocks with the fresh error.
pub struct StoreHealth {
    state: std::sync::Mutex<(Option<String>, bool)>,
}

impl StoreHealth {
    pub fn new(load_error: Option<String>, write_blocked: bool) -> Self {
        Self {
            state: std::sync::Mutex::new((load_error, write_blocked)),
        }
    }

    pub fn load_error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    pub fn write_blocked(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1
    }

    /// The persist refusal for a write-blocked store, or `None`
    /// when writes may proceed. `fallback` names the store when
    /// blocked without a recorded load error (read-only boot).
    pub fn persist_blocked(&self, fallback: &str) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.1 {
            Some(
                state
                    .0
                    .clone()
                    .unwrap_or_else(|| fallback.to_string()),
            )
        } else {
            None
        }
    }

    /// Persist gate: `Err` when write-blocked or in read-only
    /// mode, naming the recorded load error when there is one.
    pub fn check_persist(&self, fallback: &str) -> Result<(), String> {
        if read_only_mode() {
            return Err(self.load_error().unwrap_or_else(|| fallback.to_string()));
        }
        match self.persist_blocked(fallback) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// A restore reload landed a valid (or legitimately absent)
    /// document: the boot verdict no longer describes the file.
    /// Never clears in read-only mode, where the original corrupt
    /// bytes were left untouched on purpose.
    pub fn clear_after_reload(&self) {
        if read_only_mode() {
            return;
        }
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (None, false);
    }

    /// A restore reload found the document still unusable: block
    /// writes with the fresh reason instead of keeping (or
    /// clearing) the stale boot verdict.
    pub fn block_after_reload(&self, error: String) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (Some(error), true);
    }
}

/// Load a JSON state document: missing = None (fresh install); corrupt /
/// unreadable = quarantined byte-for-byte (never silently defaulted then
/// overwritten by the first mutation) and reported. In read-only mode
/// nothing is moved. Returns (value, load_error, write_blocked).
pub fn load_json_or_quarantine<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
) -> (Option<T>, Option<String>, bool) {
    match read_regular_file_to_string(path) {
        Ok(text) => match serde_json::from_str::<T>(&text) {
            Ok(value) => (Some(value), None, false),
            Err(e) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if read_only_mode() {
                    return (
                        None,
                        Some(format!("{name} is corrupt ({e}); read-only mode left it untouched")),
                        true,
                    );
                }
                match quarantine_corrupt_file(path) {
                    Ok(q) => {
                        tracing::error!(path = %path.display(), quarantined = %q.display(), error = %e,
                            "state document corrupt; quarantined");
                        (
                            None,
                            Some(format!(
                                "{name} was corrupt ({e}); original quarantined to {}",
                                q.display()
                            )),
                            false,
                        )
                    }
                    Err(qe) => (
                        None,
                        Some(format!(
                            "{name} is corrupt ({e}) and could not be quarantined ({qe}); writes blocked"
                        )),
                        true,
                    ),
                }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None, false),
        Err(e) => (
            None,
            Some(format!("{} cannot be read ({e}); writes blocked", path.display())),
            true,
        ),
    }
}

pub fn quarantine_corrupt_state(path: &std::path::Path, error: &str) -> bool {
    if read_only_mode() {
        tracing::error!(path = %path.display(), error, "state document corrupt; read-only mode left it untouched");
        return false;
    }
    match quarantine_corrupt_file(path) {
        Ok(q) => {
            tracing::error!(path = %path.display(), quarantined = %q.display(), error, "state document corrupt; quarantined, starting fresh");
            true
        }
        Err(qe) => {
            tracing::error!(path = %path.display(), error, quarantine_error = %qe, "state document corrupt and quarantine failed");
            false
        }
    }
}

fn salvage_persist<T: serde::Serialize>(
    path: &std::path::Path,
    kept: &T,
    name: &str,
    dropped: usize,
    kept_count: usize,
) -> (Option<String>, bool) {
    if read_only_mode() {
        return (
            Some(format!(
                "{name} had {dropped} invalid/duplicate record(s); salvaged {kept_count} in memory, read-only mode left the original untouched"
            )),
            true,
        );
    }
    match quarantine_corrupt_file(path) {
        Err(qe) => (
            Some(format!(
                "{name} had {dropped} invalid/duplicate record(s); salvaged {kept_count} in memory but quarantine failed ({qe}); writes blocked"
            )),
            true,
        ),
        Ok(q) => {
            let payload = serde_json::to_string_pretty(kept)
                .map_err(|e| e.to_string())
                .and_then(|text| write_secret_file(path, &text).map_err(|e| e.to_string()));
            match payload {
                Ok(()) => {
                    tracing::error!(path = %path.display(), quarantined = %q.display(), dropped, kept = kept_count, "state document had invalid records; salvaged records persisted");
                    (
                        Some(format!(
                            "{name} had {dropped} invalid/duplicate record(s); salvaged {kept_count}, original quarantined to {}",
                            q.display()
                        )),
                        false,
                    )
                }
                Err(e) => (
                    Some(format!(
                        "{name} had {dropped} invalid/duplicate record(s); salvaged {kept_count} in memory, original quarantined to {}, but persisting the salvaged records failed ({e}); writes blocked",
                        q.display()
                    )),
                    true,
                ),
            }
        }
    }
}

/// Unknown record fields in an on-disk JSON array document: keys a
/// newer build (or a hand edit) wrote that this build's record type
/// does not know. Rewriting the document through the typed records
/// would silently drop them (GAP6 G2), so stores refuse to persist
/// while any are present — the file stays untouched until the
/// operator removes the fields or upgrades. `nested` checks one
/// sub-object per record (e.g. connection `oauth`).
pub fn unknown_array_record_fields(
    path: &std::path::Path,
    known: &[&str],
    nested: Option<(&str, &[&str])>,
) -> Vec<String> {
    let Ok(text) = read_regular_file_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = Vec::new();
    for row in &rows {
        let Some(object) = row.as_object() else { continue; };
        for key in object.keys() {
            if !known.contains(&key.as_str()) && !unknown.contains(key) {
                unknown.push(key.clone());
            }
        }
        if let Some((field, nested_known)) = nested {
            if let Some(sub) = object.get(field).and_then(|v| v.as_object()) {
                for key in sub.keys() {
                    let label = format!("{field}.{key}");
                    if !nested_known.contains(&key.as_str()) && !unknown.contains(&label) {
                        unknown.push(label);
                    }
                }
            }
        }
    }
    unknown.truncate(16);
    unknown
}

/// Map-document variant of [`unknown_array_record_fields`]: the
/// document is an object keyed by id, each value a record object.
/// `nested_array` checks the objects inside one array field per
/// record (e.g. connection extras `headers`).
pub fn unknown_map_record_fields(
    path: &std::path::Path,
    known: &[&str],
    nested_array: Option<(&str, &[&str])>,
) -> Vec<String> {
    let Ok(text) = read_regular_file_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(entries)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = Vec::new();
    for record in entries.values() {
        let Some(object) = record.as_object() else { continue; };
        for key in object.keys() {
            if !known.contains(&key.as_str()) && !unknown.contains(key) {
                unknown.push(key.clone());
            }
        }
        if let Some((field, nested_known)) = nested_array {
            if let Some(rows) = object.get(field).and_then(|v| v.as_array()) {
                for row in rows {
                    let Some(sub) = row.as_object() else { continue; };
                    for key in sub.keys() {
                        let label = format!("{field}.{key}");
                        if !nested_known.contains(&key.as_str()) && !unknown.contains(&label) {
                            unknown.push(label);
                        }
                    }
                }
            }
        }
    }
    unknown.truncate(16);
    unknown
}

/// Object-document variant of [`unknown_array_record_fields`]: the
/// document is one object whose nested shape (sub-objects, maps of
/// records, arrays of records) only the owning store knows, so the
/// store walks it and reports each unknown field label through the
/// sink; labels are deduplicated here. A missing, unreadable, or
/// non-object document reports nothing, matching the sibling
/// guards (load/quarantine owns those shapes).
pub fn unknown_object_fields(
    path: &std::path::Path,
    check: impl FnOnce(&serde_json::Map<String, serde_json::Value>, &mut dyn FnMut(String)),
) -> Vec<String> {
    let Ok(text) = read_regular_file_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(document)) =
        serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = Vec::new();
    check(&document, &mut |label| {
        if !unknown.contains(&label) {
            unknown.push(label);
        }
    });
    unknown.truncate(16);
    unknown
}

/// Report every key of `object` that is not in `known`, labelled
/// `prefix.key` (bare `key` when `prefix` is empty), for the
/// [`unknown_object_fields`] walkers.
pub fn report_unknown_keys(
    object: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
    known: &[&str],
    report: &mut dyn FnMut(String),
) {
    for key in object.keys() {
        if !known.contains(&key.as_str()) {
            if prefix.is_empty() {
                report(key.clone());
            } else {
                report(format!("{prefix}.{key}"));
            }
        }
    }
}

/// Error message for a persist refused by unknown record fields.
pub fn unknown_fields_persist_error(file: &str, unknown: &[String]) -> String {
    format!(
        "persist blocked: {file} carries unknown field(s) {} this build does not know;          refusing to rewrite it and silently drop them (remove the field(s) or upgrade)",
        unknown.join(", ")
    )
}

pub fn load_json_array_salvage<T, F>(
    path: &std::path::Path,
    mut valid: F,
) -> (Vec<T>, Option<String>, bool)
where
    T: serde::de::DeserializeOwned + serde::Serialize,
    F: FnMut(&T) -> bool,
{
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let text = match read_regular_file_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None, false),
        Err(e) => {
            return (
                Vec::new(),
                Some(format!("{name} cannot be read ({e}); writes blocked")),
                true,
            )
        }
    };
    let rows = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Array(rows)) => rows,
        _ => {
            let (value, error, blocked) = load_json_or_quarantine::<Vec<T>>(path);
            return (value.unwrap_or_default(), error, blocked);
        }
    };
    let mut kept = Vec::new();
    let mut dropped = 0usize;
    for row in rows {
        match serde_json::from_value::<T>(row) {
            Ok(entry) if valid(&entry) => kept.push(entry),
            _ => dropped += 1,
        }
    }
    if dropped == 0 {
        return (kept, None, false);
    }
    let (error, blocked) = salvage_persist(path, &kept, &name, dropped, kept.len());
    (kept, error, blocked)
}

pub fn load_json_map_salvage<V, F>(
    path: &std::path::Path,
    mut valid: F,
) -> (std::collections::BTreeMap<String, V>, Option<String>, bool)
where
    V: serde::de::DeserializeOwned + serde::Serialize,
    F: FnMut(&str, &V) -> bool,
{
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let text = match read_regular_file_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (std::collections::BTreeMap::new(), None, false)
        }
        Err(e) => {
            return (
                std::collections::BTreeMap::new(),
                Some(format!("{name} cannot be read ({e}); writes blocked")),
                true,
            )
        }
    };
    let entries = match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Object(entries)) => entries,
        _ => {
            let (value, error, blocked) =
                load_json_or_quarantine::<std::collections::BTreeMap<String, V>>(path);
            return (value.unwrap_or_default(), error, blocked);
        }
    };
    let mut kept = std::collections::BTreeMap::new();
    let mut dropped = 0usize;
    for (key, row) in entries {
        match serde_json::from_value::<V>(row) {
            Ok(entry) if valid(&key, &entry) => {
                kept.insert(key, entry);
            }
            _ => dropped += 1,
        }
    }
    if dropped == 0 {
        return (kept, None, false);
    }
    let (error, blocked) = salvage_persist(path, &kept, &name, dropped, kept.len());
    (kept, error, blocked)
}

pub fn set_json_output(v: bool) {
    JSON_OUTPUT.store(v, std::sync::atomic::Ordering::Relaxed);
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    constant_time_eq_bytes(a.as_bytes(), b.as_bytes())
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    // Hash both sides first: comparing raw bytes early-returns on length,
    // leaking the stored secret's length through timing. Digests are
    // fixed-size, so the compare below is length-independent.
    use sha2::Digest;
    let da = sha2::Sha256::digest(a);
    let db = sha2::Sha256::digest(b);
    let mut diff = 0u8;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Guard for reading a state/config file that must be a regular
/// file. A FIFO (or device/socket) at a state path would block a
/// read forever — doctor hanging on the wedged data dir it was
/// run to diagnose. Symlinks to regular files still read through.
fn ensure_regular_file(path: &std::path::Path) -> std::io::Result<()> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(())
}

pub fn read_regular_file_to_string(path: &std::path::Path) -> std::io::Result<String> {
    ensure_regular_file(path)?;
    std::fs::read_to_string(path)
}

/// Bytes sibling of [`read_regular_file_to_string`]: same
/// regular-file guard and error kinds (`NotFound` for absent,
/// `InvalidData` for a FIFO/device/socket/directory).
pub fn read_regular_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    ensure_regular_file(path)?;
    std::fs::read(path)
}

/// Make an untrusted string safe to embed in a log line: control chars
/// (newlines forge extra log records, ESC injects terminal sequences)
/// become `?`, and the result is bounded so a 100k model name cannot
/// flood the log.
pub fn sanitize_log_field(s: &str) -> String {
    s.chars()
        .take(500)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Decode encoded name spellings (percent, `\u`, `\x`, HTML
/// entity) until stable, bounded: a structured key arriving as
/// `api%5Fkey` or double-encoded `api%255Fkey` must judge exactly
/// like `api_key` at every surface, so decoding lives in the
/// predicate choke (`normalized_field_name` /
/// `field_name_segments`), not in each caller.
fn decoded_field_name(name: &str) -> String {
    let mut current = name.to_string();
    for _ in 0..3 {
        if !(current.contains('%') || current.contains('\\') || current.contains("&#")) {
            break;
        }
        let next = decode_credential_name(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// Normalized field/header name for credential-shape checks:
/// alphanumeric, lowercase, so `api_key`, `apiKey` and `API-KEY`
/// judge alike. Encoded spellings decode first (see
/// `decoded_field_name`).
pub(crate) fn normalized_field_name(name: &str) -> String {
    decoded_field_name(name)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Name segments for boundary-aware checks: split on non-alphanumerics
/// and camelCase humps, lowercased, so `encryption_key`,
/// `encryptionKey` and `ENCRYPTION-KEY` segment alike while `monkey`
/// stays one segment.
fn field_name_segments(name: &str) -> Vec<String> {
    let decoded = decoded_field_name(name);
    let chars: Vec<char> = decoded.chars().collect();
    let mut segments = Vec::new();
    let mut current = String::new();
    for (i, c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
            continue;
        }
        let boundary = !current.is_empty()
            && c.is_ascii_uppercase()
            && (chars[i - 1].is_ascii_lowercase()
                || chars[i - 1].is_ascii_digit()
                || (chars[i - 1].is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase())));
        if boundary {
            segments.push(std::mem::take(&mut current));
        }
        current.extend(c.to_lowercase());
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

/// Key names that denote a non-secret identifier; exceptions to
/// the `*_key` family only when nothing else in the name is
/// credential-shaped.
const KEY_NAME_EXCEPTIONS: [&str; 15] = [
    "publickey", "promptcachekey", "cachekey", "partitionkey",
    "sortkey", "primarykey", "foreignkey", "idempotencykey",
    "routingkey", "shardkey", "dedupkey", "deduplicationkey",
    "groupkey", "bucketkey", "lookupkey",
];

/// Short credential-family words that count as a whole name
/// segment (the bare `key`/`keys` segment is judged separately,
/// as the one signal a key-name exception may carry).
fn credential_segment_signal(segment: &str) -> bool {
    matches!(
        segment,
        "auth"
            | "auths"
            | "users"
            | "sigs"
            | "passes"
            | "pwds"
            | "otps"
            | "dsns"
            | "mnemonics"
            | "refresh"
            | "keypair"
            | "keypairs"
            | "salt"
            | "salts"
            | "hmac"
            | "hmacs"
            | "login"
            | "logins"
            | "username"
            | "usernames"
            | "creds"
            | "sid"
            | "sids"
            | "seed"
            | "seeds"
            | "user"
            | "pass"
            | "code"
            | "codes"
            | "pin"
            | "pins"
            | "pwd"
            | "otp"
            | "dsn"
            | "sig"
            | "csrf"
            | "xsrf"
            | "mnemonic"
    )
}

/// Signal left after scrubbing a benign word (`tokenizer`,
/// `secretary`) out of a normalized name, as `(other, key)`:
/// the remainder is judged as its own segment against the
/// segment/key family, so concatenated `tokenizerkey` /
/// `secretarysalt` count like their camelCase and separated
/// spellings instead of matching nothing as a whole. A plural
/// benign word leaves its `s` behind (`tokenizerssalt` scrubs
/// to `ssalt`), so the remainder minus one leading `s` is
/// judged too. A family word concatenated with a key or
/// exception name (`tokenizersaltpublickey`, remainder
/// `saltpublickey`) still counts and defeats the exception, as
/// does a bare `key`/`keys` before a family word
/// (`tokenizerkeysalt`, remainder `keysalt`, like separated
/// `key_salt`), while the exception alone
/// (`tokenizerpublickey`) and a bare `key` beside it
/// (`tokenizerkeypublickey`, like separated `key_public_key`)
/// do not.
fn scrubbed_remainder_signal(remainder: &str) -> (bool, bool) {
    let mut other = false;
    let mut key = false;
    for candidate in [Some(remainder), remainder.strip_prefix('s')] {
        let Some(candidate) = candidate else { continue };
        if credential_segment_signal(candidate) {
            other = true;
        }
        if matches!(candidate, "key" | "keys") {
            key = true;
        }
        // Family word beside a family/key/exception name, in
        // either order around an exception. Normalized names
        // are ASCII, so byte splits are char boundaries; the
        // longest such pair (9-byte family word, 16-byte
        // exception) bounds the scan.
        if candidate.len() <= 25 {
            for split in 1..candidate.len() {
                let (prefix, suffix) = candidate.split_at(split);
                if (credential_segment_signal(prefix)
                    && (credential_segment_signal(suffix)
                        || matches!(suffix, "key" | "keys")
                        || KEY_NAME_EXCEPTIONS.contains(&suffix)))
                    || (KEY_NAME_EXCEPTIONS.contains(&prefix)
                        && credential_segment_signal(suffix))
                    || (matches!(prefix, "key" | "keys")
                        && credential_segment_signal(suffix))
                {
                    other = true;
                }
            }
        }
    }
    (other, key)
}

/// The one credential-name family, shared by every surface that
/// decides whether a named value is secret: structured masking,
/// embedded assignments, backup redaction, placeholder
/// detection/clearing and secret-redaction seeding. The copies it
/// replaces diverged (`secret_key_kind` missed `auth.value` /
/// `tokens` / `signature` / `key` / `private` / `webhook` /
/// `connection_string` and the whole `*_key` family), and each gap
/// was a leak in one surface or the other. Long needles match as
/// substrings; short family words (`auth`, `salt(s)`, `hmac(s)`,
/// `login(s)`, `pass`, `code(s)`, `pin(s)`, `pwd`, `otp`, `dsn`,
/// `sig`, `csrf`, `mnemonic`, `key(s)`, `user(name)(s)`, `creds`,
/// `sid`, `seed`) match as a name segment, so `x-auth` /
/// `my_auth` / `x-login` / `x-salt` / `x-hmac` / `backup_codes` /
/// `db_pass` count without `author` / `shipping` / `monkey` /
/// `compass` / `credits` / `consider` doing so. Distinctive
/// concatenated suffixes (`xauth`, `userlogin`, `dbcreds`) count
/// too, as do the ambiguous majors `oauth` / `passkey` (a string
/// value or object leaf under either is credential material;
/// numeric `seed` is exempted in the numeric rule, where it is
/// the sampling parameter).
/// `auth*` counts (`auth_code`, `auth.value`) but `author*` does
/// not; `authentication` counts wherever it sits
/// (`X-Authentication`), as do concatenated `rsakey`/`aeskey`
/// (plurals included). Benign words that merely contain a needle
/// (`tokenizer`, `secretary`) do not count on their own, while a
/// real signal beside them (`tokenizer_token`,
/// `secretary_secret`, concatenated `tokenizerkey` /
/// `secretarysalt`) still does. The `*_key`/`*_keys` family
/// (`encryption_key`,
/// `masterKey`, `hmac-key`, concatenated `encryptionkey`) counts
/// by segment, so `monkey` does not; key names that denote a
/// non-secret identifier (`public_key`, `prompt_cache_key`,
/// `idempotency_key`, …) are the explicit exceptions.
pub(crate) fn credential_shaped_name(name: &str) -> bool {
    let normalized = normalized_field_name(name);
    // Non-secret key identifiers are exceptions only when nothing
    // else in the name is credential-shaped (checked below, once
    // every other signal is known): `public_key` and
    // `prompt_cache_key` stay readable, `secret_public_key`,
    // `token_cache_key`, `pin_public_key` and `code_public_key`
    // do not inherit the exception.
    let exception = KEY_NAME_EXCEPTIONS
        .iter()
        .any(|exception| normalized.ends_with(exception));
    // Scrub benign words that merely contain a needle before the
    // substring/suffix checks below, so `tokenizer`/`secretary`
    // (and plurals) do not over-mask, while a real signal beside
    // them (`tokenizer_token`, `secretaryauth`, `accesstokens`,
    // `clientsecrets`) still counts. No allocation unless a
    // benign word is present.
    let scrubbed: std::borrow::Cow<'_, str> =
        if normalized.contains("tokenizer") || normalized.contains("secretar") {
            std::borrow::Cow::Owned(
                normalized
                    .replace("secretaries", "")
                    .replace("secretary", "")
                    .replace("tokenizer", ""),
            )
        } else {
            std::borrow::Cow::Borrowed(&normalized)
        };
    // When scrubbing actually removed a benign word, the
    // remainder is its own segment for family purposes
    // (`tokenizerkey` leaves `key`, `tokenizerssalt` leaves
    // `ssalt`); without this the segment checks below, which
    // run on the original spelling, see one unmatched segment.
    let (remainder_signal, remainder_key) = if scrubbed.as_ref() != normalized.as_str() {
        scrubbed_remainder_signal(&scrubbed)
    } else {
        (false, false)
    };
    let long_needle = [
        "secret", "token", "password", "passwd", "passphrase",
        "passcode", "apikey",
        "accesskey", "private", "credential", "session", "cookie", "jwt",
        "bearer", "signature", "signing", "webhook", "authorization",
        "authenticate", "authentication", "subscriptionkey", "authcode",
        "connectionstring",
        "encryptionkey", "masterkey", "hmackey", "sharedkey", "clientkey",
        "licensekey", "activationkey", "productkey", "sshkey", "gpgkey",
        "pgpkey", "rsakey", "aeskey", "symmetrickey", "vaultkey",
        "backupkey", "recoverykey",
        "mnemonic",
        "oauth",
        "passkey",
        "seedphrase",
        "recoveryphrase",
        "csrf",
        "xsrf",
        "backupcode",
        "recoverycode",
    ]
    .iter()
    .any(|needle| scrubbed.contains(needle));
    let segments = field_name_segments(name);
    // The bare `key`/`keys` segment is the one signal an
    // exception name is allowed to carry; every other segment
    // signal defeats the exception.
    let key_segment = segments
        .iter()
        .any(|segment| matches!(segment.as_str(), "key" | "keys"));
    let segment_signal = segments
        .iter()
        .any(|segment| credential_segment_signal(segment));
    // Every signal except the bare `key`/`keys` segment itself.
    let other_signal = long_needle
        || segment_signal
        || remainder_signal
        || ["pin", "pwd", "otp", "dsn", "sig", "sigs", "code"]
            .iter()
            .any(|suffix| scrubbed.ends_with(suffix))
        || ["pin", "pwd", "otp", "dsn"]
            .iter()
            .any(|prefix| scrubbed.starts_with(prefix))
        || scrubbed.ends_with("hmac") && scrubbed.len() > 4
        || [
            "auth", "salt", "salts", "login", "logins", "creds", "sid", "seed",
            "users", "refresh", "keypair", "keypairs",
        ]
        .iter()
        .any(|suffix| {
            // Concatenated family suffix (`xauth`, `userlogin`)
            // counts, but a word that merely ends in the letters
            // (`catalogin`, `seasalt`) does not:
            // the prefix must itself be a credential-context word.
            scrubbed.len() > suffix.len()
                && scrubbed.ends_with(suffix)
                && [
                    "x", "my", "user", "proxy", "api", "admin", "client", "account", "db", "app",
                    "service", "basic", "bearer", "token", "session", "cookie", "header", "web",
                    "password", "wallet", "totp", "secret", "private", "mnemonic",
                ]
                .iter()
                .any(|prefix| scrubbed[..scrubbed.len() - suffix.len()].ends_with(prefix))
        })
        || ["dbpass", "userpass", "proxypass", "adminpass", "loginpass"]
            .iter()
            .any(|suffix| scrubbed.ends_with(suffix))
        || (scrubbed.starts_with("auth") && !scrubbed.starts_with("author"));
    if exception && !other_signal {
        return false;
    }
    other_signal || key_segment || remainder_key
}

/// Counter/category kind for a credential-shaped name: the password
/// family (incl. short codes, `pass`, backup/recovery codes and
/// seed phrases) versus everything else. One classification for
/// structured masking and embedded assignments. A bare `code`
/// segment is not password-family on its own (`status_code`), but
/// `codes`/`backup_codes`/`auth_code` are.
pub(crate) fn credential_kind(name: &str) -> &'static str {
    let normalized = normalized_field_name(name);
    let segments = field_name_segments(name);
    let segment_password = segments.iter().any(|segment| {
        matches!(
            segment.as_str(),
            "pass" | "passes"
            | "pin"| "pins"
            | "pwd"| "pwds" | "otp" | "otps" | "codes" | "mnemonic" | "mnemonics")
    });
    if normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("passphrase")
        || normalized.contains("passcode")
        || normalized.contains("seedphrase")
        || normalized.contains("recoveryphrase")
        || normalized.contains("backupcode")
        || normalized.contains("recoverycode")
        || normalized.contains("authcode")
        || matches!(normalized.as_str(), "code" | "codes" | "pass")
        || segment_password
        || ["pin", "pwd", "otp"]
            .iter()
            .any(|code| normalized.ends_with(code) || normalized.starts_with(code))
    {
        "password"
    } else {
        "generic"
    }
}

/// Is this name a numeric *neighbour* of a credential word
/// (`session_window`, `token_count`, `status_code`, schema
/// `maxLength`) rather than the credential leaf itself? Shared
/// by the numeric-secret rule and by nested-object masking,
/// where every numeric leaf under a credential context masks
/// (`password: {value: 123456}`) except these neighbours.
pub(crate) fn credential_numeric_is_neighbour(name: &str) -> bool {
    let segments = field_name_segments(name);
    if segments.last().is_some_and(|last| {
        matches!(
            last.as_str(),
            "window" | "count" | "limit" | "ttl" | "timeout" | "seconds"
                | "second" | "ms" | "millis" | "days" | "day" | "hours"
                | "hour" | "minutes" | "minute" | "size" | "length" | "max"
                | "min" | "version" | "port" | "interval" | "rate" | "expiry"
                | "expires" | "created" | "updated" | "at" | "id" | "ids"
                | "index" | "total" | "used" | "remaining" | "quota" | "budget"
                | "tokens"
        )
    }) {
        return true;
    }
    // A bare numeric `seed` is the sampling parameter, not a
    // secret (`{"seed": 777888999}` must reach the upstream as
    // an integer); a string seed and `seed_phrase` still mask.
    if segments
        .last()
        .is_some_and(|last| matches!(last.as_str(), "seed" | "seeds"))
        && !segments.iter().any(|segment| {
            matches!(
                segment.as_str(),
                "password" | "passphrase" | "mnemonic" | "phrase"
            )
        })
    {
        return true;
    }
    segments.last().is_some_and(|last| last == "code")
        && segments.iter().any(|segment| {
            matches!(
                segment.as_str(),
                "status" | "http" | "error" | "country" | "zip" | "postal"
                    | "area" | "language" | "currency" | "exit" | "response"
            )
        })
}

/// Is a *numeric* value under this name the secret itself
/// (`{"api_key": 123456789}`, `{"backup_codes": [123456]}`), as
/// opposed to configuration that merely sits near a credential
/// word (`session_window`, `token_count`, `status_code`)? One
/// rule for structured masking, embedded assignments and backup
/// redaction.
pub(crate) fn credential_numeric_is_secret(name: &str) -> bool {
    if !credential_shaped_name(name) || credential_numeric_is_neighbour(name) {
        return false;
    }
    let segments = field_name_segments(name);
    if credential_kind(name) == "password" {
        return true;
    }
    let normalized = normalized_field_name(name);
    [
        "apikey", "token", "secret", "credential", "auth", "private",
        "key", "cookie", "session", "jwt", "bearer", "signature",
        "webhook", "salt", "hmac", "login", "username", "csrf", "xsrf",
        "user", "sig", "refresh", "keypair", "dsn",
        "mnemonic", "seedphrase", "creds", "oauth", "passkey",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
        || segments
            .iter()
            .any(|segment| matches!(segment.as_str(), "sid" | "sids"))
}

/// Numeric value in an *embedded* assignment (`seed=123456789`
/// in text, a backup note): the structured sampling-parameter
/// exemption for a bare `seed` does not apply, because embedded
/// text is not the API parameter — backup masking already
/// treated it as a secret while redaction skipped it. Numeric
/// neighbours (`session_window=3600`) stay configuration on
/// both surfaces through this one rule.
pub(crate) fn credential_embedded_numeric_is_secret(name: &str) -> bool {
    if credential_numeric_is_secret(name) {
        return true;
    }
    credential_shaped_name(name)
        && field_name_segments(name)
            .last()
            .is_some_and(|last| matches!(last.as_str(), "seed" | "seeds"))
}

/// The `{name, value}` credential pair (`{"name":"api_key",
/// "value":...}`, env/header/key/param/property/type/id/label
/// name fields, `value`/`val`/`values` value fields): the credential
/// context is the sibling name field's *value*, so neither
/// `name` nor `value` is credential-shaped on its own. One
/// predicate for structured redaction, backup redaction and
/// seeding; returns the pair's credential name when present.
/// Name fields of a `{name, value}` pair: the field whose
/// *value* names the credential. Original spellings first, so a
/// schema `type: "string"` beside `name: "api_key"` never
/// pre-empts the real name field.
pub(crate) const CREDENTIAL_PAIR_NAME_FIELDS: &[&str] = &[
    "name", "key", "header", "env", "variable", "field",
    "param", "parameter", "property", "type", "id", "label",
    "attribute", "var", "envvar", "setting", "option",
];

/// Value fields of a `{name, value}` pair.
pub(crate) const CREDENTIAL_PAIR_VALUE_FIELDS: &[&str] = &[
    "value", "val", "values", "content", "data", "text", "body",
    "payload",
];

/// Compound pair fields count too (`header_name`/`header_value`,
/// `env_name`/`env_value`, TOML dotted `header.name`/
/// `header.value`, `attribute_value`, `meta_content`): the
/// normalized spelling ends in `name` / `value` / `content`.
/// Safe because a pair only forms when the name field's *value*
/// is itself credential-shaped, so `filename: "model"` beside a
/// `value` never pairs.
pub(crate) fn credential_pair_name_field(field: &str) -> bool {
    let normalized = normalized_field_name(field);
    CREDENTIAL_PAIR_NAME_FIELDS.contains(&normalized.as_str())
        || (normalized.len() > 4 && normalized.ends_with("name"))
}

pub(crate) fn credential_pair_value_field(field: &str) -> bool {
    let normalized = normalized_field_name(field);
    CREDENTIAL_PAIR_VALUE_FIELDS.contains(&normalized.as_str())
        || (normalized.len() > 5 && normalized.ends_with("value"))
        || (normalized.len() > 7 && normalized.ends_with("content"))
        || [
            "headerval", "envval", "paramval", "fieldval",
            "attributeval", "cookieval", "configval", "settingval",
        ]
        .contains(&normalized.as_str())
}

/// The pair's credential name and every value-field key as
/// written in the object: duplicate value fields
/// (`{"name":"api_key","value":…,"val":…,"content":…}`) are all
/// credential slots, not just the first. Name fields are tried
/// in the priority order above first (a schema `type: "string"`
/// never pre-empts `name: "api_key"`), then any compound
/// `*_name` field.
pub(crate) fn credential_pair_values(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<(String, Vec<String>)> {
    let mut value_keys: Vec<String> = object
        .keys()
        .filter(|key| credential_pair_value_field(key))
        .cloned()
        .collect();
    value_keys.sort_by_key(|key| {
        CREDENTIAL_PAIR_VALUE_FIELDS
            .iter()
            .position(|field| normalized_field_name(key) == *field)
            .unwrap_or(usize::MAX)
    });
    if value_keys.is_empty() {
        return None;
    }
    let shaped_value = |slot: &serde_json::Value| {
        slot.as_str()
            .filter(|name| credential_shaped_name(name))
            .map(str::to_string)
    };
    for field in CREDENTIAL_PAIR_NAME_FIELDS {
        for (key, slot) in object {
            if normalized_field_name(key) == *field {
                if let Some(name) = shaped_value(slot) {
                    return Some((name, value_keys));
                }
            }
        }
    }
    for (key, slot) in object {
        if credential_pair_name_field(key) {
            if let Some(name) = shaped_value(slot) {
                return Some((name, value_keys));
            }
        }
    }
    None
}

/// Pure shape-metadata leaf under a credential context
/// (`api_key: {type: "string"}`, `auth: {scheme: "bearer"}`):
/// only known enum vocabulary is exempt from masking/seeding.
/// Any other value parked there (`type: "abcdefghij"`) is
/// credential material, exactly as backup redaction (which
/// masks every leaf) already treated it.
pub(crate) fn credential_metadata_is_enum(field: &str, value: &str) -> bool {
    let normalized = normalized_field_name(field);
    if !matches!(
        normalized.as_str(),
        "type" | "kind" | "scheme" | "method" | "format"
    ) {
        return false;
    }
    let value = value.trim().to_ascii_lowercase();
    matches!(
        value.as_str(),
        "string" | "number" | "integer" | "boolean" | "bool"
            | "object" | "array" | "null" | "bearer" | "basic"
            | "token" | "apikey" | "api-key" | "api_key" | "oauth"
            | "oauth2" | "digest" | "negotiate" | "ntlm" | "hmac"
            | "signature" | "password" | "passwd" | "session"
            | "cookie" | "jwt" | "header" | "query" | "body"
            | "form" | "json" | "text" | "plain" | "base64"
            | "hex" | "utf-8" | "utf8" | "sha256" | "sha-256"
            | "md5" | "get" | "post" | "put" | "patch" | "delete"
            | "head" | "options" | "public" | "private"
            | "secret" | "credential" | "credentials" | "auth"
            | "authorization" | "authentication" | "key" | "value"
    )
}

/// Placeholder-ish values that are not secrets (`your-api-key-here`,
/// `<your-password>`, `${API_KEY}`, `********`, …). Judged by whole
/// segments, never by substring: a real secret that merely
/// *contains* `example` / `placeholder` / `changeme` inside a
/// longer token (`sk-examplecanary…`) is still a secret.
pub(crate) fn value_looks_like_placeholder(value: &str) -> bool {
    let trimmed = value.trim().trim_matches(|c| c == '"' || c == '\'');
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || matches!(
            lower.as_str(),
            "null"
                | "none"
                | "true"
                | "false"
                | "redacted"
                | "[redacted]"
                | "<redacted>"
                | "(redacted)"
                | "{redacted}"
                | "masked"
                | "placeholder"
                | "changeme"
                | "example"
                | "todo"
                | "xxx"
                | "xxxx"
                | "your-key"
                | "your_key"
                | "api-key"
                | "api_key"
                | "apikey"
        )
        || lower.starts_with("${")
        || lower.starts_with("{{")
        || lower.starts_with("<%")
        || lower.starts_with("[secret:")
        || (trimmed.chars().count() >= 3
            && trimmed.chars().all(|c| matches!(c, '*' | '•' | 'x' | '.')))
    {
        return true;
    }
    if let Some(inner) = lower
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
    {
        let inner = inner.trim();
        return inner.contains("your")
            || inner.contains("example")
            || inner.contains("placeholder")
            || inner.contains("redacted")
            || inner.contains("changeme")
            || inner.chars().all(|c| c == 'x' || c == '.' || c == '*')
            || credential_shaped_name(inner)
            || inner
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit());
    }
    let segments: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.first().is_some_and(|first| *first == "your") {
        return true;
    }
    let has = |word: &str| segments.contains(&word);
    (has("placeholder") || has("changeme") || has("redacted")) && segments.len() <= 4
        || has("example")
            && segments.iter().any(|segment| {
                matches!(
                    *segment,
                    "key" | "token" | "secret" | "password" | "here" | "value"
                )
            })
        || has("here") && (has("insert") || has("replace") || has("your"))
}

/// Is one URL path/query/fragment segment token-like enough to seed
/// or mask as a credential (`/services/T12345678/B87654321/<token>`,
/// `?x=<token>`, `#<token>`), without swallowing ordinary routing
/// words (`v1`, `chat`, `completions`, `some-model-1`)? Long,
/// digit-bearing or known-prefix segments count; plain words and
/// short model-ish names do not. Colon tokens (bot-token shape
/// `123456789:AAE…`), base64/base64url segments (`+`/`/`/`=`
/// padding, `-`/`_`) and short digit-heavy segments
/// (`a1b2c3d4e5`) count too: webhook paths carry all three.
pub(crate) fn token_like_url_segment(segment: &str) -> bool {
    let segment = segment.trim();
    let lower = segment.to_ascii_lowercase();
    if [
        "sk-", "sk_", "rk_", "whsec_", "ghp_", "gho_", "ghu_", "ghs_",
        "ghr_", "github_pat_", "glpat-", "cfat_", "hf_", "npm_",
        "xoxb-", "xoxp-", "sess_", "ses_", "akia", "aiza",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        && segment.len() >= 12
    {
        return true;
    }
    let digits = segment.chars().filter(|c| c.is_ascii_digit()).count();
    let alpha = segment.chars().any(|c| c.is_ascii_alphabetic());
    let mixed_case = segment.chars().any(|c| c.is_ascii_lowercase())
        && segment.chars().any(|c| c.is_ascii_uppercase());
    // Colon token: numeric id, colon, credential tail (or two
    // long digit-bearing halves). Times (`12:30`) and locale
    // pairs (`en:US`) stay routing.
    if let Some((head, tail)) = segment.split_once(':') {
        let tail_ok = tail.len() >= 8
            && tail
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            && tail.chars().any(|c| c.is_ascii_alphabetic());
        if tail_ok
            && ((head.len() >= 5 && head.chars().all(|c| c.is_ascii_digit()))
                || (head.len() >= 8
                    && head
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    && digits >= 2))
        {
            return true;
        }
    }
    // Base64 / base64url: padding or `+`/`/`/`-`/`_` inside a
    // long mixed segment. A plain long snake_case routing word
    // (no digit, no mixed case) stays routing.
    let core = segment.trim_end_matches('=');
    if core.len() >= 16
        && segment.len() - core.len() <= 2
        && core.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_')
        })
        && alpha
        && (mixed_case || digits >= 2)
        && (segment.len() != core.len()
            || core.contains(['+', '/', '-', '_'])
            || digits >= 2
            || mixed_case)
    {
        return true;
    }
    // Short digit-heavy segment: webhook short tokens. Hyphenated
    // model-ish names and digit-light words stay routing.
    if (8..=11).contains(&segment.len())
        && segment.chars().all(|c| c.is_ascii_alphanumeric())
        && alpha
        && (digits >= 3 || (mixed_case && digits >= 2))
    {
        return true;
    }
    // Pure-alpha long segment: a webhook token need not carry a
    // digit (`/hook/abcdefghijklmnopqrstuv`). A single unbroken
    // letter run this long is not a routing word; hyphenated
    // slugs stay routing.
    if segment.len() >= 20 && segment.chars().all(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    if segment.len() < 10
        || !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'))
    {
        return false;
    }
    alpha
        && ((segment.len() >= 12 && digits >= 3)
            || (segment.len() >= 16 && digits >= 1)
            || (segment.len() >= 20 && mixed_case)
            || segment.len() >= 32)
}

/// One embedded credential assignment (`"api_key": "…"`,
/// `master_key\t=\t…`, `'hmac_key': '…'`) found in free text: the
/// name as written (decoded when percent/unicode-escaped) and the
/// byte span of its value (inside the quotes when quoted).
pub(crate) struct CredentialAssignment {
    pub name: String,
    pub value_start: usize,
    pub value_end: usize,
    pub quoted: bool,
    /// `=`/`:=`/`=>` rather than a bare `:` — an explicit
    /// assignment, not prose (`token: expired`).
    pub explicit_eq: bool,
    /// The span is a YAML anchor definition referenced by an
    /// alias value (`api_key: *a` where `x: &a <secret>`): the
    /// span may sit before the assignment itself.
    pub alias_definition: bool,
}

/// Decode the spellings a credential name can arrive in:
/// percent-encoding (`api%5Fkey`), JSON unicode escapes
/// (`\u0061pi_key`, `api\u005fkey`), `\x5f` and HTML entities
/// (`api&#95;key`). Anything undecodable stays literal.
fn decode_credential_name(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        let decoded: Option<(char, usize)> = if rest.starts_with('%')
            && rest.len() >= 3
            && rest[1..3].chars().all(|c| c.is_ascii_hexdigit())
        {
            u8::from_str_radix(&rest[1..3], 16)
                .ok()
                .map(|byte| (byte as char, 3))
        } else if rest.starts_with("\\u")
            && rest.len() >= 6
            && rest[2..6].chars().all(|c| c.is_ascii_hexdigit())
        {
            u32::from_str_radix(&rest[2..6], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| (c, 6))
        } else if rest.starts_with("\\x")
            && rest.len() >= 4
            && rest[2..4].chars().all(|c| c.is_ascii_hexdigit())
        {
            u8::from_str_radix(&rest[2..4], 16)
                .ok()
                .map(|byte| (byte as char, 4))
        } else if rest.starts_with("&#") {
            rest.find(';').and_then(|end| {
                let body = &rest[2..end];
                let code = body
                    .strip_prefix(['x', 'X'])
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .unwrap_or_else(|| body.parse::<u32>());
                code.ok().and_then(char::from_u32).map(|c| (c, end + 1))
            })
        } else {
            None
        };
        match decoded {
            Some((c, len)) => {
                out.push(c);
                i += len;
            }
            None => {
                let c = rest.chars().next().unwrap_or('\0');
                out.push(c);
                i += c.len_utf8().max(1);
                let _ = bytes;
            }
        }
    }
    out
}

/// Words that may join a spaced bare name (`api key`, `access
/// token`, `client secret`, `seed phrase`).
fn spaced_name_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "api"
            | "key"
            | "keys"
            | "access"
            | "token"
            | "tokens"
            | "client"
            | "secret"
            | "auth"
            | "password"
            | "passwd"
            | "private"
            | "session"
            | "cookie"
            | "credential"
            | "credentials"
            | "bearer"
            | "refresh"
            | "signing"
            | "encryption"
            | "master"
            | "hmac"
            | "subscription"
            | "webhook"
            | "connection"
            | "string"
            | "backup"
            | "recovery"
            | "code"
            | "codes"
            | "pin"
            | "pins"
            | "pass"
            | "login"
            | "user"
            | "seed"
            | "phrase"
            | "mnemonic"
            | "csrf"
            | "salt"
            | "salts"
            | "logins"
            | "usernames"
            | "hmacs"
            | "creds"
            | "sid"
            | "oauth"
            | "passkey"
            | "my"
            | "x"
            | "users"
            | "sigs"
            | "passes"
            | "keypair"
            | "header"
            | "env"
            | "attribute"
            | "name"
            | "value"
            | "content"
            | "param"
            | "field"
            | "variable"
            | "property"
            | "label"
            | "type"
    )
}

/// One field value span in a `{name, value}` pair: quoted
/// interior, balanced object/array, or a bare token. Returns
/// (value_start, value_end, quoted, after).
fn pair_value_span(text: &str, start: usize) -> Option<(usize, usize, bool, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r')) {
        i += 1;
    }
    if matches!(bytes.get(i), Some(b'"' | b'\'' | b'`')) {
        let quote = bytes[i];
        let value_start = i + 1;
        let mut j = value_start;
        while j < text.len() && bytes[j] != b'\n' {
            if bytes[j] == quote && bytes[j - 1] != b'\\' {
                return Some((value_start, j, true, j + 1));
            }
            j += 1;
        }
        return None;
    }
    if bytes.get(i) == Some(&b'\n') {
        // YAML block value (`values:\n  - <secret>`, indented
        // scalar/mapping): following indented or list lines are
        // the value whole.
        let mut line = i + 1;
        let mut value_start: Option<usize> = None;
        let mut value_end = i;
        loop {
            let mut content = line;
            while matches!(bytes.get(content), Some(b' ' | b'\t' | b'\r')) {
                content += 1;
            }
            let mut eol = content;
            while eol < text.len() && bytes[eol] != b'\n' {
                eol += 1;
            }
            if content == eol {
                if value_start.is_none() && eol < text.len() {
                    line = eol + 1;
                    continue;
                }
                break;
            }
            let list_item = bytes.get(content) == Some(&b'-')
                && matches!(bytes.get(content + 1), Some(b' ' | b'\t'));
            if content == line && !list_item {
                break;
            }
            if value_start.is_none() {
                value_start = Some(content);
            }
            value_end = eol;
            if eol >= text.len() {
                break;
            }
            line = eol + 1;
        }
        return value_start.map(|start| (start, value_end, false, value_end));
    }
    if matches!(bytes.get(i), Some(b'{' | b'[')) {
        let mut depth = 0usize;
        let mut quote: Option<u8> = None;
        let mut j = i;
        while j < text.len() {
            let b = bytes[j];
            match quote {
                Some(q) => {
                    if b == b'\\' {
                        j += 1;
                    } else if b == q {
                        quote = None;
                    }
                }
                None => match b {
                    b'"' | b'\'' => quote = Some(b),
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, j + 1, false, j + 1));
                        }
                    }
                    _ => {}
                },
            }
            j += 1;
        }
        return None;
    }
    if bytes.get(i) == Some(&b'-')
        && matches!(bytes.get(i + 1), Some(b' ' | b'\t'))
    {
        // YAML list value reached after the separator's
        // whitespace skip (`values:\n  - <secret>`): the list
        // lines are the value whole.
        let mut line = i;
        let mut value_end;
        loop {
            let mut eol = line;
            while eol < text.len() && bytes[eol] != b'\n' {
                eol += 1;
            }
            value_end = eol;
            if eol >= text.len() {
                break;
            }
            let mut content = eol + 1;
            while matches!(bytes.get(content), Some(b' ' | b'\t' | b'\r')) {
                content += 1;
            }
            let list_item = bytes.get(content) == Some(&b'-')
                && matches!(bytes.get(content + 1), Some(b' ' | b'\t'));
            if content == eol + 1 && !list_item {
                break;
            }
            if content >= text.len() || bytes.get(content) == Some(&b'\n') {
                break;
            }
            line = content;
        }
        return Some((i, value_end, false, value_end));
    }
    let value_start = i;
    while bytes.get(i).is_some_and(|b| {
        !b.is_ascii_whitespace() && !matches!(b, b',' | b'}' | b']' | b';')
    }) {
        // `name=api_key&value=…` / `name=api_key|value=…`: an
        // `&`/`|` that introduces the next pair field is a
        // separator, not part of this value; an interior `&`
        // in a secret (`value=canary&more123`) is not.
        if matches!(bytes[i], b'&' | b'|') && i > value_start {
            let mut k = i + 1;
            while matches!(bytes.get(k), Some(b' ' | b'\t')) {
                k += 1;
            }
            if matches!(bytes.get(k), Some(b'"' | b'\'' | b'`')) {
                k += 1;
            }
            let key_start = k;
            while bytes.get(k).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
            }) {
                k += 1;
            }
            let key = &text[key_start..k];
            let mut m = k;
            if matches!(bytes.get(m), Some(b'"' | b'\'' | b'`')) {
                m += 1;
            }
            while matches!(bytes.get(m), Some(b' ' | b'\t')) {
                m += 1;
            }
            if !key.is_empty()
                && (credential_pair_name_field(key)
                    || credential_pair_value_field(key))
                && matches!(bytes.get(m), Some(b':' | b'='))
            {
                break;
            }
        }
        i += 1;
    }
    if i == value_start {
        return None;
    }
    Some((value_start, i, false, i))
}

/// `{name, value}` pair assignment in embedded text, either
/// field order, unrelated fields between (`{"name":"api_key",
/// "type":"string","value":...}`). `i` sits just after the
/// first field's name; the returned span is the `value` field's
/// value, judged under the pair's credential name.
fn credential_pair_assignment(
    text: &str,
    i: usize,
    first_field: &str,
) -> Option<CredentialAssignment> {
    let bytes = text.as_bytes();
    // Whitespace and YAML comments (`name: api_key # set this`
    // then `value: …` on the next line, or a comment line
    // between the fields) are pair whitespace.
    let skip_ws = |mut j: usize| loop {
        while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            j += 1;
        }
        if bytes.get(j) == Some(&b'#')
            && (j == 0
                || matches!(bytes[j - 1], b' ' | b'\t' | b'\r' | b'\n'))
        {
            while j < text.len() && bytes[j] != b'\n' {
                j += 1;
            }
            continue;
        }
        break j;
    };
    let separator = |j: usize| -> Option<usize> {
        let spaced = skip_ws(j);
        match bytes.get(spaced) {
            Some(b':') => Some(skip_ws(spaced + 1)),
            Some(b'=') => {
                let k = if bytes.get(spaced + 1) == Some(&b'>') {
                    spaced + 2
                } else {
                    spaced + 1
                };
                Some(skip_ws(k))
            }
            // Space form (`name api_key value …`): whitespace
            // alone separates a pair field from its value.
            _ if spaced > j && bytes.get(spaced).is_some() => Some(spaced),
            _ => None,
        }
    };
    let field_key = |j: usize| -> Option<(String, usize)> {
        let j = skip_ws(j);
        if matches!(bytes.get(j), Some(b'"' | b'\'' | b'`')) {
            let (start, end, _, after) = pair_value_span(text, j)?;
            Some((text[start..end].to_string(), after))
        } else {
            let start = j;
            let mut k = j;
            // Dotted TOML fields (`header.name`, `header.value`)
            // are one field key.
            while bytes.get(k).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
            }) {
                k += 1;
            }
            while k > start && bytes[k - 1] == b'.' {
                k -= 1;
            }
            if k == start {
                None
            } else {
                Some((text[start..k].to_string(), k))
            }
        }
    };
    let first_value_at = separator(i)?;
    let (first_start, first_end, first_quoted, mut after) =
        pair_value_span(text, first_value_at)?;
    let first_is_value = credential_pair_value_field(first_field);
    let mut pair_name: Option<String> = None;
    // Every duplicate value field is a credential slot; the
    // returned span covers first..last so one assignment masks
    // them all on surfaces that take a single span.
    let mut value_spans: Vec<(usize, usize, bool)> = Vec::new();
    if first_is_value {
        value_spans.push((first_start, first_end, first_quoted));
    } else {
        let candidate = &text[first_start..first_end];
        if !credential_shaped_name(candidate) {
            return None;
        }
        pair_name = Some(candidate.to_string());
    }
    for _ in 0..16 {
        let complete = pair_name.is_some() && !value_spans.is_empty();
        // Field separators: JSON comma, semicolon / ampersand /
        // pipe pairs (`name=api_key&value=...`,
        // `name=api_key|value=...`), space
        // (`name=api_key value=...`) and YAML/TOML newlines
        // with comments (`name: api_key # c\nvalue: ...`, list
        // items included).
        let j = skip_ws(after);
        let crossed = j > after;
        let mut field_at = j;
        if matches!(bytes.get(j), Some(b',' | b';' | b'&' | b'|')) {
            field_at = j + 1;
        } else if crossed {
            if bytes.get(field_at) == Some(&b'-')
                && matches!(bytes.get(field_at + 1), Some(b' ' | b'\t'))
            {
                field_at += 2;
            }
        } else {
            break;
        }
        let Some((key, key_after)) = field_key(field_at) else {
            break;
        };
        let is_pair_field = credential_pair_name_field(&key)
            || credential_pair_value_field(&key);
        // Once the pair is complete only further pair fields
        // (duplicates) extend it; an unrelated field ends it.
        if complete && !is_pair_field {
            break;
        }
        let Some(value_at) = separator(key_after) else {
            break;
        };
        let Some((start, end, quoted, next)) = pair_value_span(text, value_at) else {
            break;
        };
        after = next;
        if credential_pair_value_field(&key) {
            value_spans.push((start, end, quoted));
        } else if credential_pair_name_field(&key) && pair_name.is_none() {
            let candidate = &text[start..end];
            if credential_shaped_name(candidate) {
                pair_name = Some(candidate.to_string());
            }
        }
    }
    let name = pair_name?;
    if value_spans.is_empty() {
        return None;
    }
    let value_start = value_spans.iter().map(|span| span.0).min()?;
    let value_end = value_spans.iter().map(|span| span.1).max()?;
    let quoted = value_spans.iter().all(|span| span.2)
        || value_spans.len() > 1;
    if !assignment_value_is_secret(&text[value_start..value_end]) {
        return None;
    }
    Some(CredentialAssignment {
        name,
        value_start,
        value_end,
        quoted,
        explicit_eq: true,
        alias_definition: false,
    })
}

/// May a CLI flag's space-form value start here? Anything but a
/// following flag: `-v` / `--verbose` are flags, `-<secret>`
/// (single dash, long token) and `--<token-with-digit-or-underscore>`
/// are dash-leading credential values.
fn cli_space_value_ok(text: &str, i: usize) -> bool {
    let bytes = text.as_bytes();
    if bytes.get(i) != Some(&b'-') {
        return bytes.get(i).is_some();
    }
    let mut end = i;
    while bytes.get(end).is_some_and(|b| {
        !b.is_ascii_whitespace() && !matches!(b, b',' | b';' | b')' | b']' | b'}' | b'>')
    }) {
        end += 1;
    }
    let token = &text[i..end];
    // A following known flag is not the value (`--api-key
    // --verbose`, `--api-key -v`); any other dash-leading token
    // of credential length is (`--api-key --abcdefghij`,
    // `--api-key -abcde`).
    let rest = token.trim_start_matches('-');
    let known_flag = matches!(
        rest.to_ascii_lowercase().as_str(),
        "v" | "verbose" | "help" | "version" | "quiet" | "silent"
            | "debug" | "force" | "dry-run" | "output" | "input"
            | "config" | "model" | "url" | "host" | "port"
            | "user" | "username" | "password" | "passwd" | "token"
            | "api-key" | "apikey" | "api_key" | "secret" | "auth"
            | "header" | "data" | "json" | "format" | "timeout"
            | "retries" | "insecure" | "location" | "fail"
    );
    if known_flag {
        return false;
    }
    if token.starts_with("--") {
        rest.len() >= 8
            || (rest.len() >= 6
                && rest.chars().any(|c| c.is_ascii_digit() || c == '_'))
    } else {
        token.len() >= 6
    }
}

/// Parse a credential assignment starting at `start` (the name, or
/// its opening quote/bracket). The one embedded-assignment grammar
/// for secret-redaction detection and backup redaction: quoted,
/// spaced, indexed ( `api_keys[0]`, `["api_key"]`) and encoded
/// (`api%5Fkey`, `\u0061pi_key`) names, space/tab around
/// `=`/`:`/`:=`/`=>`, quoted values captured whole (spaces and any
/// charset, brace/angle-wrapped included), unquoted values
/// captured across the full secret charset and across interior
/// delimiters (`;`/`,`/`&`/`|` flanked by secret characters) up to/
// whitespace or a structural delimiter. YAML values count: a
/// same-indent or indented list, a nested mapping block
/// (`auth:\n  value: …`), a comment line before the value
/// (`api_key: # set this\n  …`) and block scalars (`api_key: |`).
/// Connection strings, DSNs and webhook URLs capture to whitespace
/// so their `;`/`&` separators cannot truncate the secret. Scheme
/// words (`Authorization: Bearer …`), literals (`private: true`),
/// template references (`${API_KEY}`) and already-masked labels
/// are not assignments.
pub(crate) fn credential_assignment_at(
    text: &str,
    start: usize
) -> Option<CredentialAssignment> {
    let bytes = text.as_bytes();
    if start > 0 && bytes[start - 1] == b'[' && text[start..].starts_with("SECRET:") {
        if let Some(close) = text[start..].find(']') {
            if !text[start..start + close].contains(char::is_whitespace) {
                return None;
            }
        }
    }
    let mut i = start;
    // `curl -u user:pass` / `-uuser:pass` / `-su user:pass` /
    // `--user user:pass`, and the proxy forms `-U` /
    // `--proxy-user`: the short flag carries no credential
    // name, so the curl context on the same logical line
    // (backslash line continuations joined, before the flag
    // and before its value) is the context. Other tools' `-u`
    // (`sudo -u deploy`) is not a credential.
    if bytes.get(i) == Some(&b'-')
        && (i == 0
            || bytes[i - 1].is_ascii_whitespace()
            || matches!(bytes[i - 1], b';' | b'&' | b'|' | b'(' | b'`' | b'"' | b'\''))
    {
        let mut line_start = text[..i].rfind('\n').map(|at| at + 1).unwrap_or(0);
        while line_start > 0 {
            let prev_end = line_start - 1;
            let prev_start = text[..prev_end]
                .rfind('\n')
                .map(|at| at + 1)
                .unwrap_or(0);
            let prev = text[prev_start..prev_end].trim_end();
            if prev.ends_with('\\') {
                line_start = prev_start;
            } else {
                break;
            }
        }
        let curl_context = text[line_start..i]
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("curl"));
        if curl_context {
            // Skip inline whitespace and `\<newline>`
            // continuations between flag and value.
            let skip_value_ws = |mut j: usize| loop {
                while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'\\')
                    && matches!(bytes.get(j + 1), Some(b'\n' | b'\r'))
                {
                    j += 1;
                    while matches!(bytes.get(j), Some(b'\r' | b'\n')) {
                        j += 1;
                    }
                    continue;
                }
                break j;
            };
            let long_flag = ["--proxy-user", "--user"].iter().find_map(|flag| {
                (text[i..].starts_with(flag)
                    && matches!(
                        bytes.get(i + flag.len()),
                        None | Some(b'=' | b' ' | b'\t' | b'\\')
                    ))
                .then_some(flag.len())
            });
            let value_at = if let Some(flag_len) = long_flag {
                let mut j = i + flag_len;
                if bytes.get(j) == Some(&b'=') {
                    j += 1;
                }
                Some(skip_value_ws(j))
            } else if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
                let mut j = i + 1;
                while bytes.get(j).is_some_and(|b| {
                    matches!(b, b's' | b'S' | b'v' | b'k' | b'i' | b'I' | b'L' | b'f')
                }) {
                    j += 1;
                }
                if matches!(bytes.get(j), Some(b'u' | b'U')) {
                    j += 1;
                    if bytes.get(j) == Some(&b'=') {
                        j += 1;
                    }
                    Some(skip_value_ws(j))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(value_at) = value_at {
                if let Some((value_start, mut value_end, quoted, _)) =
                    pair_value_span(text, value_at)
                {
                    while value_end > value_start
                        && matches!(
                            bytes[value_end - 1],
                            b'.' | b',' | b';' | b'!' | b'?' | b')' | b']' | b'}' | b'>'
                        )
                    {
                        value_end -= 1;
                    }
                    let value = &text[value_start..value_end];
                    if value.len() >= 4 && assignment_value_is_secret(value) {
                        return Some(CredentialAssignment {
                            name: "authorization".to_string(),
                            value_start,
                            value_end,
                            quoted,
                            explicit_eq: true,
                            alias_definition: false,
                        });
                    }
                }
                return None;
            }
        }
    }
    // XML element content: `<api_key>...</api_key>`,
    // `<x:api_key type="x">...</x:api_key>`, CDATA included. The
    // credential context is the element name; a non-credential
    // element returns None so a credential attribute or nested
    // credential element is still found by the scanner.
    if bytes.get(i) == Some(&b'<')
        && bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        let mut j = i + 1;
        while bytes.get(j).is_some_and(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
        }) {
            j += 1;
        }
        let element = &text[i + 1..j];
        // Opening-tag attributes: a credential can ride in a
        // `value=` attribute on a shaped element
        // (`<api_key value="..."/>`, unterminated included), in a
        // `{name, value}` attribute pair on any element
        // (`<entry name="api_key" value="..."/>`,
        // `<input type="password" value="..."/>`), or under a
        // credential-shaped attribute name itself.
        let mut attrs: Vec<(String, usize, usize, bool)> = Vec::new();
        let mut k = j;
        let mut self_closing = false;
        let mut tag_end: Option<usize> = None;
        loop {
            while matches!(bytes.get(k), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                k += 1;
            }
            match bytes.get(k) {
                None => break,
                Some(b'>') => {
                    tag_end = Some(k);
                    break;
                }
                Some(b'/') if bytes.get(k + 1) == Some(&b'>') => {
                    self_closing = true;
                    tag_end = Some(k + 1);
                    break;
                }
                Some(_) if k - i > 4096 => return None,
                Some(_) => {}
            }
            let attr_start = k;
            while bytes.get(k).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
            }) {
                k += 1;
            }
            if k == attr_start {
                k += 1;
                continue;
            }
            let attr = text[attr_start..k].to_string();
            while matches!(bytes.get(k), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                k += 1;
            }
            if bytes.get(k) != Some(&b'=') {
                continue;
            }
            k += 1;
            while matches!(bytes.get(k), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                k += 1;
            }
            if matches!(bytes.get(k), Some(b'"' | b'\'' | b'`')) {
                let quote = bytes[k];
                let value_start = k + 1;
                let mut end = value_start;
                while end < text.len() && bytes[end] != quote {
                    end += 1;
                }
                attrs.push((attr, value_start, end, true));
                k = (end + 1).min(text.len());
            } else {
                let value_start = k;
                while bytes.get(k).is_some_and(|b| {
                    !b.is_ascii_whitespace()
                        && *b != b'>'
                        && !(*b == b'/' && bytes.get(k + 1) == Some(&b'>'))
                }) {
                    k += 1;
                }
                if k > value_start {
                    attrs.push((attr, value_start, k, false));
                }
            }
        }
        let attr_assignment = |name: String, at: usize| {
            let (_, value_start, value_end, quoted) = attrs[at].clone();
            CredentialAssignment {
                name,
                value_start,
                value_end,
                quoted,
                explicit_eq: true,
                alias_definition: false,
            }
        };
        // Credential context for this element: a pair name
        // attribute (`<entry key="api_key">…</entry>`,
        // `<property name="password">…</property>`,
        // `<meta name="api_key" content="…">`) or a shaped
        // element name (`<api_key content="…"/>`).
        let pair_name = attrs.iter().find_map(|(attr, start, end, _)| {
            (credential_pair_name_field(attr)
                && credential_shaped_name(&text[*start..*end]))
            .then(|| text[*start..*end].to_string())
        });
        let context_name = pair_name.clone().or_else(|| {
            credential_shaped_name(element).then(|| element.to_string())
        });
        // Value attributes (`value`/`val`/`content`/…),
        // duplicates included: the span covers first..last.
        let value_attrs: Vec<usize> = attrs
            .iter()
            .enumerate()
            .filter(|(_, (attr, start, end, _))| {
                credential_pair_value_field(attr)
                    && assignment_value_is_secret(&text[*start..*end])
            })
            .map(|(at, _)| at)
            .collect();
        if let (Some(name), false) = (&context_name, value_attrs.is_empty()) {
            let value_start = value_attrs
                .iter()
                .map(|at| attrs[*at].1)
                .min()
                .unwrap_or(0);
            let value_end = value_attrs
                .iter()
                .map(|at| attrs[*at].2)
                .max()
                .unwrap_or(0);
            return Some(CredentialAssignment {
                name: name.clone(),
                value_start,
                value_end,
                quoted: true,
                explicit_eq: true,
                alias_definition: false,
            });
        }
        if let Some(at) = attrs.iter().position(|(attr, start, end, _)| {
            credential_shaped_name(attr)
                && assignment_value_is_secret(&text[*start..*end])
                // A pair name attribute's value is a name, not
                // the secret (`<entry key="password">…</entry>`,
                // `<entry key="model">…</entry>`): the content
                // or value attribute carries the credential.
                && !(credential_pair_name_field(attr)
                    && (!self_closing || !value_attrs.is_empty()))
        }) {
            return Some(attr_assignment(attrs[at].0.clone(), at));
        }
        let context_name = context_name?;
        if self_closing {
            return None;
        }
        let k = tag_end?;
        let content_start = k + 1;
        let content_assignment = |value_start: usize, value_end: usize| {
            CredentialAssignment {
                name: context_name.clone(),
                value_start,
                value_end,
                quoted: true,
                explicit_eq: true,
                alias_definition: false,
            }
        };
        if text[content_start..].starts_with("<![CDATA[") {
            // CDATA content, terminated or not, with or without
            // the closing element (`<entry key="api_key">
            // <![CDATA[…]]>` at EOF included).
            let value_start = content_start + "<![CDATA[".len();
            let raw_end = text[value_start..]
                .find("]]>")
                .map(|close| value_start + close)
                .unwrap_or(text.len());
            let raw = &text[value_start..raw_end];
            let trimmed = raw.trim();
            if trimmed.len() >= 4 && assignment_value_is_secret(trimmed) {
                let start = value_start + (raw.len() - raw.trim_start().len());
                return Some(content_assignment(start, start + trimmed.len()));
            }
            return None;
        }
        // Matching closing tag, nesting-aware: nested markup
        // (`<api_key><value>...</value></api_key>`) is the value
        // whole, like a YAML nested block. An angle placeholder
        // (`<your-password>`, `<api_key>`) has no closing tag and
        // its following prose is not a value.
        let mut depth = 1usize;
        let mut scan = content_start;
        let mut found_end: Option<usize> = None;
        while let Some(rel) = text[scan..].find('<') {
            let at = scan + rel;
            if text[at..].starts_with("<![CDATA[") {
                let Some(end) = text[at..].find("]]>") else {
                    break;
                };
                scan = at + end + 3;
                continue;
            }
            let closing = bytes.get(at + 1) == Some(&b'/');
            let tag_start = at + 1 + usize::from(closing);
            let mut tag_end = tag_start;
            while bytes.get(tag_end).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
            }) {
                tag_end += 1;
            }
            if &text[tag_start..tag_end] == element {
                if closing {
                    depth -= 1;
                    if depth == 0 {
                        found_end = Some(at);
                        break;
                    }
                } else if let Some(gt) = text[tag_end..].find('>') {
                    if bytes[tag_end + gt - 1] != b'/' {
                        depth += 1;
                    }
                }
            }
            scan = at + 1;
        }
        let Some(value_end) = found_end else {
            // Unterminated element at EOF or before a mismatched
            // tag. Nested markup content
            // (`<api_key><value>…</value>` at EOF, CDATA nested
            // included) is the value whole; a single token is
            // the value; pair-context content
            // (`<entry key="api_key">…`) masks its first token
            // even with prose after. Following prose after a
            // bare shaped placeholder stays readable.
            let raw = &text[content_start..];
            let trimmed = raw.trim();
            let value_start =
                content_start + (raw.len() - raw.trim_start().len());
            if trimmed.starts_with('<') {
                if trimmed.len() >= 4 && assignment_value_is_secret(trimmed) {
                    return Some(content_assignment(
                        value_start,
                        value_start + trimmed.len(),
                    ));
                }
                return None;
            }
            let raw_end = text[content_start..]
                .find('<')
                .map(|rel| content_start + rel)
                .unwrap_or(text.len());
            let head = &text[content_start..raw_end];
            let head_trimmed = head.trim();
            let first_token = head_trimmed
                .split(char::is_whitespace)
                .next()
                .unwrap_or("");
            let token = if pair_name.is_some() {
                first_token
            } else if head_trimmed.contains(char::is_whitespace) {
                ""
            } else {
                head_trimmed
            };
            if token.len() >= 4 && assignment_value_is_secret(token) {
                let start =
                    content_start + (head.len() - head.trim_start().len());
                return Some(content_assignment(start, start + token.len()));
            }
            return None;
        };
        let raw = &text[content_start..value_end];
        let trimmed = raw.trim();
        if trimmed.is_empty() || !assignment_value_is_secret(trimmed) {
            return None;
        }
        let value_start = content_start + (raw.len() - raw.trim_start().len());
        return Some(content_assignment(
            value_start,
            value_start + trimmed.len(),
        ));
    }
    // Bracket notation: `["api_key"] = ...`.
    let mut bracket_name = false;
    if bytes.get(i) == Some(&b'[') && matches!(bytes.get(i + 1), Some (b'"' | b'\'')) {
        bracket_name = true;
        i += 1;
    }
    let mut name_quote: Option<u8> = None;
    let mut escaped = false;
    if matches!(bytes.get(i), Some(b'"' | b'\'' | b'`')) {
        name_quote = Some(bytes[i]);
        escaped = i > 0 && bytes[i - 1] == b'\\';
        i += 1;
    }
    let name_start = i;
    let name_end;
    if let Some(quote) = name_quote {
        // Quoted name: spaces and encoded spellings allowed inside
        // (`"api key"`, `"api%5Fkey"`, `"\u0061pi_key"`).
        let mut j = i;
        loop {
            match bytes.get(j) {
                None | Some(b'\n') => return None,
                Some(b) if *b == quote && !(escaped && bytes[j - 1] == b'\\') => {
                    // The escaped form closes as `\"`; a bare quote
                    // inside an escaped name is content.
                    if escaped {
                        j += 1;
                        continue;
                    }
                    break;
                }
                Some(b'\\') if escaped && bytes.get(j + 1) == Some(&quote) => {
                    break;
                }
                Some(_) => j += 1,
            }
            if j - name_start > 96 {
                return None;
            }
        }
        name_end = j;
        i = if escaped { j + 2 } else { j + 1 };
        if bracket_name {
            if bytes.get(i) != Some(&b']') {
                return None;
            }
            i += 1;
        }
    } else {
    if !bytes.get(i).is_some_and(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\\' | b'%')
    }) {
        return None;
    }
    while bytes
        .get(i)
        .is_some_and(|b| { b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%' | b'\\' | b'&' | b'#' | b';')
        })
    {
            // `&#95;` entity characters only continue an entity.
            if bytes[i] == b'&' && bytes.get(i + 1) != Some(&b'#') {
                break;
            }
            if matches!(bytes[i], b'#' | b';') && !text[name_start..i].contains("&#") {
                break;
            }
        i += 1;
    }
    // Spaced bare name (`api key = …`, `access token: …`): only
        // credential-family words may join, and only onto a family
        // word, so prose (` the token: …`) cannot absorb words.
    let first_word = decode_credential_name(&text[name_start..i]);
        // Pair fields never absorb the next word: in
        // `name api_key value …` the credential name is the
        // pair field's value, not part of the field name.
        let family_start = !credential_pair_name_field(&first_word)
            && !credential_pair_value_field(&first_word)
            && (credential_shaped_name(&first_word)
            || first_word
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(spaced_name_word));
        loop {
            if !family_start {
                break;
    }
            let mut j = i;
    while matches!(bytes.get(j), Some(b' ' | b'\t')) {
                j += 1;
            }
            if j == i {
                break;
            }
            let word_start = j;
            while bytes.get(j).is_some_and(|b| b.is_ascii_alphanumeric()) {
                j += 1;
            }
            let word = &text[word_start..j];
            if word.is_empty() || !spaced_name_word(word) {
                break;
            }
            // The joined name must still be heading for a separator.
            let mut k = j;
            while matches!(bytes.get(k), Some(b' ' | b'\t')) {
                k += 1;
            }
            if !matches!(bytes.get(k), Some(b'=' | b':' | b'[')) && !spaced_name_word(word) {
                break;
            }
            i = j;
    }
        let mut end = i;
        while end > name_start && matches!(bytes[end - 1], b'-' | b'.') {
            end -= 1;
    }
        name_end = end;
    }
    let raw_name =text[name_start..name_end].trim();
    let mut name = decode_credential_name(raw_name);
    if name.is_empty() {
        return None;
    }
    // `{name, value}` pair: context is the name field's value.
    if credential_pair_name_field(&name) || credential_pair_value_field(&name) {
        if let Some(pair) = credential_pair_assignment(text, i, &name) {
            return Some(pair);
        }
        if !credential_shaped_name(&name) {
            return None;
        }
        // Pair-name field whose value is a plain identifier
        // naming something non-credential, in structural
        // context (`<entry key="model">`, `{"key":"theme",…}`):
        // the value is a label, not a secret. A standalone
        // `key=<token>` at prose end still masks below.
        if credential_pair_name_field(&name) {
            let mut j = i;
            while matches!(bytes.get(j), Some(b' ' | b'\t')) {
                j += 1;
            }
            if matches!(bytes.get(j), Some(b'=' | b':')) {
                j += 1;
                while matches!(bytes.get(j), Some(b' ' | b'\t')) {
                    j += 1;
                }
                if let Some((vs, ve, _, after)) = pair_value_span(text, j) {
                    let value = &text[vs..ve];
                    let identifier = !value.is_empty()
                        && value.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
                        })
                        && !value.chars().any(|c| c.is_ascii_digit());
                    let mut k = after;
                    while matches!(bytes.get(k), Some(b' ' | b'\t')) {
                        k += 1;
                    }
                    if identifier
                        && !credential_shaped_name(value)
                        && matches!(
                            bytes.get(k),
                            Some(b'>' | b',' | b'}' | b']' | b';' | b'&' | b'|')
                        )
                    {
                        return None;
                    }
                }
            }
        }
    }
    let mut bracket_root = false;
    if !credential_shaped_name(&name) {
        // Bracket/dotted root: `config["api_key"] = ...`,
        // `os.environ["API_KEY"] = ...`, `settings[0].token = ...`.
        // The credential context is the shaped path segment;
        // an unshaped path (`config["model"]`) is not one.
        let mut j = i;
        let mut found: Option<String> = None;
        loop {
            while matches!(bytes.get(j), Some(b' ' | b'\t')) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'[') {
                let mut k = j + 1;
                while k < text.len() && bytes[k] != b']' && bytes[k] != b'\n' {
                    k += 1;
                }
                if bytes.get(k) != Some(&b']') || k - j > 64 {
                    break;
                }
                let inner = text[j + 1..k]
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'');
                if inner.is_empty()
                    || !inner.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
                    })
                {
                    break;
                }
                bracket_root = true;
                j = k + 1;
                if credential_shaped_name(inner) {
                    found = Some(inner.to_string());
                    break;
                }
                continue;
            }
            if bytes.get(j) == Some(&b'.')
                && bytes
                    .get(j + 1)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                let mut k = j + 1;
                while bytes
                    .get(k)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    k += 1;
                }
                bracket_root = true;
                let segment = &text[j + 1..k];
                j = k;
                if credential_shaped_name(segment) {
                    found = Some(segment.to_string());
                    break;
                }
                continue;
            }
            break;
        }
        let segment = found?;
        name = segment;
        i = j;
    }
        // Indexed / dotted path: `api_keys[0]`,
        // `tokens["primary"].access`, `auth[0].value`, repeated.
        // Credential context propagates through the path, so the
        // generic leaf (`access`/`value`) masks with its root.
    let mut path_suffix = bracket_root;
    loop {
        let mut j = i;
        while matches!( bytes.get(j), Some(b' ' |b'\t')) {
            j += 1;
        }
        if bytes.get(j) == Some(&b'.')
            && bytes
                .get(j + 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            && path_suffix
        {
            let mut k = j + 1;
            while bytes
                .get(k)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                k += 1;
            }
            name.push('.');
            name.push_str(&text[j + 1..k]);
            i = k;
            continue;
        }
        if bytes.get(j) != Some(&b'[') {
            break;
        }
        let mut k = j + 1;
        while k < text.len() && bytes[k] != b']' && bytes[k] != b'\n' {
            k += 1;
        }
        if bytes.get(k) != Some(&b']') || k - j > 64 {
            break;
        }
        let inner = text[j + 1..k]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'');
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            break;
        }
        path_suffix = true;
        i = k + 1;
    }
    let skip_inline_ws = |mut j: usize| {
        while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
            j += 1;
        }
        j
    };
    let after_name_ws = skip_inline_ws(i);
    let cli_flag = name_quote.is_none()
        && ((name_start >= 2
            && &text[name_start - 2..name_start] == "--"
            && (name_start == 2 || !bytes[name_start - 3].is_ascii_alphanumeric()))
            || (name_start >= 1
                && bytes[name_start - 1] == b'-'
                && (name_start == 1
                    || bytes[name_start - 2].is_ascii_whitespace())));
    i = after_name_ws;
    let mut explicit_eq = path_suffix || cli_flag;
    match bytes.get(i) {
        Some(b'=') => {
            explicit_eq = true;
            i += 1;
            if bytes.get(i) == Some(&b'>') {
                i += 1;
            }
        }
        Some(b':') => {
            i += 1;
            if bytes.get(i) == Some(&b'=') {
                explicit_eq = true;
                i += 1;
            }
        }
        // CLI flag space form (`--api-key <value>`): the flag
        // itself is the explicit assignment. A dash-leading
        // value (`--api-key -<secret>`) counts too; a following
        // flag (`--api-key --verbose`, `-v`) does not.
        _ if cli_flag && after_name_ws > name_end && cli_space_value_ok(text, i) => {}
        _ => return None,
    }
    i = skip_inline_ws(i);
    // YAML anchor/tag before the value: `api_key: &a ...`,
    // `api_key: !!str ...`, an anchored mapping, a tagged block
    // scalar. The node is explicit, so a short scalar masks
    // like a quoted one.
    loop {
        let anchor = bytes.get(i) == Some(&b'&')
            && bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        let tag = bytes.get(i) == Some(&b'!')
            && bytes.get(i + 1).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'!' | b'_' | b'-' | b'<')
            });
        if !anchor && !tag {
            break;
        }
        let mut j = i + 1;
        if tag && bytes.get(j) == Some(&b'<') {
            while j < text.len() && bytes[j] != b'>' && bytes[j] != b'\n' {
                j += 1;
            }
            if bytes.get(j) != Some(&b'>') {
                break;
            }
            j += 1;
        } else {
            while bytes.get(j).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'!' | b'.')
            }) {
                j += 1;
            }
        }
        if !matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            break;
        }
        explicit_eq = true;
        i = skip_inline_ws(j);
    }
    let assignment = |value_start: usize, value_end: usize, quoted: bool| CredentialAssignment {
        name: name.clone(),
        value_start,
        value_end,
        quoted,
        explicit_eq,
        alias_definition: false,
    };
    // YAML alias value: `api_key: *a` where the secret sits at
    // the anchor definition. Mask the definition span; the
    // alias itself carries no secret text.
    if bytes.get(i) == Some(&b'*')
        && bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        let mut j = i + 1;
        while bytes.get(j).is_some_and(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
        }) {
            j += 1;
        }
        let alias = &text[i + 1..j];
        if let Some((value_start, value_end)) = yaml_anchor_definition(text, alias) {
            return Some(CredentialAssignment {
                name: name.clone(),
                value_start,
                value_end,
                quoted: true,
                explicit_eq: true,
                alias_definition: true,
            });
        }
        return Some(assignment(i, j, true));
    }
    // YAML block scalar: `api_key: |`, `>`, `|-`, `|+`, with an
    // optional comment. The value is the following indented block.
    if matches!(bytes.get(i), Some(b'|' | b'>')) {
        let mut j = i + 1;
        while matches!(bytes.get(j), Some(b'-' | b'+' | b'0'..=b'9' | b' ' | b'\t')) {
            j += 1;
        }
        if bytes.get(j) == Some(&b'#') {
            while j < text.len() && bytes[j] != b'\n' {
                j += 1;
            }
        }
        if bytes.get(j) == Some(&b'\n') {
            if let Some((value_start, value_end)) = indented_block(text, j + 1) {
                return Some(assignment(value_start, value_end, false));
            }
            return None;
        }
    }
    // A comment after the separator, then the value on the next
    // line (`api_key: # set this\n  …`).
    let mut after_comment = false;
    if bytes.get(i) == Some(&b'#') {
        let mut j = i;
        while j < text.len() && bytes[j] != b'\n' {
            j += 1;
        }
        if bytes.get(j) == Some(&b'\n') {
            after_comment = true;
            i = j;
        }
    }
    if bytes.get(i) == Some(&b'\n') {
        let mut j = i + 1;
        loop {
            let line_start = j;
            while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\n') {
                j += 1;
                continue;
            }
            if j >= text.len() {
                return None;
            }
            let indent = j - line_start;
            let list_item =
                bytes.get(j) == Some(&b'-') && matches!(bytes.get(j + 1), Some(b' ' | b'\t'));
            if list_item {
                // Same-indent lists are valid YAML (`tokens:\n- a`);
                // continuation lines indented past the dash stay in
                // the block (`- value: …` mappings included).
                    let mut end;
                let mut line = line_start;
                    loop {
                        let mut eol = line;
                        while eol < text.len() && bytes[eol] != b'\n' {
                            eol += 1;
                        }
                        end = eol;
                        let mut next = eol + 1;
                        let next_start = next;
                        while matches!(bytes.get(next), Some(b' ' | b'\t' | b'\r')) {
                            next += 1;
                        }
                    if next >= text.len() || bytes.get(next) == Some(&b'\n') {
                        break;
                    }
                    let next_indent = next - next_start;
                    let next_list = bytes.get(next) == Some(&b'-')
                        && matches!(bytes.get(next + 1), Some(b' ' | b'\t'));
                    if (next_list && next_indent == indent) || next_indent > indent {
                        line = next_start;
                            continue;
                        }
                        break;
                    }
                return Some(assignment(j, end, false));
                }
            if indent > 0 {
                // Nested mapping or indented scalar: credential
                // context propagates over the whole indented block
                // (`auth:\n  value: …`).
                if let Some((value_start, value_end)) = indented_block(text, line_start) {
                    return Some(assignment(value_start, value_end, false));
                }
                return None;
            }
            let quoted_next = matches!(bytes.get(j), Some(b'"' | b'\'' | b'`' | b'{' | b'[' | b'<'))
                || (bytes.get(j) == Some(&b'\\')
                    && matches!(bytes.get(j + 1), Some(b'"' | b'\'' | b'`')));
            if quoted_next || after_comment {
                i = j;
                break;
            }
            return None;
        }
    }
    // String prefix before a quoted value (f-string, raw, bytes,
    // and the two-letter rb/br/rf/fr forms).
    let prefix_char = |b: Option<&u8>| {
        matches!(b, Some(b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U'))
    };
    if prefix_char(bytes.get(i)) && matches!(bytes.get(i + 1), Some(b'"' | b'\'')) {
        i += 1;
    } else if prefix_char(bytes.get(i))
        && prefix_char(bytes.get(i + 1))
        && matches!(bytes.get(i + 2), Some(b'"' | b'\''))
    {
        i += 2;
    }
    // Triple-quoted value, multiline included: the whole
    // interior is the secret.
    if matches!(bytes.get(i), Some(b'"' | b'\''))
        && bytes.get(i + 1) == bytes.get(i)
        && bytes.get(i + 2) == bytes.get(i)
    {
        let quote = bytes[i];
        let value_start = i + 3;
        let mut j = value_start;
        let mut close = None;
        while j + 2 < text.len() {
            if bytes[j] == quote && bytes[j + 1] == quote && bytes[j + 2] == quote {
                close = Some(j);
                break;
            }
            j += 1;
        }
        let value_end = close.unwrap_or(text.len());
        if !assignment_value_is_secret(&text[value_start..value_end]) {
            return None;
        }
        return Some(assignment(value_start, value_end, true));
    }
    let mut value_escaped = false;
    if bytes.get(i) == Some(&b'\\')
        && matches!(bytes.get(i + 1), Some(b'"' | b'\'' | b'`'))
    {
        value_escaped = true;
        i += 1;
    }
    if matches!(bytes.get(i), Some(b'"' | b'\'' | b'`')) {
        let quote = bytes[i];
        let value_start = i + 1;
        let mut j = value_start;
        while j < text.len() {
            if bytes[j] == b'\n' {
                break;
            }
            if value_escaped && bytes[j] == b'\\' && bytes.get(j + 1) == Some(&quote) {
                break;
            }
            if !value_escaped && bytes[j] == quote && bytes[j - 1] != b'\\' {
                break;
            }
            j += 1;
        }
        let value = &text[value_start..j];
        if !assignment_value_is_secret(value) {
            return None;
        }
        return Some(assignment(
            value_start, j, true));
    }
    // Angle-wrapped value: `api_key=<canary>`. A placeholder angle// (`<your-key>`) is not a secret.
    if bytes.get(i) == Some(&b'<'){
        if let Some(close) = text[i..].find('>') {
            let value = &text[i + 1..i + close];
            if !value.contains(char::is_whitespace) && assignment_value_is_secret(value) {
                return Some(assignment(i + 1, i + close, true));}}
        return None;
    }
    if matches!(bytes.get(i), Some(b'{' | b'[')) {
        let mut depth = 0usize;
        let mut quote: Option<u8> = None;
        let mut j = i;
        while j < text.len() {
            let b = bytes[j];
            match quote {
                Some(q) => {
                    if b == b'\\' {
                        j += 1;
                    } else if b == q {
                        quote = None;
                    }
                }
                None => match b {
                    b'"' | b'\'' | b'`' => quote = Some(b),
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            let value = &text[i..=j];
                            if value_looks_like_placeholder(value) {
                                return None;
                            }
                            return Some(assignment( i, j + 1, false));
                        }
                    }
                    _ => {}
                },
            }
            j += 1;
        }
        return None;
    }
    let normalized = normalized_field_name(&name);
    let whole_to_whitespace = normalized.contains("connectionstring")
        || normalized.contains("webhook")
        || normalized == "dsn"
        || normalized.ends_with("dsn");
    let value_start = i;
    let mut j = i;
    while j < text.len() {
        let b = bytes[j];
        if b.is_ascii_whitespace() {
            break;
        }
        if !whole_to_whitespace
            && matches!(
                b,
                b',' | b';' | b'&' | b'|'
                    | b')' | b']' | b'}' | b'>' | b'<' | b'"'
                    | b'\'' | b'`' | b'('| b'['
                    | b'{'
            )
        {
            // An interior delimiter flanked by secret characters is
            // part of the secret (`password=canary;more123`); a
            // delimiter at a boundary is structure (`(api_key=x)`,
            // `api_key=x, next`).
            let next_is_secret = bytes
                .get(j + 1)
                .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_');
            if !(j > value_start && next_is_secret
            )
        {
            break;
        }
        }
        if whole_to_whitespace && matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>') {
            break;
        }
        j += 1;
    }
    let mut value_end = j;
    while value_end > value_start
        && matches!(
            bytes[value_end - 1],
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']' | b'}' | b'>' | b'|'
        )
    {
        value_end -= 1;
    }
    let value = &text[value_start..value_end];
    if !assignment_value_is_secret(value) {
        return None;
    }
    if !whole_to_whitespace {
        if let Some((head, _)) = value.split_once('=') {
            if !head.is_empty()
                && head.bytes().all(|b|
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && credential_shaped_name(head)
            {
                return None;
            }
        }
    }
    if credential_shaped_name(value)
        && skip_inline_ws(value_end) < text.len()
        && matches!(bytes.get(skip_inline_ws(value_end)), Some(b':' | b'='))
    {
        return None;
    }
    Some(assignment(
        value_start,
        value_end, false))
}

/// The value span at a YAML anchor definition (`&a <value>`,
/// quoted, block-scalar, flow or indented forms), for resolving
/// an alias used as a credential value. First definition whose
/// value is secret-shaped wins.
fn yaml_anchor_definition(text: &str, alias: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let needle = format!("&{alias}");
    let mut from = 0;
    while let Some(found) = text[from..].find(&needle) {
        let at = from + found;
        let after = at + needle.len();
        from = after;
        if bytes.get(after).is_some_and(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
        }) {
            continue;
        }
        if at > 0
            && !(bytes[at - 1].is_ascii_whitespace()
                || matches!(bytes[at - 1], b':' | b'[' | b'{' | b'-' | b','))
        {
            continue;
        }
        let mut i = after;
        while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r')) {
            i += 1;
        }
        // A tag may sit between anchor and value.
        if bytes.get(i) == Some(&b'!') {
            let mut j = i + 1;
            while bytes.get(j).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'!' | b'.')
            }) {
                j += 1;
            }
            if matches!(bytes.get(j), Some(b' ' | b'\t' | b'\n')) {
                i = j;
                while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r')) {
                    i += 1;
                }
            }
        }
        if bytes.get(i) == Some(&b'\n') {
            if let Some(span) = indented_block(text, i + 1) {
                return Some(span);
            }
            continue;
        }
        if matches!(bytes.get(i), Some(b'|' | b'>')) {
            let mut j = i + 1;
            while matches!(bytes.get(j), Some(b'-' | b'+' | b'0'..=b'9' | b' ' | b'\t')) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\n') {
                if let Some(span) = indented_block(text, j + 1) {
                    return Some(span);
                }
            }
            continue;
        }
        if matches!(bytes.get(i), Some(b'"' | b'\'')) {
            let quote = bytes[i];
            let value_start = i + 1;
            let mut j = value_start;
            while j < text.len() && bytes[j] != quote && bytes[j] != b'\n' {
                j += 1;
            }
            if assignment_value_is_secret(&text[value_start..j]) {
                return Some((value_start, j));
            }
            continue;
        }
        if matches!(bytes.get(i), Some(b'{' | b'[')) {
            let mut depth = 0usize;
            let mut j = i;
            while j < text.len() {
                match bytes[j] {
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, j + 1));
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            continue;
        }
        let value_start = i;
        let mut j = i;
        while j < text.len()
            && !bytes[j].is_ascii_whitespace()
            && !matches!(bytes[j], b',' | b']' | b'}' | b'#')
        {
            j += 1;
        }
        if j > value_start && assignment_value_is_secret(&text[value_start..j]) {
            return Some((value_start, j));
        }
    }
    None
}

/// The indented block starting at or after `line_start`: lines
/// indented past column 0 (blank lines inside included), stopping
/// at the first dedented non-blank line. Returns the span from the
/// first line's content to the last non-blank line's end.
fn indented_block(text: &str, line_start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut line = line_start;
    let mut value_start: Option<usize> = None;
    let mut value_end = line_start;
    loop {
        let mut content = line;
        while matches!(bytes.get(content), Some(b' ' | b'\t' | b'\r')) {
            content += 1;
    }
        let mut eol = content;
        while eol < text.len() && bytes[eol] != b'\n' {
            eol += 1;
        }
        if content == eol {
            // Blank line: inside the block only if a later indented
            // line follows; decided by continuing and keeping the
            // last non-blank end.
            if value_start.is_none() || eol >= text.len() {
                if value_start.is_none() {
                    line = eol + 1;
                    if line > text.len() {
                        return None;
                    }
                    continue;
                }
                break;
            }
            line = eol + 1;
            continue;
        }
        if content == line {
            break;
        }
        if value_start.is_none() {
            value_start = Some(content);
        }
        value_end = eol;
        if eol >= text.len() {
            break;
        }
        line = eol + 1;
    }
    value_start.map(|start| (start, value_end))
}

/// Values that are never the secret itself, whatever the name.
/// Brace/angle-wrapped values count (`api_key="{canary}"`,
/// `api_key=<canary>`); only placeholder templates do not.
fn assignment_value_is_secret(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "none" | "nil" | "undefined"
                | "bearer" | "basic" | "token" | "apikey" | "api-key"
                | "api_key" | "digest" | "negotiate" | "ntlm" | "hmac"
                | "oauth" | "oauth2" | "signature" | "hawk" | "mac"
                | "dpop" | "aws4-hmac-sha256" | "sigv4"
        )
        && !value_looks_like_placeholder(trimmed)
}

/// Every embedded credential assignment in `text`, left to right,
/// non-overlapping.
pub(crate) fn credential_assignments(text: &str) -> Vec<CredentialAssignment> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        // A CLI flag's dashes are a boundary (`--api-key=...`);
        // a hyphen inside a word is not.
        let flag_dash = i >= 1
            && bytes[i - 1] == b'-'
            && ((i >= 2
                && bytes[i - 2] == b'-'
                && (i == 2 || !bytes[i - 3].is_ascii_alphanumeric()))
                || i == 1
                || bytes[i - 2].is_ascii_whitespace());
        let boundary = i == 0
            || flag_dash
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || matches!(bytes[i - 1], b'_' | b'-' | b'.'));
        if boundary {
            if let Some(found) = credential_assignment_at(text, i) {
                i = found.value_end.max(i + 1);
                out.push(found);
                continue;
            }
        }
        i += text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    out
}

/// A configured URL safe to log: userinfo, query and fragment stripped
/// (a base URL can carry `?api_key=...` or `user:pass@`), then the
/// usual control-char/bound treatment. Host and path stay, which is
/// what an operator debugging a placeholder/wrong base needs.
pub fn redact_url_for_log(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let redacted = match without_query.split_once("://") {
        Some((scheme, rest)) => match rest.rsplit_once('@') {
            // Only strip userinfo in the authority, not an '@' in a path.
            Some((_, host_and_path))
                if !rest[..rest.len() - host_and_path.len() - 1].contains('/') =>
            {
                format!("{scheme}://{host_and_path}")
            }
            _ => without_query.to_string(),
        },
        None => without_query.to_string(),
    };
    // A token-like path segment (`/services/T12345678/<token>`) is
    // a credential too; ordinary routing words stay for debugging.
    let redacted = redacted
        .split('/')
        .map(|segment| {
            if token_like_url_segment(&percent_decode(segment, false)) {
                "****"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    sanitize_log_field(&redacted)
}

pub fn set_file_mode_600(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Write a file that holds a secret (an API key, a password hash).
///
/// A plain `fs::write` creates the file with the process umask — 0644 on a
/// typical host — and `chmod` afterwards leaves a window in which the secret
/// is world-readable. This helper creates the file with the restrictive mode
/// already in place and renames it over the target, so the secret is never
/// exposed and the replace stays atomic.
pub fn write_secret_file(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    write_atomic_private(path, contents.as_bytes())
}

/// Atomic private write for any state file: unique O_EXCL temp (never a
/// fixed `*.tmp` a planted symlink can redirect), 0600 from creation,
/// fsync, rename, directory fsync.
pub fn write_atomic_private(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;

    // A per-write unique temp name: concurrent writers sharing one `*.tmp`
    // would truncate and rename each other's payloads. `create_new` makes
    // the claim atomic; the counter only needs to differ within the process
    // because the pid separates processes.
    static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stem = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "secret".to_string());
    let mut attempt = 0;
    let (tmp, mut file) = loop {
        let unique = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = dir.join(format!(".{stem}.tmp-{}-{unique}", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    };
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    // The mode above only applies on creation; make it explicit so a
    // pre-existing `tmp` from an earlier run is tightened as well.
    let _ = set_file_mode_600(&tmp);
    match std::fs::rename(&tmp, path) {
        Ok(()) => {
            // Fsync the directory too: syncing the file makes its bytes
            // durable, but the rename itself is a directory entry, and a
            // power loss can roll it back to the previous version (or to
            // no file at all on first write) if the directory is not
            // synced. Best-effort: the rename already happened, so a
            // failure here must not report the write as failed.
            #[cfg(unix)]
            {
                if let Ok(dir_file) = std::fs::File::open(dir) {
                    let _ = dir_file.sync_all();
                }
            }
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_file(&tmp);
            Err(error)
        }
    }
}


/// Move a corrupt state file aside byte-for-byte so a later write cannot
/// destroy the only copy. Unique name, never overwrites an earlier
/// quarantine. Returns the quarantine path.
pub fn quarantine_corrupt_file(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());
    for attempt in 0..100u32 {
        let candidate = path.with_file_name(format!(
            "{name}.corrupt-{stamp}-{}-{attempt}",
            std::process::id()
        ));
        if candidate.exists() || candidate.symlink_metadata().is_ok() {
            continue;
        }
        match std::fs::rename(path, &candidate) {
            Ok(()) => {
                let _ = set_file_mode_600(&candidate);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free quarantine file name",
    ))
}

/// Create (or tighten) a directory that holds credentials/history to 0700.
pub fn ensure_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Only tighten a real directory we own the path to; a symlinked
        // data dir is the operator's explicit choice, leave its target.
        if path.symlink_metadata().map(|m| !m.file_type().is_symlink()).unwrap_or(false) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Percent-decode `value` to raw bytes, leaving an invalid `%` sequence
/// as-is. `plus_as_space` is the query/form convention (`+` means space);
/// path segments keep `+` literal.
///
/// This is the one implementation: the copies it replaced sliced
/// `&value[i + 1..i + 3]` to read the hex pair, which panics when the two
/// bytes after `%` split a multi-byte UTF-8 character (`%a\u{e9}`) — a
/// caller-controlled query string could crash the handler task. Working
/// on bytes cannot split a character.
pub fn percent_decode_bytes(value: &str, plus_as_space: bool) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    Err(_) => out.push(bytes[i]),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    out
}

/// [`percent_decode_bytes`] as a lossy UTF-8 string.
pub fn percent_decode(value: &str, plus_as_space: bool) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(value, plus_as_space)).into_owned()
}

/// Parse a management request body that must be a JSON object.
///
/// An empty body is `{}` (several probe endpoints take an optional body),
/// but a non-empty body that is not a JSON object is an error the handler
/// must surface as 400. The old `unwrap_or(json!({}))` shape turned a
/// malformed body into a default action: test-batch probed every
/// provider, custom-system-prompt cleared the prompt, a key PATCH
/// reported success while changing nothing.
pub fn validate_stored_name(field: &str, name: &str, max_chars: usize) -> Result<(), String> {
    if name.chars().count() > max_chars {
        return Err(format!("{field} is longer than {max_chars} characters"));
    }
    if name.chars().any(|c|
        c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return Err(format!(
            "{field} must not contain control or bidi-override characters"
        ));
    }
    Ok(())
}

pub fn plain_json_error(error: &serde_json::Error) -> String {
    let raw = error.to_string();
    for prefix in ["unknown field `", "duplicate field `", "missing field `"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            if let Some((field, _)) = rest.split_once('`') {
                let kind = prefix.trim_end_matches(" `");
                return format!("{kind} '{field}' in JSON body");
            }
        }
    }
    format!(
        "invalid JSON body at line {} column {}",
        error.line(),
        error.column()
    )
}

pub fn duplicate_top_level_key(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();
    let mut seen = std::collections::HashSet::new();
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                i += 1;
                let mut decoded = String::new();
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        match chars[i] {
                            'u' if i + 4 < chars.len() => {
                                let hex: String = chars[i + 1..=i + 4].iter().collect();
                                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                    Some(c) => decoded.push(c),
                                    None => decoded.push_str(&hex),
                                }
                                i += 4;
                            }
                            'n' => decoded.push('\n'),
                            't' => decoded.push('\t'),
                            'r' => decoded.push('\r'),
                            'b' => decoded.push('\u{8}'),
                            'f' => decoded.push('\u{c}'),
                            other => decoded.push(other),
                        }
                    } else {
                        decoded.push(chars[i]);
                    }
                    i += 1;
                }
                i += 1;
                if depth == 1 {
                    let mut j = i;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() && chars[j] == ':' && !seen.insert(decoded.clone()) {
                        return Some(decoded);
                    }
                }
            }
            '{' | '[' => {
                depth += 1;
                i += 1;
            }
            '}' | ']' => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

pub fn parse_json_object_body(bytes: &[u8]) -> Result<serde_json::Value, String> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(serde_json::json!({}));
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("JSON body must not start with a UTF-8 BOM".to_string());
    }
    if let Some(field) = duplicate_top_level_key(bytes) {
        return Err(format!("duplicate field '{field}' in JSON body"));
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| plain_json_error(&e))?;
    if !value.is_object() {
        return Err("request body must be a JSON object".to_string());
    }
    Ok(value)
}

pub fn is_json_output() -> bool {
    JSON_OUTPUT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Is stdin attached to a terminal? (used by the CLI to pick interactive vs piped paths)
pub fn stdin_is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::{
        constant_time_eq, credential_shaped_name, duplicate_top_level_key, parse_json_object_body,
        plain_json_error, read_regular_file, redact_url_for_log,
        sanitize_log_field, validate_stored_name, write_secret_file,
    };

    #[test]
    fn credential_shaped_name_covers_key_and_authentication_spellings() {
        for name in [
            "rsakey",
            "rsakeys",
            "rsa_key",
            "rsaKey",
            "aeskey",
            "aeskeys",
            "aes-key",
            "X-Authentication",
            "authentication",
            "authentications",
            "my_authentication",
            "accesstokens",
            "clientsecrets",
            "tokenizer_token",
            "secretary_secret",
            "tokenizerauth",
            "secretaryauth",
        ] {
            assert!(credential_shaped_name(name), "{name}");
        }
        for name in [
            "tokenizer",
            "tokenizers",
            "my_tokenizer",
            "mytokenizer",
            "tokenizer_config",
            "secretary",
            "secretaries",
            "mysecretary",
            "secretary_name",
            "monkey",
            "author",
            "x-author",
        ] {
            assert!(!credential_shaped_name(name), "{name}");
        }
    }

    #[test]
    fn credential_shaped_name_benign_scrub_remainder_matrix() {
        // Scrubbing a benign word must not strand a segment-family
        // signal as a whole unmatched remainder: concatenated
        // lowercase counts like camelCase and separated spellings,
        // for singular and plural benign words alike.
        for benign in ["tokenizer", "secretary", "tokenizers", "secretaries"] {
            for signal in [
                "key", "keypair", "salt", "login", "pass", "refresh", "creds", "seed",
                "user",
            ] {
                let capitalized =
                    format!("{}{}", signal[..1].to_uppercase(), &signal[1..]);
                for name in [
                    format!("{benign}{signal}"),
                    format!("{benign}{capitalized}"),
                    format!("{benign}_{signal}"),
                ] {
                    assert!(credential_shaped_name(&name), "{name}");
                }
            }
        }
        // Key-first order counts too: a bare key/keys before a
        // family word, concatenated, for singular and plural
        // benign words alike.
        for benign in ["tokenizer", "secretary", "tokenizers", "secretaries"] {
            for signal in ["salt", "pass", "user"] {
                for name in [
                    format!("{benign}key{signal}"),
                    format!("{benign}keys{signal}"),
                ] {
                    assert!(credential_shaped_name(&name), "{name}");
                }
            }
        }
        // A family signal beside a key-name exception defeats the
        // exception even concatenated, in either order.
        for name in [
            "tokenizersaltpublickey",
            "secretarysaltpublickey",
            "tokenizerssaltpublickey",
            "secretariessaltpublickey",
            "tokenizerpublickeysalt",
            "secretarypublickeysalt",
            "tokenizersaltkey",
            "secretarysaltkey",
        ] {
            assert!(credential_shaped_name(name), "{name}");
        }
        // `key`/`keys` concatenated with a family word beside a
        // benign word, in either order: the family word counts
        // even though it is not an exact segment.
        for name in [
            "tokenizerkeyauth",
            "keyauthtokenizer",
            "secretarykeylogin",
            "keyloginsecretary",
            "tokenizerkeysalt",
            "tokenizerkeysauth",
            "keyseedtokenizer",
            "tokenizerkeycreds",
            "tokenizerkeysid",
            "tokenizerkeyusers",
            "tokenizerkeyrefresh",
            "tokenizerkeykeypair",
            "tokenizerkeypass",
            "tokenizerkeyuser",
            "tokenizerkeyusername",
            "tokenizerkeyauths",
            "tokenizerkeyhmacs",
            "tokenizerkeycodes",
            "tokenizerkeypins",
            "tokenizerskeyauth",
            "secretarieskeylogin",
        ] {
            assert!(credential_shaped_name(name), "{name}");
        }
        // The benign words alone, and a bare key/public key beside
        // them, stay readable.
        for name in [
            "tokenizer",
            "secretary",
            "tokenizers",
            "secretaries",
            "tokenizerpublickey",
            "secretarypublickey",
            "tokenizerspublickey",
            "tokenizerkeypublickey",
            "secretarykeypublickey",
            // Words that merely contain a family/key spelling do
            // not count beside a benign word either.
            "tokenizermonkey",
            "tokenizerpassage",
            "tokenizerseedling",
            "tokenizeruserguide",
            "tokenizersaltwater",
            "tokenizerkeynote",
            // Words that merely start with the letters `key`, or
            // end in a family word's letters, stay readable
            // beside a benign word (the `tokenizerkeypublickey`
            // exception above covers the public-key spelling).
            "monkeylogintokenizer",
            "tokenizerkeyboardlogin",
            "tokenizerkeyauthor",
        ] {
            assert!(!credential_shaped_name(name), "{name}");
        }
    }

    #[test]
    fn read_regular_file_error_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.bin");
        assert_eq!(
            read_regular_file(&missing).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        let regular = dir.path().join("state.bin");
        std::fs::write(&regular, b"bytes").unwrap();
        assert_eq!(read_regular_file(&regular).unwrap(), b"bytes");
        // A directory stands in for FIFO/device/socket here: same
        // is_file guard, same InvalidData kind, no blocking read.
        assert_eq!(
            read_regular_file(dir.path()).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    /// Concurrent writers to one path must never interleave payloads:
    /// each write lands whole (unique tmp + rename), so the surviving
    /// file is always exactly one writer's complete document. A shared
    /// fixed `*.tmp` name would let writers truncate and rename each
    /// other's bytes into a corrupt mix.
    #[test]
    fn constant_time_eq_and_log_sanitize_and_duplicate_keys() {
        assert!(constant_time_eq("secret", "secret"));
        assert!(!constant_time_eq("secret", "secre"));
        assert!(!constant_time_eq("secret", "secret-longer"));
        assert_eq!(sanitize_log_field("a\nb\u{1b}[31m"), "a?b?[31m");
        assert_eq!(
            redact_url_for_log("https://user:pass@example.com/v1?api_key=sekrit#frag"),
            "https://example.com/v1"
        );
        assert_eq!(
            redact_url_for_log("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            redact_url_for_log("https://example.com/a@b?x=1"),
            "https://example.com/a@b"
        );
        assert!(parse_json_object_body(br#"{"a":1,"a":2}"#).is_err());
        assert!(parse_json_object_body(br#"{"a":{"a":1}}"#).is_ok());
        assert_eq!(
            duplicate_top_level_key(br#"{"model":"a","\u006dodel":"b"}"#).as_deref(),
            Some("model")
        );
        assert_eq!(duplicate_top_level_key(br#"{"a":"x:y","b":1}"#), None);
        assert!(validate_stored_name("name", "ok name", 200).is_ok());
        assert!(validate_stored_name("name", "bad\r\nname", 200).is_err());
        assert!(validate_stored_name("name", "bad\u{202e}name", 200).is_err());
        assert!(validate_stored_name("name", &"x".repeat(201), 200).is_err());
        let err = serde_json::from_str::<std::collections::HashMap<String, u64>>(
            r#"{"rate_rpm":-5}"#
        )
        .unwrap_err();
        let plain = plain_json_error(&err);
        assert!(!plain.contains("u64"), "{plain}");
        assert!(!plain.contains("-5"), "{plain}");
    }

    #[test]
    fn concurrent_writers_never_tear_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.json");
        let payloads: Vec<String> = (0..8)
            .map(|i| { format!("{{\"writer\":{i},\"pad\":\"{}\"}}", "x".repeat(4096 * (i + 1)))
            })
            .collect();
        let threads: Vec<_> = payloads
            .iter()
            .map(|payload| {
                let path = path.clone();
                let payload = payload.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        write_secret_file(&path, &payload).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let final_text = std::fs::read_to_string(&path).unwrap();
        assert!(
            payloads.contains(&final_text),
            "final document is a torn mix of writers"
        );
        // No temp files leak.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files leaked: {leftovers:?}");
    }

    #[test]
    fn salvage_persists_survivors_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.json");
        std::fs::write(&path, r#"[{"id":"a"},{"id":7},{"id":"a"},{"id":"b"}]"#).unwrap();
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct Row {
            id: String,
        }
        let mut seen = std::collections::HashSet::new();
        let (kept, error, blocked) =
            super::load_json_array_salvage::<Row, _>(&path, |row| seen.insert(row.id.clone()));
        assert_eq!(kept.len(), 2);
        assert!(error.is_some() && !blocked);
        let (again, error, blocked) = super::load_json_array_salvage::<Row, _>(&path, |_| true);
        assert_eq!(again, kept);
        assert!(error.is_none() && !blocked);
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".corrupt-")));
    }

    #[test]
    fn map_salvage_persists_survivors_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("map.json");
        std::fs::write(&path, r#"{"a":"x","b":7,"c":"y"}"#).unwrap();
        let (kept, error, blocked) = super::load_json_map_salvage::<String, _>(&path, |_, _| true);
        assert_eq!(kept.len(), 2);
        assert!(error.is_some() && !blocked);
        let (again, error, _) = super::load_json_map_salvage::<String, _>(&path, |_, _| true);
        assert_eq!(again, kept);
        assert!(error.is_none());
    }

    #[test]
    fn percent_decode_never_panics_on_multibyte_after_percent() {
        // The old &value[i+1..i+3] slicing panicked on these.
        assert_eq!(super::percent_decode("%a\u{e9}", true), "%a\u{e9}");
        assert_eq!(super::percent_decode("%\u{e9}x", true), "%\u{e9}x");
        assert_eq!(super::percent_decode("a%2Fb", false), "a/b");
        assert_eq!(super::percent_decode("a+b", true), "a b");
        assert_eq!(super::percent_decode("a+b", false), "a+b");
        assert_eq!(super::percent_decode("%zz%", true), "%zz%");
        assert_eq!(super::percent_decode("%4", true), "%4");
    }

    #[test]
    fn json_object_body_rejects_malformed_and_non_object() {
        assert_eq!(super::parse_json_object_body(b"").unwrap(), serde_json::json!({}));
        assert_eq!(super::parse_json_object_body(b"  ").unwrap(), serde_json::json!({}));
        assert!(super::parse_json_object_body(br#"{"a":1}"#).is_ok());
        assert!(super::parse_json_object_body(b"{oops").is_err());
        assert!(super::parse_json_object_body(b"[1,2]").is_err());
        assert!(super::parse_json_object_body(b"\"text\"").is_err());
    }
}
