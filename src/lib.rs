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

pub fn set_json_output(v: bool) {
    JSON_OUTPUT.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// chmod 600 (unix) — used for the dashboard password file.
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
pub fn sanitize_log_field(s: &str) -> String {
    s.chars()
        .take(500)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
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
pub fn parse_json_object_body(bytes: &[u8]) -> Result<serde_json::Value, String> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(serde_json::json!({}));
    }
    // Duplicate top-level keys are ambiguous (last-wins silently):
    // refuse rather than guess which value the caller meant.
    {
        let text = String::from_utf8_lossy(bytes);
        let mut seen = std::collections::HashSet::new();
        let mut depth = 0i32;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    let mut s = String::new();
                    let mut escaped = false;
                    for ch in chars.by_ref() {
                        if escaped {
                            s.push(ch);
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            break;
                        } else {
                            s.push(ch);
                        }
                    }
                    if depth == 1 {
                        let mut look = chars.clone();
                        let is_key = look
                            .find(|ch| !ch.is_whitespace())
                            .is_some_and(|ch| ch == ':');
                        if is_key && !seen.insert(s.clone()) {
                            return Err(format!("duplicate field '{s}' in JSON body"));
                        }
                    }
                }
                '{' | '[' => depth += 1,
                '}' | ']' => depth -= 1,
                _ => {}
            }
        }
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON body: {e}"))?;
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
        constant_time_eq, parse_json_object_body, redact_url_for_log, sanitize_log_field,
        write_secret_file,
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
