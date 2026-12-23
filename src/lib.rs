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
pub mod opencode_free;
pub mod opencode_free_budget;
pub mod opencode_free_egress;
pub mod opencode_quota;
pub mod oauth;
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

/// Load a JSON state document: missing = None (fresh install); corrupt /
/// unreadable = quarantined byte-for-byte (never silently defaulted then
/// overwritten by the first mutation) and reported. In read-only mode
/// nothing is moved. Returns (value, load_error, write_blocked).
pub fn load_json_or_quarantine<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
) -> (Option<T>, Option<String>, bool) {
    match std::fs::read_to_string(path) {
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
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = Vec::new();
    for row in &rows {
        let Some(object) = row.as_object() else { continue };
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
    let text = match std::fs::read_to_string(path) {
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
    let text = match std::fs::read_to_string(path) {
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

/// Make an untrusted string safe to embed in a log line: control chars
/// (newlines forge extra log records, ESC injects terminal sequences)
/// become `?`, and the result is bounded so a 100k model name cannot
/// flood the log.
/// Read a state/config file that must be a regular file. A FIFO (or
/// device/socket) at a state path would block `read_to_string`
/// forever — doctor hanging on the wedged data dir it was run to
/// diagnose. Symlinks to regular files still read through.
pub fn read_regular_file_to_string(path: &std::path::Path) -> std::io::Result<String> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    std::fs::read_to_string(path)
}

pub fn sanitize_log_field(s: &str) -> String {
    s.chars()
        .take(500)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Normalized field/header name for credential-shape checks:
/// alphanumeric, lowercase, so `api_key`, `apiKey` and `API-KEY`
/// judge alike.
pub(crate) fn normalized_field_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Name segments for boundary-aware checks: split on non-alphanumerics
/// and camelCase humps, lowercased, so `encryption_key`,
/// `encryptionKey` and `ENCRYPTION-KEY` segment alike while `monkey`
/// stays one segment.
fn field_name_segments(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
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

/// The one credential-name family, shared by every surface that
/// decides whether a named value is secret: structured masking,
/// embedded assignments, backup redaction, placeholder
/// detection/clearing and secret-redaction seeding. The copies it
/// replaces diverged (`secret_key_kind` missed `auth.value` /
/// `tokens` / `signature` / `key` / `private` / `webhook` /
/// `connection_string` and the whole `*_key` family), and each gap
/// was a leak in one surface or the other. Long needles match as
/// substrings; short ones (`pin`, `pwd`, `otp`, `dsn`, `sig`,
/// `code`) match exactly or as a suffix, so `user_pin` / `db_dsn`
/// count without `shipping` / `hotpatch` doing so, and
/// `pin`/`pwd`/`otp`/`dsn` also as a prefix (`pin_value`,
/// `dsn_url`). `auth*` counts (`auth_code`, `auth.value`) but
/// `author*` does not. The `*_key`/`*_keys` family
/// (`encryption_key`, `masterKey`, `hmac-key`, concatenated
/// `encryptionkey`) counts by segment, so `monkey` does not;
/// key names that denote a non-secret identifier (`public_key`,
/// `prompt_cache_key`, `idempotency_key`, …) are the explicit
/// exceptions.
pub(crate) fn credential_shaped_name(name: &str) -> bool {
    let normalized = normalized_field_name(name);
    if [
        "publickey", "promptcachekey", "cachekey", "partitionkey",
        "sortkey", "primarykey", "foreignkey", "idempotencykey",
        "routingkey", "shardkey", "dedupkey", "deduplicationkey",
        "groupkey", "bucketkey", "lookupkey",
    ]
    .iter()
    .any(|exception| normalized.ends_with(exception))
    {
        return false;
    }
    [
        "secret", "token", "password", "passwd", "passphrase", "apikey",
        "accesskey", "private", "credential", "session", "cookie", "jwt",
        "bearer", "signature", "signing", "webhook", "authorization",
        "authenticate", "subscriptionkey", "authcode", "connectionstring",
        "encryptionkey", "masterkey", "hmackey", "sharedkey", "clientkey",
        "licensekey", "activationkey", "productkey", "sshkey", "gpgkey",
        "pgpkey", "symmetrickey", "vaultkey", "backupkey", "recoverykey",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
        || matches!(
            normalized.as_str(),
            "auth" | "key" | "keys" | "salt" | "hmac" | "username" | "user"
                | "login"
        )
        || field_name_segments(name)
            .last()
            .is_some_and(|last| last == "key" || last == "keys")
        || ["pin", "pwd", "otp", "dsn", "sig", "code"]
            .iter()
            .any(|suffix| normalized == *suffix || normalized.ends_with(suffix))
        || ["pin", "pwd", "otp", "dsn"]
            .iter()
            .any(|prefix| normalized.starts_with(prefix))
        || (normalized.starts_with("auth") && !normalized.starts_with("author"))
}

/// Counter/category kind for a credential-shaped name: the password
/// family (incl. short codes) versus everything else. One
/// classification for structured masking and embedded assignments.
pub(crate) fn credential_kind(name: &str) -> &'static str {
    let normalized = normalized_field_name(name);
    let short_code = ["pin", "pwd", "otp"].iter().any(|code| {
        normalized == *code
            || normalized.ends_with(code)
            || normalized.starts_with(code)
    });
    if normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("passphrase")
        || short_code
    {
        "password"
    } else {
        "generic"
    }
}

/// One embedded credential assignment (`"api_key": "…"`,
/// `master_key\t=\t…`, `'hmac_key': '…'`) found in free text: the
/// name as written and the byte span of its value (inside the
/// quotes when quoted).
pub(crate) struct CredentialAssignment {
    pub name: String,
    pub value_start: usize,
    pub value_end: usize,
    pub quoted: bool,
}

/// Parse a credential assignment starting at `start` (the name, or
/// its opening quote). The one embedded-assignment grammar for
/// secret-redaction detection and backup redaction: quoted or bare
/// names (dotted `auth.value` included, escaped `\"name\"` JSON
/// fragments included), space/tab around `=`/`:`/`:=`/`=>`, quoted
/// values captured whole (spaces and any charset), unquoted values
/// captured across the full secret charset (`+`/`/`=`/`~`/`!`/`@`/
/// `#`/…) up to whitespace or a structural delimiter. Connection
/// strings, DSNs and webhook URLs capture to whitespace so their
/// `;`/`&` separators cannot truncate the secret. Scheme words
/// (`Authorization: Bearer …`), literals (`private: true`),
/// template references (`${API_KEY}`) and already-masked labels
/// are not assignments.
pub(crate) fn credential_assignment_at(
    text: &str,
    start: usize,
) -> Option<CredentialAssignment> {
    let bytes = text.as_bytes();
    // An existing `[SECRET:<kind>:<n>]` label is not an assignment:
    // masking its innards would nest labels and break restore.
    if start > 0 && bytes[start - 1] == b'[' && text[start..].starts_with("SECRET:") {
        if let Some(close) = text[start..].find(']') {
            if !text[start..start + close].contains(char::is_whitespace) {
                return None;
            }
        }
    }
    let mut i = start;
    // Optional opening quote, possibly backslash-escaped (a JSON
    // fragment embedded in prose).
    let mut name_quote: Option<u8> = None;
    let mut escaped = false;
    if matches!(bytes.get(i), Some(b'"' | b'\'' | b'`')) {
        name_quote = Some(bytes[i]);
        escaped = i > 0 && bytes[i - 1] == b'\\';
        i += 1;
    }
    let name_start = i;
    if !bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return None;
    }
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        i += 1;
    }
    // Trailing separators are punctuation, not part of the name.
    let mut name_end = i;
    while name_end > name_start && matches!(bytes[name_end - 1], b'-' | b'.') {
        name_end -= 1;
    }
    let name = &text[name_start..name_end];
    if name.is_empty() || !credential_shaped_name(name) {
        return None;
    }
    if let Some(quote) = name_quote {
        // Closing quote must follow the name directly (escaped the
        // same way the opening one was).
        let mut j = i;
        if escaped && bytes.get(j) == Some(&b'\\') {
            j += 1;
        }
        if bytes.get(j) != Some(&quote) {
            return None;
        }
        i = j + 1;
    }
    let skip_inline_ws = |mut j: usize| {
        while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
            j += 1;
        }
        j
    };
    i = skip_inline_ws(i);
    // Separator: `=`, `:`, `:=` or `=>`.
    match bytes.get(i) {
        Some(b'=') => {
            i += 1;
            if bytes.get(i) == Some(&b'>') {
                i += 1;
            }
        }
        Some(b':') => {
            i += 1;
            if bytes.get(i) == Some(&b'=') {
                i += 1;
            }
        }
        _ => return None,
    }
    i = skip_inline_ws(i);
    // YAML-style value on the next line: quoted/bracketed at any
    // indent, or an indented scalar/list. An unindented unquoted
    // next line is prose, not a value.
    if bytes.get(i) == Some(&b'\n') {
        let mut j = i + 1;
        // Skip blank lines, then measure this line's indent.
        loop {
            let line_start = j;
            while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\n') {
                j += 1;
                continue;
            }
            let indent = j - line_start;
            let quoted_next = matches!(bytes.get(j), Some(b'"' | b'\'' | b'`' | b'{' | b'['))
                || (bytes.get(j) == Some(&b'\\')
                    && matches!(bytes.get(j + 1), Some(b'"' | b'\'' | b'`')));
            if quoted_next || indent > 0 {
                // Indented list (`tokens:\n  - a\n  - b`): the
                // whole list block is the value.
                if indent > 0
                    && bytes.get(j) == Some(&b'-')
                    && matches!(bytes.get(j + 1), Some(b' ' | b'\t'))
                {
                    let mut end;
                    let mut line = j;
                    loop {
                        let mut eol = line;
                        while eol < text.len() && bytes[eol] != b'\n' {
                            eol += 1;
                        }
                        end = eol;
                        // Next line must be a list item at the
                        // same indent to stay in the block.
                        let mut next = eol + 1;
                        let next_start = next;
                        while matches!(bytes.get(next), Some(b' ' | b'\t' | b'\r')) {
                            next += 1;
                        }
                        if next - next_start == indent
                            && bytes.get(next) == Some(&b'-')
                            && matches!(bytes.get(next + 1), Some(b' ' | b'\t'))
                        {
                            line = next;
                            continue;
                        }
                        break;
                    }
                    return Some(CredentialAssignment {
                        name: name.to_string(),
                        value_start: j,
                        value_end: end,
                        quoted: false,
                    });
                }
                i = j;
                break;
            }
            return None;
        }
    }
    // Optional backslash before a value quote (escaped JSON).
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
        return Some(CredentialAssignment {
            name: name.to_string(),
            value_start,
            value_end: j,
            quoted: true,
        });
    }
    // Object/array value (`{"auth": {"value": "…"}}`,
    // `tokens: ["…"]`): credential context propagates into the
    // bracketed value, so the whole balanced span is the secret.
    // Unbalanced brackets are not an assignment — inner
    // assignments still scan on their own.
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
                            return Some(CredentialAssignment {
                                name: name.to_string(),
                                value_start: i,
                                value_end: j + 1,
                                quoted: false,
                            });
                        }
                    }
                    _ => {}
                },
            }
            j += 1;
        }
        return None;
    }
    // Unquoted value.
    let normalized = normalized_field_name(name);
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
                b',' | b';' | b'&' | b')' | b']' | b'}' | b'>' | b'<' | b'"'
                    | b'\'' | b'`' | b'|'
            )
        {
            break;
        }
        if whole_to_whitespace && matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>') {
            break;
        }
        j += 1;
    }
    // Trailing sentence/structural punctuation is not part of it.
    let mut value_end = j;
    while value_end > value_start
        && matches!(
            bytes[value_end - 1],
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']' | b'}'
        )
    {
        value_end -= 1;
    }
    let value = &text[value_start..value_end];
    if !assignment_value_is_secret(value) {
        return None;
    }
    // `key: api_key=…` — the value is itself an assignment; the
    // inner one is the secret, not the whole `api_key=…` text.
    // (Whole-to-whitespace values are exempt: a connection string
    // legitimately contains `Password=…` inside the secret.)
    if !whole_to_whitespace {
        if let Some((head, _)) = value.split_once('=') {
            if !head.is_empty()
                && head.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
                })
                && credential_shaped_name(head)
            {
                return None;
            }
        }
    }
    // `token: api_key: …` — same, colon form.
    if credential_shaped_name(value)
        && skip_inline_ws(value_end) < text.len()
        && matches!(bytes.get(skip_inline_ws(value_end)), Some(b':' | b'='))
    {
        return None;
    }
    Some(CredentialAssignment {
        name: name.to_string(),
        value_start,
        value_end,
        quoted: false,
    })
}

/// Values that are never the secret itself, whatever the name.
fn assignment_value_is_secret(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "none" | "nil" | "undefined"
                | "bearer" | "basic"
        )
        && !trimmed.starts_with("${")
        && !trimmed.starts_with("{{")
        && !trimmed.starts_with('<')
        && !trimmed.starts_with("[SECRET:")
        && !trimmed.starts_with('{')
        && !trimmed.starts_with('[')
        && !trimmed.chars().all(|c| matches!(c, '*' | '•' | 'x' | '.'))
}

/// Every embedded credential assignment in `text`, left to right,
/// non-overlapping.
pub(crate) fn credential_assignments(text: &str) -> Vec<CredentialAssignment> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let boundary = i == 0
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
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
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
        constant_time_eq, duplicate_top_level_key, parse_json_object_body, plain_json_error,
        redact_url_for_log, sanitize_log_field, validate_stored_name, write_secret_file,
    };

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
            r#"{"rate_rpm":-5}"#,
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
            .map(|i| format!("{{\"writer\":{i},\"pad\":\"{}\"}}", "x".repeat(4096 * (i + 1))))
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
